import 'dart:async';
import 'dart:math' as math;

import 'dart:ui' show PlatformDispatcher;

import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoActivityIndicator,
        CupertinoButton,
        CupertinoButtonSize,
        CupertinoColors,
        CupertinoIcons,
        CupertinoSearchTextField;
import 'package:flutter_slidable/flutter_slidable.dart';
import 'package:geolocator/geolocator.dart' show Geolocator;
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../directions/format.dart';
import '../directions/route_source.dart';
import '../geocoder/address.dart';
import '../geocoder/geocoder.dart';
import '../map/location.dart';
import '../map/map.dart';
import '../offline/offline_mode.dart';
import '../routes.dart';
import '../saved/saved_names.dart';
import '../sheet/sheet.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/app_visibility.dart';
import '../ui/cupertino_search_row.dart';
import '../units.dart';
import 'place_search.dart';

/// The home sheet: a search bar, peeking over the map, with recent places or results below it.
///
/// It's browsing or searching, a mode it keeps itself rather than reading it off the
/// bar's focus, which moves of its own accord (the map takes it when it's pressed):
///
/// | In | When | Then |
/// |---|---|---|
/// | browsing: at the bar, no keyboard | the bar's tapped | searching: full, keyboard up |
/// | browsing | dragged up | browsing, freely through recents, or full |
/// | searching | dragged down | searching, lower in the sheet, keyboard as it was |
/// | searching | the bar's tapped | searching: full, keyboard up |
/// | searching | back, or Cancel on iOS | browsing; the query and results cleared |
/// | browsing | back | the app's left |
/// | either | a page covers it | it notes its mode, rest and keyboard, and lets go of focus |
/// | either | that page closes, however | as it noted; the keyboard as soon as the page can take focus |
/// | either | the app bar's Search button is tapped | searching: full, keyboard up |
///
/// The bar pins to the top of the sheet, with the results scrolling under it; tapping one
/// opens its place. Its page doesn't take focus when a page over it closes (it's a
/// [SheetPage] with `requestFocus: false`), which would hand the bar back focus it had
/// before the map took it: what comes back is only what it noted.
class SearchSheet extends StatefulWidget {
  const SearchSheet({super.key});

  @override
  State<SearchSheet> createState() => _SearchSheetState();
}

class _SearchSheetState extends State<SearchSheet> with RouteAware {
  static const _bar = #searchBar;
  static const _peekAnchor = SheetAnchor.section(_bar);
  static const _recentsAnchor = SheetAnchor.section(_Recents.sectionId);
  static const _recentsRange = SheetRange(
    _peekAnchor,
    _recentsAnchor,
    carriesIntoScroll: true,
  );

  final _text = TextEditingController();
  final _focus = FocusNode(debugLabel: 'search');
  PlaceSearch? _search;

  /// The pinned places, each with a chip under the bar while browsing.
  List<SavedPlace> _pinned = const [];
  StreamSubscription<SavedTree>? _watchSaved;

  List<Place> _recent = const [];
  StreamSubscription<List<Place>>? _watchRecent;

  /// The app's [unitSystem] setting, for how far each result is. The default stands until
  /// the setting is read.
  UnitSystem _units = UnitSystem.locale;
  StreamSubscription<UnitSystem>? _watchUnits;

  /// Whether the sheet is searching; see [SearchSheet].
  bool _searching = false;

  /// Ignore fixes that arrive after leaving search or backgrounding the app.
  int _locationRequest = 0;
  late final AppLifecycleListener _visibility;

  /// What the sheet was when a page covered it, to be again when that page closes.
  ({bool searching, SheetAnchor? anchor, bool keyboard})? _covered;

  SheetController? _sheet;
  ModalRoute<Object?>? _route;

  @override
  void initState() {
    super.initState();
    _visibility = watchAppVisibility(() {
      if (!_searching || _covered != null) return;
      if (appVisible) {
        unawaited(_findHere());
      } else {
        setState(_forgetLocation);
      }
    });
    _focus.addListener(_focusChanged);
    searchRequests.addListener(_searchRequested);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _sheet = SheetScaffold.controllerOf(context);
    final route = ModalRoute.of(context);
    if (route != _route) {
      sheetPages.unsubscribe(this);
      if (route is PageRoute<Object?>) sheetPages.subscribe(this, route);
      _route = route;
    }
    _watchSaved ??= StoreScope.of(context).saved.watch().listen((tree) {
      setState(() => _pinned = tree.pinned);
    });
    _watchRecent ??= StoreScope.of(context).recentSearches
        .watch()
        .listen((recent) {
          setState(() => _recent = recent);
        });
    _watchUnits ??= StoreScope.of(context).settings
        .watch(unitSystem)
        .listen((units) {
          if (units != _units) setState(() => _units = units);
        });
    final geocoders = GeocoderScope.of(context);
    _search ??= PlaceSearch(
      offline: geocoders.offline,
      online: geocoders.online,
      offlineMode: OfflineModeScope.maybeRead(context),
      lang: PlatformDispatcher.instance.locale.toLanguageTag(),
    );
  }

