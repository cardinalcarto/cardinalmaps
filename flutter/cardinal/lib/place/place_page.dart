import 'dart:async';

import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';

import '../directions/route_source.dart' show DirectionsScope;
import '../geocoder/geocoder.dart';
import '../map/map.dart';
import '../map/selection.dart';
import '../navigation/navigation_scope.dart';
import '../offline/offline_mode.dart';
import '../saved/destination_picker.dart';
import '../saved/manage_saved.dart';
import '../saved/saved_dialogs.dart';
import '../saved/saved_feedback.dart';
import '../saved/saved_names.dart';
import '../routes.dart';
import '../shared_maps/controller.dart';
import '../shared_maps/open_place.dart';
import '../sheet/sheet.dart';
import '../store/store.dart';
import '../transit/nearby_page.dart' show NearbyTransitScope;
import '../transit/nearby_transit.dart';
import '../ui/adaptive.dart';
import '../ui/symbols.dart';
import '../units.dart';
import 'link_opener.dart';
import 'opening_hours.dart';
import 'place_about.dart';
import 'place_departures.dart';
import 'place_glance.dart';
import 'place_links.dart';
import 'place_sections.dart';
import 'place_social.dart';
import 'stop_match.dart';
import 'wikimedia.dart';

/// A place's card: its glance (title, what it is, where, open now, and actions), and
/// below it everything OpenStreetMap knows of it, with its pin (and boundary) on the
/// map.
///
/// Reads the place from the store by [id]; if it isn't there (a restored or linked
/// route), fetches it from the geocoder. The map flies to show it in what the sheet
/// leaves uncovered, following the sheet as it settles and moves.
///
/// The sheet rests at the glance ([PlaceGlance]) and anywhere from there up to
/// the end of the card ([endAnchor]). If the card fills the screen, a fling
/// carries on into scrolling the sections ([PlaceSections]). Pulled down out
/// of sight, the card leaves for home, collapsed there too, and the bar comes back
/// ([goHomeCollapsed]): wherever it was opened from, as its close button does when
/// there's nothing to go back to.
///
/// The glance keeps the fields present when the card opened. The hours summary
/// tracks the clock and can expand in place. A map pin carries only the tile's
/// tags, so the card asks the geocoder for the rest once. Its answer fills in
/// the sections below the glance:
///
/// | State                         | Glance              | Sections                  |
/// |-------------------------------|---------------------|---------------------------|
/// | no place yet                  | progress            | none                      |
/// | no place found                | "Place not found"   | none                      |
/// | a pin, its fuller copy asked  | the pin's           | the pin's, then "More     |
/// | for                           |                     | details are on their way" |
/// | settled (the answer came, or  | as first shown      | all of them, with the     |
/// | none was needed or it failed) |                     | footer                    |
///
/// A place needs its fuller copy if it's a POI whose OSM element isn't known
/// ([Place.osm]) or a shared area with only a public ID and center.
///
/// As the card opens, a place tagged `wikidata` or `wikipedia` is looked up on
/// Wikimedia ([WikimediaScope]), once, for the card's About section and its facts
/// entry ([PlaceWiki], `place_about.dart`). Never in offline mode:
///
/// | Offline mode | Tags                   | Cached  | About and facts entry               |
/// |--------------|------------------------|---------|-------------------------------------|
/// | on           | any                    | any     | none, nothing asked                 |
/// | off          | neither tag            | -       | none, nothing asked                 |
/// | off          | either                 | yes     | what was found, at once             |
/// | off          | either                 | no      | the skeleton, then what's found;    |
/// |              |                        |         | none if nothing, or after [_wikiPatience] |
///
/// The lookup starts from the place as the card first has it with either tag (a pin
/// has `wikidata`), and isn't started again when the fuller copy arrives. An answer for
/// a card that's gone is dropped (the session's cache keeps it). Turned off while the
/// card is open, offline mode takes the sections away; turned on, it starts the lookup.
///
/// A transit stop or station shows its next departures ([StopDepartures],
/// `place_departures.dart`), matched from the place once it's settled, so its numbers
/// are known: the skeleton until then. Tapping one opens its route from the stop.
class PlacePage extends StatefulWidget {
  const PlacePage({super.key, required this.id, this.shared});

