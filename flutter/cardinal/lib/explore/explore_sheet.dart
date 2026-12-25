import 'dart:async';

import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoActivityIndicator,
        CupertinoButton,
        CupertinoIcons,
        CupertinoSearchTextField;
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart' show SparkleMapController;

import '../directions/route_source.dart';
import '../geocoder/geocoder.dart';
import '../geocoder/offline_geocoder.dart';
import '../map/map.dart';
import '../map/overlays.dart';
import '../offline/offline_mode.dart';
import '../search/search_sheet.dart';
import '../sheet/sheet.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/cupertino_search_row.dart';
import '../ui/haptics.dart';
import 'explore.dart';
import 'viewport.dart';

/// Owned by the tab route for this router's lifetime. Places and suggestions
/// are fetched again against the current map and search mode on return.
class ExploreSession {
  final position = SheetPosition();
  List<ExploreChip> _active = const [];
  String _draft = '';
  String? _pending;
}

class ExploreSheet extends StatefulWidget {
  const ExploreSheet({super.key, required this.session, this.source});

  final ExploreSession session;
  final ExploreSource? source;

  @override
  State<ExploreSheet> createState() => _ExploreSheetState();
}

class _ExploreSheetState extends State<ExploreSheet> {
  static const _minimumFraction = .3;
  static const _lower = SheetAnchor.fraction(_minimumFraction);
  static const _upper = SheetAnchor.full();
  static const _range = SheetRange(_lower, _upper);

  final _text = TextEditingController();
  final _focus = FocusNode();
  final _selectedScroll = ScrollController();
  late final ExploreController _filters;
  late final SparkleMapController _map;
  late final MapOverlays _overlays;
  SheetController? _sheet;
  Rect? _mapArea;
  bool _current = true;
  late final OfflineMode? _mode;
  Listenable? _indexChanges;
  Timer? _viewportTimer;
  String? _submitted;
  double? _beforeEditing;

  @override
  void initState() {
    super.initState();
    _map = MapScope.of(context);
    _overlays = MapScope.overlaysOf(context);
    _mode = OfflineModeScope.maybeRead(context);
    final session = widget.session;
    _text.text = session._draft;
    _submitted = session._pending;
    _filters = ExploreController(
      widget.source ??
          ExploreSource(
            clock: DirectionsScope.of(context).clock,
            online: switch (GeocoderScope.of(context).online) {
              final OnlineGeocoder online => online,
              _ => null,
            },
            geocoder: switch (GeocoderScope.of(context).offline) {
              final OfflineGeocoder offline => offline,
              _ => null,
            },
            viewport: exploreViewport(context),
            offlineMode: _mode,
            store: StoreScope.of(context),
          ),
    );
    _filters.active.addAll(session._active);
    _filters.refresh(_submitted);
    _filters.addListener(_updated);
    _filters.source.geocoder?.index.then((index) {
      if (!mounted || index == null) return;
      _indexChanges = index.current..addListener(_indexChanged);
    });
    _mode?.addListener(_modeChanged);
    _map.cameraMoved.addListener(_moved);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final sheet = SheetScaffold.controllerOf(context);
    if (_sheet != sheet) {
      _sheet?.removeListener(_resized);
      _sheet = sheet..addListener(_resized);
    }
    final current = ModalRoute.isCurrentOf(context) ?? true;
    if (current == _current) {
      _resized();
      return;
    }
    _current = current;
    _filters.setCovered(!current);
    if (current) {
      _syncPins();
      _moved();
    } else {
      widget.session
        .._active = List.of(_filters.active)
        .._draft = _text.text
        .._pending = _filters.pending;
      _viewportTimer?.cancel();
      _overlays.showExplore(_map, null);
    }
  }

  void _resized() {
    if (!_current || _filters.source.viewport == null) return;
    final area = exploreMapArea(SheetScaffold.viewOf(context));
    final previous = _mapArea;
    _mapArea = area;
    if (previous != null && previous != area) _moved();
  }

  void _indexChanged() {
    if (_mode?.value == true) _moved();
  }

  void _modeChanged() {
    _viewportTimer?.cancel();
    _filters.modeChanged();
  }