  @override
  void dispose() {
    sheetPages.unsubscribe(this);
    searchRequests.removeListener(_searchRequested);
    _watchSaved?.cancel();
    _watchUnits?.cancel();
    _watchRecent?.cancel();
    _visibility.dispose();
    _focus.dispose();
    _text.dispose();
    _search?.dispose();
    super.dispose();
  }

  /// Focus however it comes, a keyboard's Tab key say, means searching; only a tap on
  /// the bar pulls the sheet up as well.
  void _focusChanged() {
    if (_focus.hasFocus && !_searching) _startSearching();
  }

  void _startSearching() {
    _sampleMap();
    if (_searching) return;
    setState(() => _searching = true);
    unawaited(_findHere());
  }

  void _forgetLocation() {
    _locationRequest++;
    _search!.userLocation = null;
  }

  /// Start alongside typing. A slow or unavailable fix leaves the map as the
  /// fallback. Never prompt, or reuse a fix from an earlier search session.
  Future<void> _findHere() async {
    if (!appVisible) return;
    final request = ++_locationRequest;
    final source = DirectionsScope.of(context).location;
    final Fix? fix;
    try {
      if (!locationAllowed(await source.checkPermission()) ||
          !await source.serviceEnabled() ||
          !mounted ||
          request != _locationRequest) {
        return;
      }
      fix = await source.current(recentOnly: true);
    } on Object {
      return;
    }
    if (!mounted ||
        request != _locationRequest ||
        fix == null ||
        !(fix.lng.abs() <= 180 && fix.lat.abs() <= 90)) {
      return;
    }
    final here = LngLat(fix.lng, fix.lat);
    setState(() => _search!.userLocation = here);
  }

  /// The bar's tapped: searching, full, the keyboard up.
  void _searchFull() {
    _startSearching();
    _sheet!.animateTo(const SheetAnchor.full());
  }

  /// The app bar's Search button, tapped on this page: the same as tapping the bar.
  void _searchRequested() {
    _focus.requestFocus();
    _searchFull();
  }

  /// Back while searching, or Cancel (the bar's back arrow on Android): browsing, the query and results cleared,
  /// as iOS's own search fields do.
  void _stopSearching() {
    if (!_searching) return;
    _forgetLocation();
    setState(() => _searching = false);
    // Letting go of focus, rather than only losing it, keeps the page from giving it
    // back to the bar later.
    _focus.unfocus();
    _text.clear();
    _search!.update('');
    _sheet!.animateTo(const SheetAnchor.section(_bar));
  }

  @override
  void didPushNext() {
    if (_searching) _forgetLocation();
    final sheet = _sheet!;
    _covered = (
      searching: _searching,
      // The scaffold remembers a free-range rest itself.
      anchor: sheet.restingIn != null
          ? null
          : sheet.restingAt ??
                (sheet.isAtMax
                    ? const SheetAnchor.full()
                    : const SheetAnchor.section(_bar)),
      keyboard: _focus.hasFocus,
    );
    _focus.unfocus();
  }

  @override
  void didPopNext() {
    final covered = _covered;
    _covered = null;
    if (covered == null) return;
    // Coming back collapsed, as from a place card pulled down out of sight: browsing,
    // as the bar's Search button brings it back, with nothing it had up.
    if (_sheet!.arrivingCollapsed) {
      if (covered.searching) {
        setState(() => _searching = false);
        _text.clear();
        _search!.update('');
      }
      return;
    }
    setState(() => _searching = covered.searching);
    if (_searching) unawaited(_findHere());
    if (covered.anchor case final anchor?) _sheet!.animateTo(anchor);
    if (covered.keyboard) _focusWhenAllowed();
  }