  final String id;
  final SharedPlaceSource? shared;

  static const _end = #placeEnd;

  /// All the card showing, or the full screen if it's longer.
  static const endAnchor = SheetAnchor.section(_end);

  @override
  State<PlacePage> createState() => _PlacePageState();
}

class _PlacePageState extends State<PlacePage> with RouteAware {
  static const _header = #placeHeader;

  /// The one anchor: the glance showing.
  static const _glance = SheetAnchor.section(_header);

  /// A fling up carries on into scrolling, so reading the card is one motion.
  static const _range = SheetRange(
    _glance,
    PlacePage.endAnchor,
    carriesIntoScroll: true,
  );

  Place? _place;
  final _selection = Object();
  List<SharedCopy> _shared = const [];
  Place? _seeding;

  /// The place as the card first had it, which the glance is drawn from.
  Place? _first;
  bool _missing = false;
  bool _fetched = false;

  /// Whether the place's fuller copy has been asked for, and whether all there is to
  /// know of it is in (see the class's documentation).
  bool _fillingIn = false;
  bool _settled = false;

  /// Whether the map has been sent to the place.
  bool _focused = false;
  StreamSubscription<Place?>? _watch;
  StreamSubscription<SavedTree>? _watchSaved;
  StreamSubscription<UnitSystem>? _watchUnits;
  late SparkleMapController _map;

  SavedTree? _savedTree;
  List<SavedPlace> get _copies => _savedTree?.copiesOf(widget.id) ?? const [];

  /// The app's [unitSystem] setting, resolved for the device's region as each build
  /// shows it.
  UnitSystem _units = UnitSystem.locale;

  /// This page's route animation: once it has come all the way in, the page is leaving
  /// whenever it's less than all the way in (closing, or a back gesture under way).
  Animation<double>? _route;
  bool _arrived = false;
  bool _leaving = false;

  /// Whether the map was keeping the place in view when the page started leaving, to
  /// keep it in view again if the page stays after all.
  bool _hadSubject = false;

  /// Whether the app is in dark mode, which has a pin of its own.
  bool _dark = false;

  /// Whether directions are open over this card, drawing the map's trip themselves.
  bool _covered = false;

  /// Whether "All tags" or "Facts about this place" is open over this card, which
  /// leaves the map to it.
  bool _subpageOver = false;

  /// The card's Wikimedia lookup, once started, and where it is.
  WikiQuery? _wikiQuery;
  PlaceWiki? _wiki;

  /// A stop's or station's departures, once the place is settled.
  StopDepartures? _departures;

  /// How long the card waits for Wikimedia before letting the About section go.
  static const _wikiPatience = Duration(seconds: 12);