  void _moved() {
    if (!_current) return;
    if (_mode?.value != true &&
        _filters.active.isEmpty &&
        _filters.pending == null &&
        !_filters.loading) {
      return;
    }
    // Sample the latest bounds once per window, even during a long pan.
    if (_viewportTimer?.isActive ?? false) return;
    _viewportTimer = Timer(const Duration(milliseconds: 300), () {
      if (!_focus.hasFocus) _filters.viewportChanged();
    });
  }

  @override
  void dispose() {
    _indexChanges?.removeListener(_indexChanged);
    _sheet?.removeListener(_resized);
    _map.cameraMoved.removeListener(_moved);
    if (_current) _overlays.showExplore(_map, null);
    _mode?.removeListener(_modeChanged);
    _viewportTimer?.cancel();
    _filters.dispose();
    _text.dispose();
    _focus.dispose();
    _selectedScroll.dispose();
    super.dispose();
  }

  void _syncPins() {
    if (!_current) return;
    _overlays.showExplore(
      _map,
      _filters.active.isEmpty
          ? null
          : _filters.results?.places ?? const <Place>[],
    );
  }

  void _updated() {
    _syncPins();
    if (_submitted != null && _filters.pending == null) {
      if (_text.text.trim() == _submitted) _text.clear();
      _submitted = null;
      _showLatest();
    }
  }

  void _showLatest() {
    if (_selectedScroll.hasClients) _selectedScroll.jumpTo(0);
  }

  void _beginEditing() {
    final sheet = SheetScaffold.controllerOf(context);
    _beforeEditing ??= sheet.ranges.firstOrNull?.fractionOf(sheet.extent);
    sheet.animateTo(_upper);
  }

  void _endEditing() {
    _focus.unfocus();
    if (_beforeEditing case final fraction?) {
      SheetScaffold.controllerOf(context).animateWithin(_range, fraction);
      _beforeEditing = null;
    }
  }

  void _submit(String input) {
    final search = input.trim();
    _endEditing();
    if (search.isEmpty) return;
    _submitted = search;
    _filters.refresh(search);
  }

  void _cancel() {
    _submitted = null;
    _endEditing();
    _text.clear();
    _filters.edit();
  }

  void _change(VoidCallback action) {
    Haptics.selection();
    _submitted = null;
    _endEditing();
    _text.clear();
    _showLatest();
    action();
  }

  void _edit(String _) {
    _submitted = null;
    _filters.edit();
  }