  /// Focuses the bar as soon as its page may take focus: no page may during a back
  /// gesture, which lasts until its transition is over, after the pop.
  void _focusWhenAllowed() {
    final gesture = Navigator.of(context).userGestureInProgressNotifier;
    if (!gesture.value) {
      _focus.requestFocus();
      return;
    }
    void ended() {
      if (gesture.value) return;
      gesture.removeListener(ended);
      // The page lets focus in again as it rebuilds for the gesture's end.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted &&
            _covered == null &&
            (ModalRoute.of(context)?.isCurrent ?? false)) {
          _focus.requestFocus();
        }
      });
      WidgetsBinding.instance.scheduleFrame();
    }

    gesture.addListener(ended);
  }

  /// Bias search toward what the sheet leaves uncovered now,
  /// before the sheet covers it. If it covers everything already, what was last seen.
  void _sampleMap() {
    final view = SheetScaffold.viewOf(context);
    final clear =
        EdgeInsets.only(top: MediaQuery.paddingOf(context).top) + view.obscured;
    final area = clear.deflateRect(Offset.zero & MediaQuery.sizeOf(context));
    if (area.isEmpty) return;
    final map = MapScope.of(context);
    final center = map.screenToLngLat(area.center);
    if (center != null) _search!.focus = LngLat(center.lng, center.lat);
    // The bounds of its corners, as the map may be turned.
    final corners = [
      area.topLeft,
      area.topRight,
      area.bottomLeft,
      area.bottomRight,
    ].map(map.screenToLngLat).nonNulls.toList();
    // The map wraps each corner at ±180°. Order longitudes relative to the
    // center so a small view across the date line stays small (west > east).
    double offset(double lng) => (lng - (center?.lng ?? 0) + 180) % 360;
    final longitudes = corners.map((c) => c.lng).toList()
      ..sort((a, b) => offset(a).compareTo(offset(b)));
    _search!.viewport = corners.length < 4
        ? null
        : (
            west: longitudes.first,
            south: corners.map((c) => c.lat).reduce(math.min),
            east: longitudes.last,
            north: corners.map((c) => c.lat).reduce(math.max),
          );
  }

  Future<void> _open(Place place) => openSearchResult(context, place);

  /// Whether the pinned places' chips show, under the bar while browsing.
  bool get _chipsShowing => !_searching && _pinned.isNotEmpty;

  /// Clears the query. Ready to type again, if searching; otherwise clearing it is all.
  void _clear() {
    _text.clear();
    _search!.update('');
    if (_searching) _focus.requestFocus();
  }

  /// Return in the field: opens the first result.
  void _openFirst() {
    if (_search!.results case [final first, ...]) _open(first);
  }

  @override
  Widget build(BuildContext context) {
    final search = _search!;
    final cupertino = isCupertinoOf(context);
    return PopScope(
      // Back stops searching before it leaves the app.
      canPop: !_searching,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _stopSearching();
      },
      child: ListenableBuilder(
        listenable: search,
        builder: (context, _) => SheetContent(
          showsBottomBar: true,
          collapsible: true,
          // History can be browsed at any height up to its end, with full
          // expansion available beyond that. The search field still opens full.
          anchors: [
            _peekAnchor,
            if (_recent.isNotEmpty && search.text.trim().isEmpty)
              _recentsAnchor,
            if (_searching ||
                (_recent.isNotEmpty && search.text.trim().isEmpty))
              const SheetAnchor.full(),
          ],
          freeRanges: _recent.isNotEmpty && search.text.trim().isEmpty
              ? const [_recentsRange]
              : const [],
          slivers: [
            PinnedHeaderSliver(
              child: SheetBuilder(
                // Clear over glass while the sheet peeks, solid as results scroll under it.
                builder: (context, sheet, child) =>
                    ColoredBox(color: sheet.surfaceColor, child: child),
                child: SheetSection(
                  id: _bar,
                  child: Column(
                    children: [
                      Padding(
                        padding: EdgeInsets.fromLTRB(
                          16,
                          cupertino ? 8 : 4,
                          cupertino ? 8 : 16,
                          _chipsShowing ? 8 : 12,
                        ),
                        child: cupertino
                            ? _CupertinoSearchField(
                                text: _text,
                                focus: _focus,
                                searching: _searching,
                                loading: search.loading,
                                onTap: _searchFull,
                                onChanged: search.update,
                                onSubmitted: _openFirst,
                                onClear: _clear,
                                onCancel: _stopSearching,
                              )
                            : SearchBar(
                                controller: _text,
                                focusNode: _focus,
                                onTap: _searchFull,
                                hintText: 'Where to?',
                                elevation: const WidgetStatePropertyAll(0),
                                // While searching, Material's back arrow in place of
                                // the magnifying glass: Cancel, as on iOS.
                                leading: _searching
                                    ? IconButton(
                                        tooltip: 'Cancel',
                                        icon: const BackButtonIcon(),
                                        onPressed: _stopSearching,
                                      )
                                    : const Padding(
                                        padding: EdgeInsets.symmetric(
                                          horizontal: 8,
                                        ),
                                        child: Icon(Icons.search),
                                      ),
                                trailing: [
                                  ListenableBuilder(
                                    listenable: _text,
                                    builder: (context, _) => _text.text.isEmpty
                                        ? const SizedBox.shrink()
                                        : IconButton(
                                            tooltip: 'Clear',
                                            icon: const Icon(Icons.close),
                                            onPressed: _clear,
                                          ),
                                  ),
                                ],
                                onChanged: search.update,
                                onSubmitted: (_) => _openFirst(),
                              ),
                      ),
                      if (_chipsShowing) _PinnedChips(pinned: _pinned),
                    ],
                  ),
                ),
              ),
            ),
            ListenableBuilder(
              listenable: search,
              builder: (context, _) => search.text.trim().isEmpty
                  ? _Recents(
                      places: _recent,
                      onTap: _open,
                      onRemove: (id) =>
                          StoreScope.of(context).recentSearches.remove(id),
                    )
                  : _Results(
                      search: search,
                      units: _units.onDevice,
                      onTap: _open,
                    ),
            ),
          ],
        ),
      ),
    );
  }
}