  ModalRoute<Object?>? _modalRoute;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _map = MapScope.of(context);
    final dark = Theme.of(context).brightness == Brightness.dark;
    if (dark != _dark) {
      _dark = dark;
      if (_place != null && !_covered) {
        showSelection(_map, _place, dark: dark, owner: _selection);
      }
    }
    _shared = sharedCopies(
      SharedMapsScope.maybeOf(context),
      widget.id,
      widget.shared,
    );
    if (_watch == null) {
      final places = StoreScope.of(context).places;
      final cached = places.cached(widget.id);
      if (!_seedShared(cached)) _place = cached;
      _watch = places.watch(widget.id).listen(_changed);
      if (_place != null) _arrive();
    } else {
      // The local maps may finish opening after a restored route has
      // already missed in both Drift and the offline index.
      _seedShared(_place);
    }
    _watchUnits ??= StoreScope.of(context).settings
        .watch(unitSystem)
        .listen((units) {
          if (units != _units) setState(() => _units = units);
        });
    _watchSaved ??= StoreScope.of(context).saved.watch().listen((tree) {
      setState(() => _savedTree = tree);
    });
    final modalRoute = ModalRoute.of(context);
    if (modalRoute != _modalRoute) {
      sheetPages.unsubscribe(this);
      if (modalRoute is PageRoute<Object?>) {
        sheetPages.subscribe(this, modalRoute);
      }
      _modalRoute = modalRoute;
    }
    // Offline mode turned off since the card opened: it can look the place up now.
    _lookUpWiki();
    final route = modalRoute?.animation;
    if (route != _route) {
      _route?.removeListener(_routeMoved);
      // Only from its changes: before its transition starts, it may say all the way in.
      _route = route?..addListener(_routeMoved);
    }
  }

  @override
  void dispose() {
    sheetPages.unsubscribe(this);
    _watch?.cancel();
    _watchSaved?.cancel();
    _watchUnits?.cancel();
    _route?.removeListener(_routeMoved);
    _departures?.dispose();
    clearSelection(_map, _selection);
    super.dispose();
  }

  void _changed(Place? place) {
    if (_seedShared(place)) return;
    if (place == null) {
      _fetch();
      return;
    }
    if (place == _place && !_missing) return;
    // Follow a corrected pin only while the map still tracks our seed.
    // Panning by hand, leaving, or opening directions releases it.
    final previous = _place;
    if (previous != null &&
        isSharedFallback(previous) &&
        previous.center != place.center &&
        !_covered &&
        !_leaving &&
        _map.hasSubject) {
      _focused = false;
    }
    setState(() {
      _place = place;
      _missing = false;
    });
    _arrive();
  }

  // Keep selection, the name in the glance and Directions on the same
  // copy. Only the frontmost card can refresh a coordinate-only seed.
  bool _seedShared(Place? existing) {
    if (_covered ||
        _leaving ||
        _shared.isEmpty ||
        (existing != null && !isSharedFallback(existing))) {
      return false;
    }
    final point = sharedFallback(_shared, widget.id);
    if (point == null || point.center == existing?.center) return false;
    if (_seeding != point) {
      _seeding = point;
      unawaited(_writeShared(point));
    }
    return true;
  }

  Future<void> _writeShared(Place point) async {
    try {
      await StoreScope.of(context).places
          .put(point, replaceIf: isSharedFallback);
    } on Object {
      if (mounted && _place == null && _seeding == point) {
        setState(() => _missing = true);
      }
    } finally {
      if (_seeding == point) _seeding = null;
    }
  }

  /// The place is in, or changed: the first time, it's what the glance shows, and if
  /// it's a map pin, its fuller copy is asked for.
  void _arrive() {
    final place = _place!;
    if (_first == null) {
      _first = place;
      // A place just fetched is as full as the geocoder has it.
      if (_needsFillingIn(place) && !_fetched) {
        unawaited(_fillIn());
      } else {
        _settled = true;
      }
    }
    _lookUpWiki();
    _startDepartures();
    _show();
  }

  /// Starts asking for a stop's or station's departures, once the place is settled and
  /// if it's one.
  void _startDepartures() {
    final place = _place;
    if (_departures != null || !_settled || place == null) return;
    final stop = OsmStop.of(place.tags, place.center);
    final scope = NearbyTransitScope.maybeOf(context);
    if (stop == null || scope == null) return;
    _departures =
        StopDepartures(source: scope.source, stop: stop, clock: scope.clock)
          ..addListener(_departuresChanged)
          ..covered = _covered || _subpageOver
          ..start();
  }

  void _departuresChanged() {
    if (mounted) setState(() {});
  }

  /// Opens [route]'s [page] from its stop, over the card.
  void _openRoute(NearbyRoute route, HeadsignPage page) {
    unawaited(
      context.push<void>(
        routeDetailLocation(
          feed: route.feed,
          routeId: route.route.id,
          stopId: page.stop.id,
          headsigns: page.headsigns,
        ),
        extra: route,
      ),
    );
  }

  /// Starts the card's Wikimedia lookup, if it hasn't started and it can (see the
  /// class's documentation). From a frame being built, [later] if not.
  void _lookUpWiki({bool later = false}) {
    final place = _place;
    if (_wikiQuery != null || place == null) return;
    final wikimedia = WikimediaScope.maybeOf(context);
    final mode = OfflineModeScope.maybeRead(context);
    if (wikimedia == null || mode == null) return;
    final query = WikiQuery.fromTags(
      place.tags,
      device: WidgetsBinding.instance.platformDispatcher.locales,
    );
    if (query == null) return;
    switch (mode.value) {
      case true:
        return;
      case null:
        // Milliseconds after launch, the setting not read yet.
        unawaited(
          mode.current().then((_) {
            if (mounted) _lookUpWiki(later: true);
          }),
        );
        return;
      case false:
    }
    _wikiQuery = query;
    final known = wikimedia.cached(query);
    final wiki = known == null
        ? const PlaceWiki.loading()
        : known.isEmpty
        ? null
        : PlaceWiki.done(known);
    if (later) {
      setState(() => _wiki = wiki);
    } else {
      _wiki = wiki;
    }
    if (known == null) unawaited(_awaitWiki(wikimedia, query));
  }

  /// Waits for the lookup, and shows what it found; nothing if it found nothing,
  /// failed, or took too long.
  Future<void> _awaitWiki(Wikimedia wikimedia, WikiQuery query) async {
    WikiAbout? about;
    try {
      about = await wikimedia.about(query).timeout(_wikiPatience);
    } on Object catch (e) {
      debugPrint('wikimedia for ${widget.id}: $e');
    }
    if (!mounted) return;
    setState(() {
      _wiki = about == null || about.isEmpty ? null : PlaceWiki.done(about);
    });
  }

  /// Whether the geocoder can add detail to a map pin or shared area.
  bool _needsFillingIn(Place place) =>
      (place.kind == 'poi' ||
          (place.kind == 'admin' &&
              place.name == null &&
              isPublicPlaceId(place.id))) &&
      place.osm == null &&
      !isLocalPlaceId(place.id) &&
      pointOfPlaceId(place.id) == null;

  /// Asks the geocoder for the place's fuller copy, once, into the store, where the
  /// card hears of it; then the sections are settled, whatever the answer.
  Future<void> _fillIn() async {
    if (_fillingIn) return;
    _fillingIn = true;
    final places = StoreScope.of(context).places;
    final geocoders = GeocoderScope.of(context);
    try {
      final mode = OfflineModeScope.maybeRead(context);
      final online = !(await mode?.current() ?? true);
      final place = await geocoders.chosen(online: online).place(widget.id);
      if (place != null) await places.put(place);
    } on Object catch (e) {
      debugPrint('filling in ${widget.id}: $e');
    }
    if (!mounted) return;
    setState(() => _settled = true);
    _startDepartures();
  }

  /// Opens "All tags" over the card, leaving the map as it is.
  void _showTags() {
    _subpageOver = true;
    unawaited(context.push<void>(placeTagsLocation(widget.id)));
  }

  /// Opens "Facts about this place" over the card, leaving the map as it is.
  void _showFacts() {
    _subpageOver = true;
    unawaited(context.push<void>(placeFactsLocation(widget.id)));
  }

  @override
  void didPushNext() {
    if (!_subpageOver) _covered = true;
    _departures?.covered = true;
  }

  /// Directions closed: the place is what the map shows again. Gone back to straight
  /// from the navigation screen, which leaves the map tilted and turned to the road
  /// ahead, it comes back flat and north up, as directions would.
  @override
  void didPopNext() {
    _departures?.covered = false;
    if (_subpageOver) {
      _subpageOver = false;
      return;
    }
    _covered = false;
    final place = _place;
    if (_seedShared(place)) {
      _focused = false;
      return;
    }
    showSelection(_map, place, dark: _dark, owner: _selection);
    if (place != null) {
      focusPlace(_map, place, flat: NavigationScope.of(context).screen.shown);
    }
  }

  /// Fetch the place from the geocoder, once, into the store.
  Future<void> _fetch() async {
    if (_fetched) return;
    final places = StoreScope.of(context).places;
    _fetched = true;
    // No geocoder has a place known only by where it is, but its ID says where.
    if (droppedPinFromId(widget.id) case final pin?) {
      await places.put(pin);
      return;
    }
    if (pointOfPlaceId(widget.id) case final point?) {
      await places.put(pointPlace(point));
      return;
    }
    if (isSharedPoint(widget.id)) {
      setState(() => _missing = true);
      return;
    }
    final geocoders = GeocoderScope.of(context);
    try {
      // From where search goes: the place's ID is the one search found it by. Only the
      // device has its own IDs.
      final mode = OfflineModeScope.maybeRead(context);
      final online =
          !(await mode?.current() ?? true) && !isLocalPlaceId(widget.id);
      final place = await geocoders.chosen(online: online).place(widget.id);
      if (place != null) {
        await places.put(place);
        return;
      }
    } on Object catch (e) {
      debugPrint('fetching ${widget.id}: $e');
    }
    if (mounted && _place == null) setState(() => _missing = true);
  }

  /// Show the place on the map, and the first time, send the map to it. The map keeps
  /// it in what the sheet leaves uncovered from then on, as the sheet settles here and
  /// moves, until it's moved by hand.
  void _show() {
    // Directions over the card draw the map's trip themselves: a second pin here would
    // mark a place that may no longer be the destination.
    if (_covered) return;
    final place = _place;
    showSelection(_map, place, dark: _dark, owner: _selection);
    if (place == null || _focused) return;
    _focused = true;
    focusPlace(_map, place);
  }

  /// As the page leaves, let the camera go, so the sheet growing back to the page
  /// below's height doesn't zoom the map out to keep the place in view. If it comes
  /// back (a back gesture let go of), keep the place in view again, unless the map had
  /// been moved by hand.
  void _routeMoved() {
    final shown = (_route?.value ?? 1) >= 1;
    if (!_arrived) {
      _arrived = shown;
    } else if (!shown && !_leaving) {
      _leaving = true;
      _hadSubject = _map.hasSubject;
      _map.clearSubject();
    } else if (shown && _leaving) {
      _leaving = false;
      final place = _place;
      if (_hadSubject && place != null) focusPlace(_map, place);
    }
  }

  /// Saves the place to the top of Saved, offering to file it in a list.
  Future<void> _save() async {
    final saved = StoreScope.of(context).saved;
    await saved.savePlace(widget.id);
    if (!mounted) return;
    showSheetMessage(
      context,
      'Saved',
      bottomOnFullSheet: true,
      action: 'Move…',
      onAction: _moveSaved,
    );
  }

  /// Moves the copy just saved at the top level.
  Future<void> _moveSaved() async {
    final saved = StoreScope.of(context).saved;
    final item = _copies.where((copy) => copy.parent == null).firstOrNull;
    if (item == null) return;
    final picked = await showDestinationPicker(
      context,
      items: [item],
      unavailable: {item.parent},
    );
    if (picked == null || !mounted) return;
    await saved.move([item], picked.list);
  }

  /// Each copy has its own details. Only edit them here when there is just one.
  Future<void> _manage() async {
    final copies = _copies;
    if (copies.isEmpty) return;
    if (copies.length > 1) return _manageLists();

    final saved = StoreScope.of(context).saved;
    final place = copies.single;
    final fields = await showEditItem(context, place, destinations: _savedTree);
    if (fields == null || !mounted) return;
    if (!fields.remove && fields.list == place.parent) {
      await saved.edit(
        place,
        name: fields.name,
        note: fields.note,
        emoji: fields.emoji,
      );
      return;
    }
    final undo = fields.remove
        ? await saved.delete([place])
        : await saved.editAndMove(
            place,
            to: fields.list,
            name: fields.name,
            note: fields.note,
            emoji: fields.emoji,
          );
    if (!mounted) return;
    showSheetMessage(
      context,
      fields.remove
          ? 'Removed from Saved'
          : 'Moved to ${destinationName(_savedTree!, fields.list)}',
      bottomOnFullSheet: true,
      action: 'Undo',
      onAction: () => unawaited(saved.restore(undo)),
    );
  }

  /// Asks which lists the place should be in, and puts it there, with Undo.
  Future<void> _manageLists() async {
    final saved = StoreScope.of(context).saved;
    final before = {for (final copy in _copies) copy.parent};
    final after = await showManageSaved(context, placeId: widget.id);
    if (after == null || !mounted) return;
    final undo = await saved.setLocations(widget.id, after);
    final added = after.difference(before);
    final removed = before.difference(after);
    if (!mounted || (added.isEmpty && removed.isEmpty)) return;
    final tree = await saved.watch().first;
    if (!mounted) return;
    showSheetMessage(
      context,
      switch ((added.toList(), removed.toList())) {
        _ when after.isEmpty => 'Removed from Saved',
        ([final one], []) => 'Added to ${destinationName(tree, one)}',
        ([], [final one]) => 'Removed from ${destinationName(tree, one)}',
        _ => 'Updated where it\'s saved',
      },
      bottomOnFullSheet: true,
      action: 'Undo',
      onAction: () => unawaited(saved.restore(undo)),
    );
  }

  /// The glance's actions, from what [place] (as the card first had it) says.
  List<PlaceAction> _actions(Place place) {
    final cupertino = isCupertinoOf(context);
    final symbols = AppSymbols.of(context);
    final icons = actionIcons(cupertino);
    final isSaved = _copies.isNotEmpty;
    final links = glanceLinks(place.tags);
    final directions = PlaceAction(
      filled: true,
      icon: icons.directions,
      label: 'Directions',
      onPressed: () => context.push<void>(directionsLocation(widget.id)),
    );
    final save = PlaceAction(
      icon: isSaved ? symbols.saved : symbols.save,
      label: isSaved ? 'Manage' : 'Save',
      // Saved is read after the card shows: the button doesn't grow when it says so.
      roomFor: const ['Save', 'Manage'],
      // Until Saved is read, there's no knowing which it is.
      onPressed: _savedTree == null
          ? null
          : isSaved
          ? _manage
          : _save,
    );
    final reach = [
      for (final link in links)
        PlaceAction(
          icon: link.kind == LinkKind.phone ? icons.call : icons.website,
          label: link.label,
          onPressed: () => openPlaceLink(link.uri),
        ),
    ];
    // Apple's cards end with Save; Material leads with its two labelled actions.
    return cupertino
        ? [directions, ...reach, save]
        : [directions, save, ...reach];
  }

  @override
  Widget build(BuildContext context) {
    final place = _place;
    final maps = SharedMapsScope.maybeRead(context);
    final copies = _shared;
    final first = sharedGlance(_first, place, copies);
    final now = DirectionsScope.of(context).clock();
    // A pin with no readable hours may acquire them later. Keep that
    // disclosure in the details so the actions don't move under a finger.
    final hours = place == null ? null : PlaceHours.fromTags(place.tags);
    final inGlance =
        hours?.parsed != null &&
        (identical(first, place) ||
            (first != null && PlaceHours.fromTags(first.tags)?.parsed != null));
    void close() => context.canPop() ? context.pop() : context.go('/');
    // Offline mode, turned on while the card is open, takes Wikimedia's sections away.
    final online = OfflineModeScope.maybeOf(context)?.value == false;
    return SheetContent(
      // Pulled down out of sight, it leaves for home, where the bar comes back.
      collapsible: true,
      onCollapsed: () => goHomeCollapsed(context),
      anchors: const [_glance],
      freeRanges: const [_range],
      slivers: [
        if (first != null && isCupertinoOf(context))
          PlaceTitleBar(place: first, onClose: close),
        SliverToBoxAdapter(
          child: SheetSection(
            id: _header,
            child: PlaceGlance(
              place: first,
              missing: _missing,
              hours: inGlance ? hours : null,
              actions: first == null ? const [] : _actions(first),
              onClose: close,
            ),
          ),
        ),
        SliverToBoxAdapter(
          child: SheetSection(
            id: PlacePage._end,
            child: place == null
                ? const SizedBox.shrink()
                : PlaceSections(
                    place: place,
                    hours: inGlance ? null : hours,
                    social: socialSection(maps, place, copies, first?.name),
                    now: now,
                    units: _units.onDevice,
                    settled: _settled,
                    onAllTags: _showTags,
                    wiki: online ? _wiki : null,
                    onFacts: _showFacts,
                    transit: transitSections(
                      tags: place.tags,
                      // Until it's settled, the skeleton; then only if it's asking.
                      stop:
                          OsmStop.of(place.tags, place.center) != null &&
                          (!_settled || _departures != null),
                      departures: _departures,
                      onOpen: _openRoute,
                    ),
                  ),
          ),
        ),
      ],
    );
  }
}