  Widget _searchField(BuildContext context) {
    final hint = _filters.active.isEmpty
        ? 'What are you looking for?'
        : 'Refine your search';
    final cancel = _focus.hasFocus || _filters.pending != null;
    if (!isCupertinoOf(context)) {
      return SearchBar(
        controller: _text,
        focusNode: _focus,
        hintText: hint,
        textInputAction: TextInputAction.search,
        elevation: const WidgetStatePropertyAll(0),
        leading: cancel
            ? IconButton(
                tooltip: 'Cancel',
                icon: const BackButtonIcon(),
                onPressed: _cancel,
              )
            : const Padding(
                padding: EdgeInsets.symmetric(horizontal: 8),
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
                    onPressed: () {
                      _text.clear();
                      _edit('');
                      _beginEditing();
                      _focus.requestFocus();
                    },
                  ),
          ),
        ],
        onTap: _beginEditing,
        onSubmitted: _submit,
        onChanged: _edit,
      );
    }
    return CupertinoSearchRow(
      onCancel: cancel ? _cancel : null,
      field: CupertinoSearchTextField(
        controller: _text,
        focusNode: _focus,
        style: Theme.of(context).textTheme.bodyLarge,
        placeholder: hint,
        itemSize: 20,
        borderRadius: BorderRadius.circular(100),
        padding: const EdgeInsetsDirectional.fromSTEB(6, 11, 8, 11),
        prefixInsets: const EdgeInsetsDirectional.fromSTEB(12, 0, 0, 2),
        suffixInsets: const EdgeInsetsDirectional.only(end: 10),
        onTap: _beginEditing,
        onSubmitted: _submit,
        onChanged: _edit,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return ListenableBuilder(
      listenable: Listenable.merge([_filters, _focus]),
      builder: (context, _) {
        final active = _filters.active;
        final results = _filters.results;
        final feedback = _filters.message ?? results?.message;
        final showPlacesFirst =
            results != null &&
            _filters.suggestions.isEmpty &&
            _filters.pending == null;
        final heading = switch ((
          _filters.pending,
          _filters.loading,
          _filters.choosing,
        )) {
          (_, _, true) => 'Did you mean…',
          (final String _, true, _) => 'Searching…',
          _ when showPlacesFirst => 'Places in this area',
          _ => active.isEmpty ? 'Explore' : 'Refine',
        };
        return SheetContent(
          position: widget.session.position,
          showsBottomBar: true,
          collapsible: true,
          expandOnReturn: true,
          mapInsetFraction: _minimumFraction,
          anchors: const [_lower, _upper],
          freeRanges: const [_range],
          slivers: [
            PinnedHeaderSliver(
              child: SheetBuilder(
                builder: (_, sheet, child) =>
                    ColoredBox(color: sheet.surfaceColor, child: child),
                child: Column(
                  children: [
                    Padding(
                      padding: const EdgeInsets.fromLTRB(16, 8, 16, 8),
                      child: _searchField(context),
                    ),
                    if (active.isNotEmpty)
                      SizedBox(
                        width: double.infinity,
                        child: SingleChildScrollView(
                          controller: _selectedScroll,
                          scrollDirection: Axis.horizontal,
                          padding: const EdgeInsets.symmetric(horizontal: 16),
                          child: Row(
                            spacing: 8,
                            children: [
                              for (final chip in active.reversed)
                                _Pill(
                                  key: ValueKey(chip.expression),
                                  chip: chip,
                                  selected: true,
                                  onTap: () =>
                                      _change(() => _filters.remove(chip)),
                                ),
                            ],
                          ),
                        ),
                      ),
                  ],
                ),
              ),
            ),
            SliverToBoxAdapter(
              child: Padding(
                padding: const EdgeInsets.fromLTRB(16, 8, 16, 20),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        Expanded(
                          child: Semantics(
                            header: true,
                            liveRegion: _filters.choosing,
                            child: Text(
                              heading,
                              style: theme.textTheme.titleLarge?.copyWith(
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                          ),
                        ),
                        if (_filters.loading)
                          Semantics(
                            label: active.isEmpty
                                ? 'Loading suggestions'
                                : 'Loading places',
                            child: isCupertinoOf(context)
                                ? const CupertinoActivityIndicator()
                                : const SizedBox.square(
                                    dimension: 20,
                                    child: CircularProgressIndicator(
                                      strokeWidth: 2,
                                    ),
                                  ),
                          ),
                        if (active.length > 1)
                          AppButton(
                            kind: AppButtonKind.plain,
                            label: 'Clear all',
                            onPressed: () => _change(_filters.clear),
                          ),
                      ],
                    ),
                    const SizedBox(height: 12),
                    if (feedback != null)
                      Padding(
                        padding: const EdgeInsets.only(bottom: 12),
                        child: Semantics(
                          liveRegion: true,
                          child: Text(
                            feedback,
                            style: theme.textTheme.bodyMedium?.copyWith(
                              color: theme.colorScheme.onSurfaceVariant,
                            ),
                          ),
                        ),
                      ),
                    if (_filters.canRetry)
                      AppButton(
                        kind: AppButtonKind.plain,
                        label: 'Try again',
                        onPressed: () => _filters.refresh(_filters.pending),
                      ),
                    if (_filters.choosing)
                      _Destinations(
                        choices: _filters.suggestions,
                        onChoose: (chip) => _change(() => _filters.add(chip)),
                      )
                    else
                      Wrap(
                        spacing: 8,
                        runSpacing: 8,
                        children: [
                          for (final chip in _filters.suggestions)
                            _Pill(
                              key: ValueKey(chip.expression),
                              chip: chip,
                              onTap: () => _change(() => _filters.add(chip)),
                            ),
                          if (_filters.loading && _filters.suggestions.isEmpty)
                            for (final width in const [
                              98.0,
                              116.0,
                              80.0,
                              130.0,
                              92.0,
                              108.0,
                            ])
                              Container(
                                height: 44,
                                width: width,
                                decoration: ShapeDecoration(
                                  shape: const StadiumBorder(),
                                  color: theme.colorScheme.onSurface.withValues(
                                    alpha: .055,
                                  ),
                                ),
                              ),
                        ],
                      ),
                  ],
                ),
              ),
            ),
            if (results != null && results.places.isNotEmpty) ...[
              if (!showPlacesFirst)
                SliverToBoxAdapter(
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(20, 0, 20, 12),
                    child: Semantics(
                      header: true,
                      child: Text(
                        'Places in this area',
                        style: theme.textTheme.titleMedium,
                      ),
                    ),
                  ),
                ),
              SearchResultList(
                results: results.places,
                onTap: (place) => openSearchResult(context, place),
              ),
            ],
          ],
        );
      },
    );
  }
}