/// A chip for each pinned place, which opens it.
class _PinnedChips extends StatelessWidget {
  const _PinnedChips({required this.pinned});

  final List<SavedPlace> pinned;

  @override
  Widget build(BuildContext context) => SizedBox(
    height: 36,
    child: ListView.separated(
      scrollDirection: Axis.horizontal,
      padding: const EdgeInsets.symmetric(horizontal: 16),
      itemCount: pinned.length,
      separatorBuilder: (context, _) => const SizedBox(width: 8),
      itemBuilder: (context, i) {
        void open() => context.push<void>(placeLocation(pinned[i].id));
        final name = Text(
          savedName(pinned[i]),
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        );
        return isCupertinoOf(context)
            ? CupertinoButton.tinted(
                sizeStyle: CupertinoButtonSize.small,
                onPressed: open,
                child: name,
              )
            : FilledButton.tonal(
                style: const ButtonStyle(visualDensity: VisualDensity.compact),
                onPressed: open,
                child: name,
              );
      },
    ),
  );
}

/// History sits below the peeked section, independently of search focus.
class _Recents extends StatelessWidget {
  const _Recents({
    required this.places,
    required this.onTap,
    required this.onRemove,
  });

  static const sectionId = #recentSearches;

  final List<Place> places;
  final ValueChanged<Place> onTap;
  final ValueChanged<String> onRemove;

  @override
  Widget build(BuildContext context) {
    if (places.isEmpty) {
      return const SliverToBoxAdapter(child: SizedBox.shrink());
    }
    final cupertino = isCupertinoOf(context);
    // The bounded list is laid out together so the section end is known even
    // while it is below the peek or taller than the full sheet.
    return SliverToBoxAdapter(
      child: SheetSection(
        id: sectionId,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 12, 20, 4),
              child: Text(
                'Recent searches',
                style: Theme.of(context).textTheme.titleMedium,
              ),
            ),
            for (final place in places) _row(context, place, cupertino),
          ],
        ),
      ),
    );
  }

  Widget _row(BuildContext context, Place place, bool cupertino) {
    void remove() => onRemove(place.id);
    final row = AppListTile(
      leading: Icon(cupertino ? CupertinoIcons.time : Icons.history),
      title: Text(
        placeTitle(place),
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
      ),
      subtitle: switch (placeSubtitle(place)) {
        final subtitle? => Text(
          subtitle,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
        null => null,
      },
      trailing: cupertino
          ? null
          : IconButton(
              tooltip: 'Remove from recent searches',
              icon: const Icon(Icons.close),
              onPressed: remove,
            ),
      onTap: () => onTap(place),
    );
    return cupertino
        ? Slidable(
            key: ValueKey(place.id),
            endActionPane: ActionPane(
              motion: const DrawerMotion(),
              extentRatio: 0.25,
              dismissible: DismissiblePane(onDismissed: remove),
              children: [
                SlidableAction(
                  onPressed: (_) => remove(),
                  backgroundColor: CupertinoColors.systemRed,
                  foregroundColor: const Color(0xFFFFFFFF),
                  icon: CupertinoIcons.delete,
                  label: 'Delete',
                ),
              ],
            ),
            child: row,
          )
        : KeyedSubtree(key: ValueKey(place.id), child: row);
  }
}

class _Results extends StatelessWidget {
  const _Results({
    required this.search,
    required this.units,
    required this.onTap,
  });

  final PlaceSearch search;

  /// Metric or imperial, for how far each result is.
  final UnitSystem units;
  final void Function(Place place) onTap;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    final results = search.results;
    final message = switch (search) {
      PlaceSearch(error: final error?) => 'Search failed: $error',
      // The device found nothing: the results ask whether to search online.
      PlaceSearch(offersOnline: true) => null,
      PlaceSearch(loading: false, results: [], text: final text)
          when text.trim().isNotEmpty =>
        'No results',
      _ => null,
    };
    return SliverMainAxisGroup(
      slivers: [
        // On iOS the search field spins in place of its magnifying glass, so nothing
        // here moves for it.
        if (!cupertino)
          SliverToBoxAdapter(
            child: SizedBox(
              height: 2,
              child: search.loading ? const LinearProgressIndicator() : null,
            ),
          ),
        if (search.offersOnline)
          SliverToBoxAdapter(child: _TryOnline(search: search)),
        if (message != null)
          SliverToBoxAdapter(
            child: Padding(
              padding: const EdgeInsets.all(24),
              child: Text(
                message,
                textAlign: TextAlign.center,
                style: theme.textTheme.bodyMedium?.copyWith(
                  color: theme.colorScheme.onSurfaceVariant,
                ),
              ),
            ),
          ),
        if (search.text.trim().isNotEmpty && results.isNotEmpty)
          SearchResultList(
            results: results,
            here: search.userLocation,
            units: units,
            onTap: onTap,
          ),
      ],
    );
  }
}

/// The device found nothing, in offline mode: offers to search online, this once (see
/// [PlaceSearch]).
class _TryOnline extends StatelessWidget {
  const _TryOnline({required this.search});

  final PlaceSearch search;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 12, 12, 4),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            'Nothing offline. Try online?',
            style: theme.textTheme.bodyMedium?.copyWith(
              color: theme.colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 4),
          AppButton(
            kind: AppButtonKind.tinted,
            label: 'Search online',
            onPressed: search.searchOnlineOnce,
          ),
        ],
      ),
    );
  }
}

Future<void> openSearchResult(BuildContext context, Place place) async {
  final store = StoreScope.of(context);
  final merged = await store.places.put(place);
  await store.recentSearches.record(merged);
  if (!context.mounted) return;
  await context.push<void>(placeLocation(place.id));
}

/// The same place rows and navigation for typed searches and Explore.
class SearchResultList extends StatelessWidget {
  const SearchResultList({
    super.key,
    required this.results,
    required this.onTap,
    this.here,
    this.units = UnitSystem.locale,
  });

  final List<Place> results;
  final ValueChanged<Place> onTap;
  final LngLat? here;
  final UnitSystem units;

  @override
  Widget build(BuildContext context) {
    final cupertino = isCupertinoOf(context);
    return SliverPadding(
      padding: cupertino
          ? const EdgeInsets.only(bottom: 12)
          : const EdgeInsets.fromLTRB(12, 4, 12, 12),
      sliver: SliverList.builder(
        itemCount: results.length,
        itemBuilder: (context, i) => cupertino
            ? Column(
                children: [
                  _ResultRow(
                    place: results[i],
                    here: here,
                    units: units,
                    onTap: onTap,
                  ),
                  if (i < results.length - 1)
                    const Divider(indent: _ResultRow.textInset, height: 0.5),
                ],
              )
            : _ResultCard(place: results[i], onTap: onTap),
      ),
    );
  }
}

class _ResultCard extends StatelessWidget {
  const _ResultCard({required this.place, required this.onTap});

  final Place place;
  final void Function(Place place) onTap;