/// Each row is an alternative interpretation of the same search.
/// Keep the original text visible until the user picks one or edits it.
class _Destinations extends StatelessWidget {
  const _Destinations({required this.choices, required this.onChoose});

  final List<ExploreChip> choices;
  final ValueChanged<ExploreChip> onChoose;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    return Material(
      color: colors.surface,
      clipBehavior: Clip.antiAlias,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(16),
        side: BorderSide(color: colors.outlineVariant, width: .6),
      ),
      child: Column(
        children: [
          for (final (i, chip) in choices.indexed) ...[
            if (i > 0)
              Divider(height: 1, indent: 48, color: colors.outlineVariant),
            AppListTile(
              key: ValueKey(chip.expression),
              title: Text(chip.label, style: theme.textTheme.bodyLarge),
              leading: Icon(
                isCupertinoOf(context) ? CupertinoIcons.search : Icons.search,
                size: 20,
                color: colors.primary,
              ),
              chevron: true,
              padding: isCupertinoOf(context)
                  ? const EdgeInsets.symmetric(horizontal: 16, vertical: 12)
                  : null,
              onTap: () => onChoose(chip),
            ),
          ],
        ],
      ),
    );
  }
}

class _Pill extends StatelessWidget {
  const _Pill({
    super.key,
    required this.chip,
    this.selected = false,
    required this.onTap,
  });

  final ExploreChip chip;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final maxWidth = MediaQuery.sizeOf(context).width * .72;
    if (!isCupertinoOf(context)) {
      final label = Text(
        chip.label,
        maxLines: 2,
        overflow: TextOverflow.ellipsis,
      );
      return ConstrainedBox(
        constraints: BoxConstraints(maxWidth: maxWidth),
        child: selected
            ? InputChip(
                selected: true,
                showCheckmark: false,
                label: label,
                onPressed: onTap,
                onDeleted: onTap,
                deleteButtonTooltipMessage: 'Remove ${chip.label}',
              )
            : ActionChip(
                avatar: const Icon(Icons.add, size: 18),
                label: label,
                onPressed: onTap,
              ),
      );
    }
    final foreground = selected ? colors.onPrimary : colors.onSurface;
    return TweenAnimationBuilder<double>(
      tween: Tween(begin: 0, end: 1),
      duration: MediaQuery.disableAnimationsOf(context)
          ? Duration.zero
          : const Duration(milliseconds: 160),
      curve: Curves.easeOut,
      builder: (_, value, child) => Opacity(opacity: value, child: child),
      child: Semantics(
        button: true,
        selected: selected,
        label: selected ? 'Remove ${chip.label}' : chip.label,
        onTap: onTap,
        excludeSemantics: true,
        child: CupertinoButton(
          minimumSize: Size.zero,
          padding: EdgeInsets.zero,
          onPressed: onTap,
          child: Container(
            constraints: BoxConstraints(minHeight: 44, maxWidth: maxWidth),
            padding: const EdgeInsets.symmetric(horizontal: 15, vertical: 9),
            decoration: ShapeDecoration(
              color: selected ? colors.primary : colors.surface,
              shape: StadiumBorder(
                side: selected
                    ? BorderSide.none
                    : BorderSide(color: colors.outlineVariant, width: .6),
              ),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (!selected) ...[
                  Icon(CupertinoIcons.plus, size: 16, color: colors.primary),
                  const SizedBox(width: 7),
                ],
                Flexible(
                  child: Text(
                    chip.label,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: theme.textTheme.bodyLarge?.copyWith(
                      color: foreground,
                      fontWeight: FontWeight.w500,
                    ),
                  ),
                ),
                if (selected) ...[
                  const SizedBox(width: 8),
                  Icon(CupertinoIcons.xmark, size: 14, color: foreground),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}