  @override
  Widget build(BuildContext context) {
    final (:title, :subtitle) = searchResultText(place);
    return Card.filled(
      margin: const EdgeInsets.symmetric(vertical: 4),
      clipBehavior: Clip.antiAlias,
      child: ListTile(
        title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
        subtitle: subtitle == null
            ? null
            : Text(subtitle, maxLines: 1, overflow: TextOverflow.ellipsis),
        onTap: () => onTap(place),
      ),
    );
  }
}

/// iOS's search field, with Cancel beside it while searching.
class _CupertinoSearchField extends StatelessWidget {
  const _CupertinoSearchField({
    required this.text,
    required this.focus,
    required this.searching,
    required this.loading,
    required this.onTap,
    required this.onChanged,
    required this.onSubmitted,
    required this.onClear,
    required this.onCancel,
  });

  /// The field grows with Dynamic Type.
  static const double minHeight = 44;

  final TextEditingController text;
  final FocusNode focus;
  final bool searching;

  /// Whether results are loading: a spinner takes the magnifying glass's place, the
  /// only one on iOS, so the results below don't move for it.
  final bool loading;
  final VoidCallback onTap;
  final ValueChanged<String> onChanged;
  final VoidCallback onSubmitted;
  final VoidCallback onClear;

  /// Stops searching, as back does, clearing the query and its results.
  final VoidCallback onCancel;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return CupertinoSearchRow(
      onCancel: searching ? onCancel : null,
      endPadding: 8,
      field: ConstrainedBox(
        constraints: const BoxConstraints(minHeight: minHeight),
        child: CupertinoSearchTextField(
          controller: text,
          focusNode: focus,
          placeholder: 'Search',
          style: theme.textTheme.bodyLarge,
          itemSize: 20,
          prefixIcon: loading
              ? const CupertinoActivityIndicator(radius: 8)
              : const Icon(CupertinoIcons.search),
          borderRadius: BorderRadius.circular(100),
          padding: const EdgeInsetsDirectional.fromSTEB(6, 11, 8, 11),
          prefixInsets: const EdgeInsetsDirectional.fromSTEB(12, 0, 0, 2),
          suffixInsets: const EdgeInsetsDirectional.only(end: 10),
          onTap: onTap,
          onChanged: onChanged,
          onSubmitted: (_) => onSubmitted(),
          suffixIcon: const Icon(
            CupertinoIcons.xmark_circle_fill,
            semanticLabel: 'Clear',
          ),
          onSuffixTap: onClear,
        ),
      ),
    );
  }
}

/// A result in iOS's list: what it is, by its icon, then its name, and how far it is
/// before its address.
class _ResultRow extends StatelessWidget {
  const _ResultRow({
    required this.place,
    required this.here,
    required this.units,
    required this.onTap,
  });

  final Place place;
  final LngLat? here;

  /// Metric or imperial, for how far each result is.
  final UnitSystem units;
  final void Function(Place place) onTap;

  /// Where the text starts, past the icon: where separators start.
  static const double textInset = 64;

  static IconData _icon(String kind) => switch (kind) {
    'poi' => CupertinoIcons.location_solid,
    'address' => CupertinoIcons.house_fill,
    'street' => CupertinoIcons.map,
    _ => CupertinoIcons.globe,
  };

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    // Places in the accent; addresses, streets and areas quieter.
    final poi = place.kind == 'poi';
    final glyph = poi ? colors.primary : colors.onSurfaceVariant;
    final (title: title, subtitle: address) = searchResultText(place);
    final here = this.here;
    final distance = here == null
        ? null
        : formatDistance(
            Geolocator.distanceBetween(
              here.lat,
              here.lon,
              place.center.lat,
              place.center.lon,
            ),
            units: units,
          );
    final subtitle = [?distance, ?address].join(' · ');
    return AppListTile(
      leading: DecoratedBox(
        decoration: BoxDecoration(
          color: glyph.withValues(alpha: 0.14),
          shape: BoxShape.circle,
        ),
        // CupertinoListTile's leading size: the text starts at [textInset].
        child: SizedBox.square(
          dimension: 28,
          child: Icon(_icon(place.kind), size: 15, color: glyph),
        ),
      ),
      // Room to breathe: results are read at a glance, one after another.
      padding: const EdgeInsetsDirectional.fromSTEB(20, 12, 14, 12),
      title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
      subtitle: subtitle.isEmpty
          ? null
          : Padding(
              padding: const EdgeInsets.only(top: 3),
              child: Text(
                subtitle,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
      onTap: () => onTap(place),
    );
  }
}
