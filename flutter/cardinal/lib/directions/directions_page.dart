import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show PlatformDispatcher;

import 'package:flutter/rendering.dart';
import 'package:flutter/scheduler.dart';

import 'package:flutter/foundation.dart' show listEquals;

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoActivityIndicator, CupertinoIcons, CupertinoSearchTextField;
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:routing/routing.dart';
import 'package:sparkle/sparkle.dart';

import '../geocoder/address.dart';
import '../geocoder/geocoder.dart' hide Viewport;
import '../l10n/app_localizations.dart';
import '../map/location.dart';
import '../map/map.dart';
import '../map/map_cover.dart';
import '../map/route_layer.dart';
import '../map/selection.dart';
import '../navigation/navigation_scope.dart';
import '../offline/offline_mode.dart';
import '../go/go_start.dart';
import '../routes.dart';
import '../saved/saved_feedback.dart';
import '../saved/saved_names.dart';
import '../search/place_search.dart';
import '../settings/accessibility.dart';
import '../sheet/sheet.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/app_visibility.dart';
import '../ui/cupertino_search_row.dart';
import '../ui/startup_offers.dart';
import '../units.dart';
import 'callouts.dart';
import 'connections.dart';
import 'departure_legs.dart';
import 'directions.dart';
import 'fade_layers.dart';
import 'followed_journey.dart';
import 'format.dart';
import 'journey_list.dart';
import 'mode_tabs.dart';
import 'option_row.dart';
import 'route_source.dart';
import 'scrub.dart';
import 'scrub_marker.dart';
import 'scrub_track.dart';
import 'transit_plan.dart';
import 'transit_sheet.dart';
import 'transit_timeline.dart';
import 'trip_buttons.dart';
import 'trip_card.dart';
import 'trip_details_page.dart';

/// How often transit is planned again while its journeys, or one of them in Trip
/// details, show.
const transitRefresh = Duration(seconds: 30);

/// The least time between two plans asked for by the clock ([clockRefresh]), and how
/// long after a plan arrives with a journey it already can't make the clock asks again.
const clockRefreshGap = Duration(seconds: 5);

/// When the clock has transit planned again, besides every [transitRefresh]: just after
/// the soonest of a plan's journeys to [leave] (each one's time to set out) can no
/// longer be made, so no row says "Go now" for one that's gone. With what follows:
///
/// | The plan | Then |
/// |---|---|
/// | has a journey whose time to leave passed before it [arrived], and didn't answer the clock ([byClock]) | asked again [clockRefreshGap] after it arrived, once |
/// | otherwise | asked again just after the soonest time to leave that was still to come when it arrived, and that hasn't been asked for under this plan ([spent]) |
/// | has none of those | not asked again by the clock |
/// | any | never sooner than [clockRefreshGap] after the clock [last] asked |
///
/// So a planner that keeps answering with a journey that's already gone is asked once
/// more, a few seconds on, and not again until the next [transitRefresh], and one that
/// fails isn't asked again for the same journey. Returns when to ask, and what that
/// spends: the time to leave asked for, or, for the ask after a gone journey, when the
/// plan arrived, so no time to leave up to then is asked for again.
({DateTime at, DateTime spends})? clockRefresh({
  required Iterable<DateTime> leave,
  required DateTime arrived,
  required bool byClock,
  DateTime? spent,
  DateTime? last,
}) {
  ({DateTime at, DateTime spends})? ask;
  if (!byClock && spent == null && leave.any((t) => t.isBefore(arrived))) {
    ask = (at: arrived.add(clockRefreshGap), spends: arrived);
  } else {
    DateTime? soonest;
    for (final t in leave) {
      if (t.isBefore(arrived) || (spent != null && !t.isAfter(spent))) continue;
      if (soonest == null || t.isBefore(soonest)) soonest = t;
    }
    if (soonest != null) {
      ask = (at: soonest.add(const Duration(microseconds: 1)), spends: soonest);
    }
  }
  if (ask == null || last == null) return ask;
  final earliest = last.add(clockRefreshGap);
  return ask.at.isBefore(earliest) ? (at: earliest, spends: ask.spends) : ask;
}

/// How long after the last finger lifts a newer plan waits before it adds, drops or
/// moves rows, so nothing is tapped as it goes from under the finger.
const structureSettle = Duration(milliseconds: 400);

/// Directions to the place with [to], as a choice among the ways to get there: the
/// trip's two ends, a tab for each way of traveling with its best time, and that way's
/// options as rows, with the routes on the map. The buttons pinned under the rows act
/// on the selected one: Steps and Start on a route, Trip details on a transit journey.
///
/// Trips over [longTripMeters] need confirmation and offer only driving and
/// transit. Otherwise every way is asked as soon as the trip has two ends. Each tab
/// fills in when its answer comes. The selected row is held in view wherever the sheet
/// is: it stops above the buttons as the rest of the sheet passes behind it.
///
/// It's showing the trip, or editing one of its ends:
///
/// | In | When | Then |
/// |---|---|---|
/// | opening | | the sheet comes to rest on the header and up to three rows, in no more than 60% of the window; the trip shows nothing until the way last chosen is read, then fades in as that way |
/// | showing the trip | a field is tapped | editing it: full, keyboard up, the field's text selected; the trip (ends, tabs, rows, the held row, buttons) fades out as the search fades in |
/// | editing | a place or My Location is chosen | that's the end; showing the trip, at the header anchor, the keyboard going; the ends, tabs, rows and buttons fade in as the search, as it was, fades out where it was, not to be tapped |
/// | editing | back | showing the trip, with both ends and the sheet as they were before editing |
/// | showing the trip | X, or back | the place's card |
/// | showing the trip | an end changes, or the ends are swapped | every way is asked again: placeholders, then its options, the first selected |
/// | showing the trip | another tab is tapped | that way's options, as they were left, fading in over the last way's where each is; the held row and the buttons fade to its own in place; nothing is asked; iOS makes room for the transit controls if needed |
/// | a way loading, or the start being found | | three placeholder rows, the first held; its tab's time empty; the buttons disabled |
/// | a way loading | its options arrive | its rows fade in where the placeholders were, the first selected; its tab's time fades in |
/// | a way loading | there's no route or journey, or asking failed | the message in the first row's place, held; a dash on its tab; the buttons disabled |
/// | either end missing | | the message asking for them, in the first row's place, held; the tabs' times empty |
/// | showing a street way | a row, or its callout on the map, is tapped | that route selected: its row filled and held, the map's highlight on it |
/// | showing a street way | Steps | the steps page, pushed; back returns here, the sheet where it was |
/// | showing a street way | Start | navigating the selected route |
/// | showing transit | | over the rows, how live the times are, how stops are reached, and the times along the rows' axis; the first journey selected, and the only one on the map |
/// | showing transit | a journey is tapped | that journey selected: its row filled and held, the map showing it alone |
/// | showing a way's options | a row's graph is dragged sideways, or a screen reader steps along it | scrubbing: the row selected (for transit, its journey drawn where the map is); what was held stays held, so a row cut off by the buttons stays put; a hairline at the finger, the readout in place of when it arrives (or of a journey's times), and the marker on the map, which pans as little as it must when the marker leaves what shows, but not while the map is moved by hand |
/// | scrubbing | the finger lifts, or a second passes after the screen reader's last step | the readout fades back; the row is held, rising into the dock if it's cut off; the marker fades a second later |
/// | showing transit | how stops are reached is chosen from its menu | transit asked again that way: placeholders, then its journeys |
/// | showing transit | Trip details | the selected journey's Trip details, pushed: the journey from its top, the sheet at 40% so the map shows it |
/// | Trip details showing | back | the journeys, the sheet and the list where they were left |
/// | showing transit, or Trip details over it, the app in front | [transitRefresh] since transit last answered | transit planned again; what shows stays as it is until the answer, and if planning fails |
/// | showing transit, or Trip details over it, the app in front | the soonest journey listed can no longer be made: just after its time to leave, as [clockRefresh] has it | transit planned again, as above; no sooner than [clockRefreshGap] after the clock last asked, nor while a refresh is under way |
/// | transit planned again | the new plan has the same journeys in the same order | each row's times and timeline ease to the new ones, in place |
/// | transit planned again | the new plan adds, drops or reorders journeys | once no finger is down, and [structureSettle] after: rows grow in, shrink out and slide; the selected journey stays selected and held if it's still there, and the first is selected if not |
/// | Trip details showing, transit planned again | the new plan has a journey whose rides are the departures now taken, every ride connected | once no finger is down: it's open on that one, as for the same journey, the departures chosen kept; the list under it selects it (unless it's the journey opened), which neither moves the map nor the page over it, so back lands on it |
/// | Trip details showing, transit planned again | the open journey is in the new plan (and none as above) | once no finger is down: it stays open, its times ease, the departures chosen kept |
/// | Trip details showing, transit planned again | the open journey isn't in the new plan | once no finger is down: it stays open on the journey as it was, each ride's departures as last looked up, or as the new plan lists them between its stops where it does, the departures chosen kept as far as they can be; the map goes on drawing it. Each ride's departures are asked for between its stops, once for that plan |
/// | Trip details showing a journey the plan hasn't | a ride's departures looked up arrive | once no finger is down, and [structureSettle] after: the ride's departures are those, the journey re-timed by them, on the map too |
/// | Trip details showing a journey the plan hasn't | a newer plan is shown, Trip details closes, or transit is asked again | what's being looked up is given up on |
/// | Trip details showing | the clock passes the last moment one of the first ride's departures can be made | once no finger is down, and [structureSettle] after: it's missed, and the journey re-timed, on the map too |
/// | Trip details showing | transit is asked again (an end, or how stops are reached, changed) | back to the journeys |
/// | any | the text is so large for the window that a held row, the ends and tabs, and the buttons don't fit with the sheet as high as it goes | no row is held, in any way or state: the selected row is one of the list's like any other, still filled; the anchors show the buttons with only the handle over them, and with the ends and tabs; a callout tapped selects its route without bringing its row into view |
/// | any | the window or the text size changes so they fit again, or no longer do | a row held, or none, from that frame on, the anchors moving with it as they do with the rest of the layout |
///
/// The sheet rests at two anchors, each with the held row above the buttons: with
/// only the handle over it, and with the ends and tabs over it. From the second up it
/// rests wherever it's let go. A fling stops at the second only if it's slow by the
/// time it gets there ([headerGravity]); otherwise one swipe carries the sheet from the
/// first up into the list, or from the list down to the first. The rows, the placeholders and the message are one
/// height in every way, and so are the buttons, so the anchors are the same in every
/// way and state. Where no row is held, the anchors are the same without it.
class DirectionsPage extends StatefulWidget {
  const DirectionsPage({super.key, required this.to, this.from, this.mode});

  /// The ID of the place to go to.
  final String to;

  /// The ID of the place to start from, as another app asked (see `MapRequests`), or
  /// null to start from where you are.
  final String? from;

  /// The way of traveling to show first, as another app asked, or null for the one
  /// last chosen.
  final TravelMode? mode;

  /// The trip's ends and the tabs.
  static const _headerSection = #directionsHeader;

  /// How hard the sheet's header anchor ([headerAnchor]) holds a fling passing over
  /// it, in logical pixels per second (see [SheetAnchor.gravity]): a fling still going
  /// at least this fast when it gets there carries on, down to where only the held
  /// row and the buttons show or up into the list, and a slower one stops with the
  /// ends and tabs showing. So one swipe gets between the two, and a gentle one stops
  /// on the way.
  ///
  /// Tuned by feel on the phone.
  static const headerGravity = 2400.0;

  /// Where the sheet rests with the ends and tabs showing, over the held row or, where
  /// no row is held, over the buttons. A waypoint between the sheet's lowest anchor
  /// and the list, not a guard: see [headerGravity].
  ///
  /// The one value for the page's anchors, the end of its range, and whatever moves
  /// the sheet there or asks whether it's there, as an anchor is the same as another
  /// only with the same gravity.
  static const headerAnchor = SheetAnchor.section(
    _headerSection,
    gravity: headerGravity,
  );

  @override
  State<DirectionsPage> createState() => _DirectionsPageState();
}

class _DirectionsPageState extends State<DirectionsPage>
    with TickerProviderStateMixin {
  /// Ends under the last row the sheet first opens to show.
  static const _opening = #directionsOpening;

  /// How often the times that follow the clock are shown again: when a route
  /// arrives, how long until a journey does, and "Go in".
  static const _tick = Duration(seconds: 30);

  /// From the header anchor up the sheet rests wherever it's let go, with no anchor at
  /// the top to spring to, and a fling up carries on into scrolling the list.
  static const _tripRange = SheetRange(
    DirectionsPage.headerAnchor,
    SheetAnchor.full(),
    carriesIntoScroll: true,
  );

  /// Space kept around the routes, in logical pixels.
  static const _margin = 48.0;

  /// The closest the map moves in to show a short trip.
  static const _maxZoom = 17.0;

  /// Transit's list, among the lists of [OptionList]s' slots.
  static const _transitGroup = #transit;

  /// How long the map has to be still for the callouts to move.
  static const _calloutDelay = Duration(milliseconds: 150);

  /// How far a callout's point stays from the edge of what's showing, in logical pixels:
  /// enough for the bubble, which sits above the point.
  static const _calloutMargin = EdgeInsets.fromLTRB(44, 40, 44, 4);

  /// How far the scrub marker is kept from the edge of what's showing of the map, in
  /// logical pixels, before the map pans to keep it in view.
  static const _scrubMargin = EdgeInsets.all(32);

  /// How long the map pans for to bring the scrub marker back into view.
  static const _scrubPan = Duration(milliseconds: 300);

  /// How long after the last finger lifts from the map, and the map stops moving, it's
  /// taken to be done with the gesture.
  static const _mapSettle = Duration(milliseconds: 300);

  Directions? _directions;
  late SparkleMapController _map;
  SheetController? _sheet;
  PlaceSearch? _search;
  SettingsStore? _settings;
  StreamSubscription<Place?>? _watchTo;
  StreamSubscription<Place?>? _watchFrom;
  StreamSubscription<SavedTree>? _watchSaved;
  StreamSubscription<UnitSystem>? _watchUnits;

  /// The app's [unitSystem] setting, resolved for the device's region as each build shows
  /// distances, so a change to either shows at once. The default stands until the setting
  /// is read.
  UnitSystem _units = UnitSystem.locale;
  StreamSubscription<int>? _taps;
  StreamSubscription<bool>? _watchWheelchair;

  /// How transit last got to and from stops, or null if that's never been chosen.
  TransitAccess? _rememberedAccess;
  Timer? _calloutTimer;
  Timer? _clock;

  /// Whether the way last chosen has been read. Until it has, the trip is laid out,
  /// for the sheet to come to rest on, but none of it shows, so the page is never
  /// seen in one way and then another.
  bool _ready = false;

  /// Whether the start has been looked for too, so the first questions have been
  /// asked if they could be.
  bool _resumed = false;

  /// What shows of the trip, which keeps its state as it goes from the sheet's
  /// content to fading out over the search for an end, and back.
  final _tripKey = GlobalKey();

  /// How far the trip was scrolled when an end was last tapped, for it to fade out
  /// where it was.
  double _tripScrolled = 0;

  /// Where to return on Cancel, relative to the header and full height.
  double _beforeEditing = 0;

  late final AppLifecycleListener _lifecycle = watchAppVisibility(() {
    _scheduleRefresh();
    if (appVisible) _retime();
  });

  /// Plans transit again when it runs out.
  Timer? _refreshTimer;

  /// Plans transit again when the soonest of its journeys can no longer be made
  /// ([clockRefresh]); with when the plan showing arrived, whether it answered the
  /// clock, what the clock has asked for under it, when the clock last asked, and
  /// whether the refresh last asked for was the clock's.
  Timer? _clockRefreshTimer;
  DateTime? _planArrived;
  bool _planByClock = false;
  DateTime? _clockSpent;
  DateTime? _lastClockRefresh;
  bool _refreshByClock = false;

  /// Transit's plan and whether it was loading, as last seen, and when it last
  /// answered.
  TransitPlan? _transitPlan;
  bool _transitLoading = false;
  DateTime? _transitAnswered;

  /// The fingers down anywhere in the window.
  final _pointers = <int>{};

  /// The fingers that went down on the map, out from under the sheet, and the time
  /// after the last lifted until the map is still.
  final _mapPointers = <int>{};
  Timer? _mapSettling;

  /// Whether the map is being moved by hand, or still moving from it.
  bool get _mapTouched => _mapPointers.isNotEmpty || _mapSettling != null;

  /// The row being scrubbed, and the slot that was held when the scrub started, which
  /// stays held until it ends: a row selected by a scrub rises into the dock only once
  /// the finger lifts, as one that's tapped does.
  Object? _scrubbing;
  Object? _scrubHeld;

  /// The slot held as the page was last built.
  Object? _held;

  late final _scrubSink = ScrubSink(
    onStart: _scrubStarted,
    onMove: _scrubMoved,
    onEnd: _scrubEnded,
  );

  late final _marker = ScrubMarker(
    map: _map,
    vsync: this,
    onPlaced: _keepInView,
  );

  /// Runs for [structureSettle] after the last of them lifts.
  Timer? _settling;

  /// How much the trip shows, with its rows and buttons: none of it until the way
  /// last chosen is read, then all, but not while an end is edited.
  late final _chrome =
      AnimationController(
        vsync: this,
        value: 0,
        duration: const Duration(milliseconds: 200),
      )..addStatusListener(
        (status) => setState(() {
          // The search has faded out.
          if (status.isCompleted) _forgetLeft();
        }),
      );

  final _text = TextEditingController();
  final _focus = FocusNode(debugLabel: 'directions');

  /// The end being edited, if one is.
  RouteField? _editing;

  /// One press of Search waiting up to a second for the current query.
  Timer? _pendingSubmit;

  /// Identifies the choice being saved. Canceling or starting another edit
  /// invalidates it even if the same field and text come back.
  Object? _choosing;

  /// The search for the end last edited, as it was when editing ended, and the field
  /// of it, which keeps its state as it goes from the sheet's content to fading out
  /// over the trip.
  _LeftSearch? _left;
  final _inputKey = GlobalKey();

  /// Lets the search last edited go, once it's faded out or an end is edited again.
  void _forgetLeft() {
    _left?.offset.dispose();
    _left = null;
  }

  /// The transit journey the map shows, and which it is of which question's plans:
  /// the map moves to show another journey, not the same one planned again.
  Journey? _shownJourney;
  (int, JourneyKey)? _shownKey;

  /// Which of the times transit has been asked the journey open in Trip details is
  /// of.
  int _openQuestion = 0;

  /// Runs out when one of the open journey's first ride's departures can no longer be
  /// made.
  Timer? _missTimer;

  /// The journey open in Trip details, if one is, with the departures chosen of its
  /// rides, for the map to draw. This page holds it while Trip details is open, and
  /// closes it when transit is asked again for a changed trip.
  FollowedJourney? _open;

  /// The legs of the departures Trip details' journeys take other than the plan's,
  /// kept from one opening to the next while the plan lasts.
  late final DepartureLegs _legs;

  /// The app's `unitSystem` setting, for Trip details.
  final _tripUnits = ValueNotifier(UnitSystem.locale);

  List<SavedPlace> _saved = const [];

  /// The routes the map shows, and what's worked out from them.
  List<DirectionsRoute> _shownRoutes = const [];
  CalloutPlacer? _placer;
  List<Callout> _callouts = const [];

  bool _dark = false;

  /// Whether the navigation screen shows over this page, and has the map: while it does,
  /// this page draws only the destination's pin on it, which the trip leads to, and
  /// draws the rest of the trip again when it closes.
  NavigationScreen? _navigation;
  bool get _navigating => _navigation?.shown ?? false;

  /// Offline mode, followed so a problem is asked again once it changes.
  OfflineMode? _offlineMode;

  void _offlineModeChanged() {
    _cancelChoice();
    _directions?.askAgainForProblems();
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _map = MapScope.of(context);
    if (_cover == null) {
      if (pageKeyOf(context) case final page?) {
        _cover = MapCover(
          router: GoRouter.of(context),
          page: page,
          // Trip details, the steps and turn-by-turn: its own, which it draws for.
          own: (location, {required at}) => location.startsWith('$at/'),
          onChanged: _coverChanged,
        );
      }
    }
    final navigation = NavigationScope.of(context).screen;
    if (navigation != _navigation) {
      _navigation?.removeListener(_navigationChanged);
      _navigation = navigation..addListener(_navigationChanged);
    }
    final dark = Theme.of(context).brightness == Brightness.dark;
    final sheet = SheetScaffold.controllerOf(context);
    if (sheet != _sheet) {
      _sheet?.removeListener(_viewChanged);
      _sheet = sheet..addListener(_viewChanged);
    }
    if (_directions == null) {
      _start();
    } else if (dark != _dark) {
      _dark = dark;
      _drawRoutes();
    }
    _dark = dark;
  }

  void _start() {
    final scope = DirectionsScope.of(context);
    final store = StoreScope.of(context);
    _settings = store.settings;
    final geocoders = GeocoderScope.of(context);
    final offlineMode = _offlineMode = OfflineModeScope.maybeRead(context);
    _search = PlaceSearch(
      offline: geocoders.offline,
      online: geocoders.online,
      offlineMode: offlineMode,
      lang: PlatformDispatcher.instance.locale.toLanguageTag(),
    )..addListener(_searchChanged);
    final directions = _directions = Directions(
      routes: scope.routes,
      transit: scope.transit,
      location: scope.location,
    )..addListener(_changed);
    // Questions go to the server or the device as offline mode says: a problem from
    // one may not be the other's, as the messages saying to turn it off promise.
    offlineMode?.addListener(_offlineModeChanged);
    // The map draws one that's arrived along its own line.
    _legs = DepartureLegs(scope.transit)..addListener(_drawRoutes);
    // The place's card under this page has it, or is fetching it.
    final cached = store.places.cached(widget.to);
    if (cached != null) {
      directions.setEndpoint(RouteField.to, RouteEndpoint.place(cached));
    } else {
      _watchTo = store.places.watch(widget.to).listen((place) {
        if (place == null) return;
        _watchTo?.cancel();
        _watchTo = null;
        directions.setEndpoint(RouteField.to, RouteEndpoint.place(place));
      });
    }
    if (widget.from case final from?) _startFrom(from);
    _watchSaved = store.saved.watch().listen((tree) {
      setState(() => _saved = tree.allPlaces);
    });
    _watchUnits = store.settings.watch(unitSystem).listen((units) {
      _tripUnits.value = units;
      if (units != _units) setState(() => _units = units);
    });
    _taps = routeTaps.stream.listen(directions.select);
    _lifecycle;
    WidgetsBinding.instance.pointerRouter.addGlobalRoute(_pointer);
    _clock = Timer.periodic(_tick, (_) {
      if (!mounted) return;
      setState(() {});
      _retime();
    });
    _map.cameraMoved.addListener(_viewChanged);
    // This page's own pin marks the destination, which can change.
    showSelection(_map, null);
    unawaited(_resume(directions));
  }

  /// Starts with the mode last chosen, by wheelchair if that's the default, then from
  /// where you are. The default is followed if it changes while this page is open.
  ///
  /// The three settings are read at once, and the trip shows only once they're known,
  /// in the way last chosen from the first.
  Future<void> _resume(Directions directions) async {
    final settings = _settings!;
    final (wheelchair, access, mode) = await (
      settings.get(wheelchairByDefault),
      settings.get(lastTransitAccess),
      settings.get(lastTravelMode),
    ).wait;
    if (!mounted) return;
    _rememberedAccess = access;
    directions
      ..setWheelchair(wheelchair)
      ..setTransitAccess(transitAccess(access, wheelchair: wheelchair))
      ..setMode(widget.mode ?? mode);
    setState(() => _ready = true);
    _chrome.forward();
    _watchWheelchair = settings
        .watch(wheelchairByDefault)
        .listen(_wheelchairChanged);
    // A navigation request can open this page under the welcome and location
    // prompts. Check permission once they've been answered, without asking again.
    await StartupOffersScope.maybeOf(context)?.answeredSoFar();
    if (!mounted) return;
    await directions.startFromMyLocation();
    if (mounted) setState(() => _resumed = true);
  }

  /// Starts the trip from the place with [id] rather than from where you are. Once set,
  /// where you are no longer takes its place (see [Directions.startFromMyLocation]).
  void _startFrom(String id) {
    _watchFrom?.cancel();
    _watchFrom = null;
    final places = StoreScope.of(context).places;
    final cached = places.cached(id);
    if (cached != null) {
      _directions!.setEndpoint(RouteField.from, RouteEndpoint.place(cached));
      return;
    }
    // A place known only by where it is can be made again from its ID.
    if (pointOfPlaceId(id) case final point?) {
      unawaited(places.put(pointPlace(point)));
    }
    _watchFrom = places.watch(id).listen((place) {
      if (place == null) return;
      _watchFrom?.cancel();
      _watchFrom = null;
      _directions?.setEndpoint(RouteField.from, RouteEndpoint.place(place));
    });
  }

  /// Another app asked for directions to the same place, from another start or by
  /// another way.
  @override
  void didUpdateWidget(DirectionsPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    final directions = _directions;
    if (directions == null) return;
    if (widget.from case final from? when from != oldWidget.from) {
      _startFrom(from);
    }
    if (widget.mode case final mode? when mode != oldWidget.mode) {
      directions.setMode(mode);
    }
  }

  void _wheelchairChanged(bool wheelchair) {
    // Only an actual switch to wheelchair resets a previous transit choice.
    // The initial watch event must preserve choices made since that switch.
    if (wheelchair && !_directions!.wheelchair) _rememberedAccess = null;
    _directions!
      ..setWheelchair(wheelchair)
      ..setTransitAccess(
        transitAccess(_rememberedAccess, wheelchair: wheelchair),
      );
  }

  @override
  void dispose() {
    _cover?.dispose();
    _watchTo?.cancel();
    _watchFrom?.cancel();
    _watchSaved?.cancel();
    _watchUnits?.cancel();
    _taps?.cancel();
    _watchWheelchair?.cancel();
    _calloutTimer?.cancel();
    _clock?.cancel();
    _refreshTimer?.cancel();
    _clockRefreshTimer?.cancel();
    _settling?.cancel();
    _missTimer?.cancel();
    _mapSettling?.cancel();
    _marker.dispose();
    if (_directions != null) {
      _lifecycle.dispose();
      WidgetsBinding.instance.pointerRouter.removeGlobalRoute(_pointer);
    }
    _map.cameraMoved.removeListener(_viewChanged);
    _sheet?.removeListener(_viewChanged);
    _navigation?.removeListener(_navigationChanged);
    _offlineMode?.removeListener(_offlineModeChanged);
    // Only what's still this page's: go mode's screen, in its place, draws there.
    clearOwnLayers(_map, const [
      routeSource,
      routeCalloutSource,
      transitSource,
    ], owner: this);
    // The scrub marker's alone.
    _map.setGeoJson(scrubSource, empty);
    _directions?.dispose();
    // Trip details over this page may outlast it, as when the sheet's pages are taken
    // away without their back: its journey is closed before the legs it follows are
    // let go of, so nothing it does from here on asks for any.
    _open
      ?..removeListener(_chainChanged)
      ..lookedUp.removeListener(_relist)
      ..close();
    _legs.dispose();
    _tripUnits.dispose();
    _cancelChoice();
    _search?.dispose();
    _focus.dispose();
    _text.dispose();
    _chrome.dispose();
    _forgetLeft();
    super.dispose();
  }

  /// The navigation screen opened over this page, or closed: take the trip off the map
  /// for it but for the destination's pin, or draw it again and show all of it.
  /// Navigation leaves the map tilted and turned to the road ahead, so the routes come
  /// back flat and north up, as they were first shown, in the same flight that fits
  /// them.
  void _navigationChanged() {
    // Turn-by-turn under another page's, go mode's say, is that page's.
    if (!mounted) return;
    if (_covered) {
      // Turn-by-turn under another page's, go mode's say, is that page's; it may leave
      // the map turned and tilted, so it comes back flat.
      if (!_navigating) _flattenUncovered = true;
      return;
    }
    if (_navigating) {
      _calloutTimer?.cancel();
      _marker.hide();
      _callouts = const [];
      _drawRoutes();
      drawLayer(_map, routeCalloutSource, empty, owner: this);
    } else {
      _drawRoutes();
      _showAll(flat: true);
      _placeCallouts();
    }
  }

  /// Opens the selected route's steps over this page.
  void _openSteps() {
    unawaited(context.push(stepsLocation(widget.to), extra: _directions!));
  }

  /// The trip changed: redraw it, and if the routes are new, show them all and place
  /// their callouts.
  void _changed() {
    if (!mounted) return;
    final directions = _directions!;
    // Showing a newer plan tells this again, with it.
    if (_showRefreshed()) return;
    _followTransit();
    if (_navigating) {
      // Drawn as it is when navigation closes.
      setState(() {});
      return;
    }
    if (!identical(directions.routes, _shownRoutes)) {
      _shownRoutes = directions.routes;
      _placer = _shownRoutes.isEmpty ? null : CalloutPlacer(_shownRoutes);
      _showAll();
    }
    _followOpen();
    final journey = directions.journey;
    if (!identical(journey, _shownJourney)) {
      _shownJourney = journey;
      final key = switch (directions.plan) {
        final plan? when journey != null => (
          directions.transitQuestion,
          journeyKeys(plan.journeys)[directions.selectedJourney],
        ),
        _ => null,
      };
      // The same journey planned again is drawn again, where the map is; one a scrub
      // selects is drawn where the map is too, which pans only to follow the marker.
      // Trip details' journey stays the map's subject while it's open, whatever's
      // selected under it.
      if (key != _shownKey && _scrubbing == null && _open == null) {
        _showJourney();
      }
      _shownKey = key;
    }
    _followChain();
    _drawRoutes();
    _placeCallouts();
    setState(() {});
  }

  /// Keeps Trip details on its journey as transit's plan changes: open, on the
  /// journey as a newer plan of the same trip has it, with the departures chosen; or
  /// on the journey as it was, with the departures the newer plan lists between its
  /// rides' stops, if that plan doesn't have it; closed if the trip is another.
  void _followOpen() {
    final open = _open;
    if (open == null) return;
    final directions = _directions!;
    final plan = directions.plan;
    if (plan == null || directions.transitQuestion != _openQuestion) {
      open.close();
      return;
    }
    final adopted = open.follow(plan);
    // The list under it follows another journey adopted, so back lands on it, and
    // the map, which draws the open journey, doesn't move.
    if (adopted != null && directions.selectedJourney != adopted) {
      directions.selectJourney(adopted);
    }
  }

  /// Makes the open journey's first ride's departures as the clock has them now, once
  /// no finger is down and [structureSettle] after, as a newer plan is shown: a tile
  /// may turn Missed, and the rides re-time.
  void _retime() {
    final open = _open;
    if (!mounted || open == null || _touched) return;
    open.at();
    _scheduleMiss();
  }

  /// Has the open journey take the departures looked up between its rides' stops,
  /// once no finger is down and [structureSettle] after, as a newer plan is shown:
  /// tiles may come and go, and the rides re-time.
  void _relist() {
    final open = _open;
    if (!mounted || open == null || _touched) return;
    open.relist();
  }

  /// Sets [_retime] to run when the next of the open journey's first ride's
  /// departures can no longer be made.
  void _scheduleMiss() {
    _missTimer?.cancel();
    _missTimer = null;
    final at = _open?.chain.missesAt;
    if (at == null || !mounted) return;
    final wait = at.difference(DirectionsScope.of(context).clock());
    _missTimer = Timer(wait.isNegative ? Duration.zero : wait, () {
      _missTimer = null;
      _retime();
    });
  }

  /// Whether transit's journeys, or one of them in Trip details, are showing, with
  /// the app in front.
  bool get _transitShowing {
    final directions = _directions!;
    return _ready &&
        appVisible &&
        !_covered &&
        _editing == null &&
        directions.mode == TravelMode.transit &&
        !directions.needsConfirmation &&
        directions.from != null &&
        directions.to != null;
  }

  /// Notes when transit answers, and has it planned again in time.
  void _followTransit() {
    final options = _directions!.options(TravelMode.transit);
    if (!options.loading &&
        (_transitLoading || !identical(options.plan, _transitPlan))) {
      final now = _transitAnswered = DirectionsScope.of(context).clock();
      _planArrived = now;
      _planByClock = !_transitLoading && _refreshByClock;
      _clockSpent = null;
    }
    _transitLoading = options.loading;
    _transitPlan = options.plan;
    _scheduleRefresh();
  }

  /// Sets transit to be planned again [transitRefresh] after it last answered, or at
  /// once if that's passed, while it's showing; and not to be while it isn't.
  void _scheduleRefresh() {
    final directions = _directions;
    if (directions == null) return;
    _scheduleClockRefresh();
    if (!_transitShowing || directions.options(TravelMode.transit).loading) {
      _refreshTimer?.cancel();
      _refreshTimer = null;
      return;
    }
    if (_refreshTimer != null || directions.refreshing) return;
    final since = switch (_transitAnswered) {
      final answered? => DirectionsScope.of(
        context,
      ).clock().difference(answered),
      null => transitRefresh,
    };
    final wait = transitRefresh - since;
    _refreshTimer = Timer(wait.isNegative ? Duration.zero : wait, _refresh);
  }

  /// Sets transit to be planned again when the clock runs out on the soonest of its
  /// journeys ([clockRefresh]), while it's showing, its plan isn't loading and no
  /// refresh is under way; and not to be otherwise.
  void _scheduleClockRefresh() {
    _clockRefreshTimer?.cancel();
    _clockRefreshTimer = null;
    final directions = _directions!;
    final options = directions.options(TravelMode.transit);
    final plan = options.plan;
    final arrived = _planArrived;
    if (!mounted ||
        !_transitShowing ||
        options.loading ||
        directions.refreshing ||
        plan == null ||
        arrived == null) {
      return;
    }
    final ask = clockRefresh(
      leave: [for (final journey in plan.journeys) journey.departure],
      arrived: arrived,
      byClock: _planByClock,
      spent: _clockSpent,
      last: _lastClockRefresh,
    );
    if (ask == null) return;
    final wait = ask.at.difference(DirectionsScope.of(context).clock());
    _clockRefreshTimer = Timer(wait.isNegative ? Duration.zero : wait, () {
      _clockRefreshTimer = null;
      if (!mounted || !_transitShowing || directions.refreshing) return;
      _clockSpent = ask.spends;
      _lastClockRefresh = DirectionsScope.of(context).clock();
      // Asked now, the half minute runs from this answer.
      _refreshTimer?.cancel();
      _refreshTimer = null;
      unawaited(_refresh(byClock: true));
    });
  }

  /// Plans transit again, for the clock if [byClock]. A slow answer isn't given up for
  /// the next; one that fails leaves what's showing, and the next is asked for in its
  /// turn.
  Future<void> _refresh({
    bool byClock = false,
    bool afterUnderWay = false,
  }) async {
    _refreshTimer = null;
    final directions = _directions!;
    if (!directions.refreshing) _refreshByClock = byClock;
    await directions.refreshTransit(afterUnderWay: afterUnderWay);
    if (!mounted) return;
    _transitAnswered = DirectionsScope.of(context).clock();
    _scheduleRefresh();
  }

  /// Whether a tap on transit's status is having the live data fetched again and
  /// transit planned with it.
  bool _refreshingLive = false;

  /// Fetches transit's live data again and plans with it, for a tap on the status
  /// that says some is missing or stale.
  Future<void> _refreshLive() async {
    if (_refreshingLive) return;
    setState(() => _refreshingLive = true);
    final transit = DirectionsScope.of(context).transit;
    try {
      await transit.refreshRealtime();
      // Left meanwhile: planned again when it's showing again.
      if (!mounted || !_transitShowing) return;
      _refreshTimer?.cancel();
      // A refresh already under way took the data from before the fetch.
      await _refresh(afterUnderWay: true);
    } finally {
      if (mounted) setState(() => _refreshingLive = false);
    }
  }

  /// The line above transit's rows. A tap on a device plan's missing or stale live
  /// data refreshes it, unless offline mode is on with live transit off, and nothing
  /// would be fetched.
  Widget _transitStrip({
    required TransitPlan? plan,
    required TimelineAxis? axis,
    required TransitAccess access,
  }) {
    final mode = OfflineModeScope.maybeOf(context);
    final offline = mode?.value ?? false;
    Widget strip({required bool fetches}) => TransitStrip(
      plan: plan,
      axis: axis,
      access: access,
      onAccess: _setTransitAccess,
      refreshing: _refreshingLive,
      onRefresh: fetches ? _refreshLive : null,
    );
    if (mode == null || !offline) return strip(fetches: true);
    // Live transit tells its own listeners, not offline mode's.
    return ValueListenableBuilder(
      valueListenable: mode.liveTransit,
      builder: (context, live, _) => strip(fetches: live ?? false),
    );
  }

  /// Whether a finger is down, or one lifted within [structureSettle].
  bool get _touched => _pointers.isNotEmpty || _settling != null;

  /// Whether showing [fresh] in place of transit's plan would add, drop or move
  /// anything that shows: its journeys aren't the same ones in the same order, or one
  /// is open in Trip details, where a ride's departures and rows may differ.
  bool _restructures(TransitPlan fresh) {
    final directions = _directions!;
    if (directions.mode != TravelMode.transit) return false;
    final plan = directions.plan;
    if (plan == null || _open != null) return true;
    return !listEquals(journeyKeys(plan.journeys), journeyKeys(fresh.journeys));
  }

  /// Shows the newer plan of transit that's waiting, if there is one and nothing
  /// would move under a finger; returns whether it did.
  bool _showRefreshed() {
    final directions = _directions!;
    final fresh = directions.refreshed;
    if (fresh == null || (_touched && _restructures(fresh))) return false;
    directions.showRefreshed();
    return true;
  }

  /// A finger went down or lifted, anywhere: a newer plan that would move rows waits
  /// until none is down, and a little longer.
  ///
  /// It notes too which fingers are on the map, for the scrub marker not to pan it
  /// while it's moved by hand.
  void _pointer(PointerEvent event) {
    if (event is PointerDownEvent) {
      _pointers.add(event.pointer);
      _settling?.cancel();
      _settling = null;
      if (mounted && _onMap(event.position)) {
        _mapPointers.add(event.pointer);
        _mapSettling?.cancel();
        _mapSettling = null;
      }
    } else if (event is PointerUpEvent || event is PointerCancelEvent) {
      _pointers.remove(event.pointer);
      if (_mapPointers.remove(event.pointer) && _mapPointers.isEmpty) {
        _settleMap();
      }
      if (_pointers.isNotEmpty) return;
      _settling?.cancel();
      _settling = Timer(structureSettle, () {
        _settling = null;
        if (!mounted) return;
        _showRefreshed();
        _relist();
        _retime();
      });
    }
  }

  /// Draws the routes, their start and the destination's pin, and the transit journey;
  /// while navigating, only the pin, the trip's own drawing taking the place of the
  /// rest.
  void _drawRoutes() {
    if (_covered) return;
    final directions = _directions!;
    final navigating = _navigating;
    drawLayer(
      _map,
      routeSource,
      routesGeoJson(
        navigating ? const [] : directions.routes,
        selected: directions.selected,
        destination: directions.to?.point,
        start: navigating || (directions.from?.isMyLocation ?? true)
            ? null
            : directions.from!.point,
        dark: _dark,
      ),
      owner: this,
    );
    drawLayer(
      _map,
      transitSource,
      journeyGeoJson(
        navigating ? null : _drawnJourney,
        rides: navigating ? const {} : _chosenRides(),
      ),
      owner: this,
    );
  }

  /// Has the legs fetched of the departures the open journey takes but the plan's own,
  /// and no others.
  void _followChain() {
    final directions = _directions!;
    final plan = directions.plan;
    if (plan == null) return;
    _legs.follow(plan, _open?.chain, directions.transitAccess);
  }

  /// How the map draws each ride of the open journey that takes another departure than
  /// the plan's, by its index in the journey's legs: along the departure's own line once
  /// it's fetched, and until then along the plan's, which is between the same two stops,
  /// in the departure's route's colors.
  Map<int, DrawnRide> _chosenRides() {
    final journey = _drawnJourney;
    final chain = _open?.chain;
    if (journey == null ||
        chain == null ||
        !identical(chain.journey, journey)) {
      return const {};
    }
    final access = _directions!.transitAccess;
    return {
      for (final (i, leg) in journey.legs.indexed)
        if (chain.forLeg(i) case final choice?
            when choice.made && !choice.suggested)
          i: switch (_legs.legOf(choice, access)) {
            final fetched? => (
              shape: fetched.shape,
              route: fetched.route,
              stops: fetched.stops,
            ),
            // Another departure's stops aren't known until it's fetched.
            null => (shape: leg.shape, route: choice.route, stops: null),
          },
    };
  }

  /// The transit journey the map draws: Trip details', while it's open, which may be
  /// one a newer plan hasn't; otherwise the one selected.
  Journey? get _drawnJourney => _open?.chain.journey ?? _shownJourney;

  /// Makes the transit journey the map's subject: see [_showAll] for [flat].
  void _showJourney({bool flat = false}) {
    final points = _drawnJourney?.legs.expand((leg) => leg.shape) ?? const [];
    _fit(points, flat: flat);
  }

  /// Makes all of the routes the map's subject, kept in view as the sheet moves. With
  /// [flat], the map also turns north up and untilts on the way; otherwise it keeps
  /// whatever tilt and turn the user gave it.
  void _showAll({bool flat = false}) =>
      _fit(_shownRoutes.expand((route) => route.geometry), flat: flat);

  /// Makes [points] the map's subject: see [_showAll] for [flat].
  void _fit(Iterable<DirectionsPoint> points, {bool flat = false}) {
    // The camera is the page on top's; this page's subject shows once it's back.
    if (_covered || points.isEmpty) return;
    var west = double.infinity, south = double.infinity;
    var east = -double.infinity, north = -double.infinity;
    for (final p in points) {
      west = math.min(west, p.lng);
      south = math.min(south, p.lat);
      east = math.max(east, p.lng);
      north = math.max(north, p.lat);
    }
    _map.setSubject(
      west: west,
      south: south,
      east: east,
      north: north,
      maxZoom: _maxZoom,
      margin: _margin,
      bearing: flat ? 0 : null,
      pitch: flat ? 0 : null,
    );
  }

  /// Whether [position], in the window, is on the map: not under the sheet or the
  /// status bar.
  bool _onMap(Offset position) {
    final view = SheetScaffold.viewOf(context);
    final clear =
        EdgeInsets.only(top: MediaQuery.paddingOf(context).top) + view.obscured;
    return clear
        .deflateRect(Offset.zero & MediaQuery.sizeOf(context))
        .contains(position);
  }

  /// The last finger lifted from the map, or the map moved since: it's done with the
  /// gesture once it's been still for [_mapSettle].
  void _settleMap() {
    _mapSettling?.cancel();
    _mapSettling = Timer(_mapSettle, () => _mapSettling = null);
  }

  /// The map or the sheet moved: once they're still, the callouts follow.
  void _viewChanged() {
    if (_mapSettling != null) _settleMap();
    _calloutTimer?.cancel();
    if (_navigating) return;
    _calloutTimer = Timer(_calloutDelay, _placeCallouts);
  }

  /// Places each route's callout somewhere in what the sheet leaves uncovered.
  void _placeCallouts() {
    if (!mounted || _covered) return;
    final placer = _placer;
    final List<Callout> callouts;
    if (placer == null) {
      callouts = const [];
    } else {
      final outline = _visibleOutline(_calloutMargin);
      if (outline == null) return;
      callouts = placer.place((lng, lat) => insideOutline(outline, lng, lat));
    }
    if (_sameCallouts(callouts)) return;
    _callouts = callouts;
    drawLayer(
      _map,
      routeCalloutSource,
      calloutsGeoJson(callouts, _shownRoutes),
      owner: this,
    );
  }

  bool _sameCallouts(List<Callout> callouts) {
    if (callouts.length != _callouts.length) return false;
    for (var i = 0; i < callouts.length; i++) {
      if (callouts[i] != _callouts[i]) return false;
    }
    return true;
  }

  /// The ground showing outside the sheet and the status bar, [margin] in from its
  /// edges, or null if it can't be told: the sheet covers the map, or the view reaches
  /// past the horizon.
  List<({double lng, double lat})>? _visibleOutline(EdgeInsets margin) {
    final view = SheetScaffold.viewOf(context);
    final clear =
        EdgeInsets.only(top: MediaQuery.paddingOf(context).top) + view.obscured;
    final area = margin.deflateRect(
      clear.deflateRect(Offset.zero & MediaQuery.sizeOf(context)),
    );
    if (area.isEmpty) return null;
    final corners = [
      area.topLeft,
      area.topRight,
      area.bottomRight,
      area.bottomLeft,
    ].map(_map.screenToLngLat).nonNulls.toList();
    return corners.length < 4 ? null : corners;
  }

  /// A row's graph is scrubbed: it's selected, but whatever was held stays held until
  /// the scrub ends, so a row cut off by the buttons stays where it is under the
  /// finger.
  void _scrubStarted(Object row, VoidCallback select) {
    if (_scrubbing == null) _scrubHeld = _held;
    _scrubbing = row;
    select();
  }

  void _scrubMoved(Object row, DirectionsPoint? point) {
    if (row != _scrubbing || _navigating) return;
    _marker.move(point);
  }

  /// The scrub ended: the row it selected is held, rising into the dock if it's cut
  /// off, and the marker fades a while after.
  void _scrubEnded(Object row) {
    if (row != _scrubbing) return;
    _scrubbing = null;
    _marker.release();
    // A row that goes takes its scrub with it, as the tree is being finalized.
    if (SchedulerBinding.instance.schedulerPhase ==
        SchedulerPhase.persistentCallbacks) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && _scrubbing == null) setState(() => _scrubHeld = null);
      });
    } else {
      setState(() => _scrubHeld = null);
    }
  }

  /// Pans the map, as little as it can, for [point], where the scrub marker is, to
  /// be [_scrubMargin] inside what shows of it, if it isn't; not while the map is
  /// moved by hand. The zoom stays as it is.
  void _keepInView(DirectionsPoint point) {
    if (!mounted || _covered || _navigating || _mapTouched) return;
    final outline = _visibleOutline(_scrubMargin);
    if (outline == null) return;
    final shift = panInto(outline, point.lng, point.lat);
    final camera = _map.camera;
    if (shift == null || camera == null) return;
    _map.easeTo(
      lng: camera.lng + shift.lng,
      lat: camera.lat + shift.lat,
      zoom: camera.zoom,
      duration: _scrubPan,
      curve: EaseCurve.easeOut,
    );
  }

  void _setMode(TravelMode mode) {
    final directions = _directions!;
    final was = directions.mode;
    directions.setMode(mode);
    if (directions.mode == was) return;
    unawaited(_settings!.set(lastTravelMode, mode));

    // At the header the held journey would cover the entire transit strip.
    // Lift just enough to expose it, leaving a higher sheet or a drag alone.
    if (mode != TravelMode.transit || !isCupertinoOf(context)) return;
    final sheet = _sheet!;
    final range = sheet.ranges.firstOrNull;
    if (!sheet.isResting || range == null) return;
    final geometry = SheetScaffold.viewOf(context).geometry;
    final target = geometry.extentShowing(
      geometry.contentShown(range.lower) + TransitStrip.heightOf(context),
    );
    if (target > sheet.extent) {
      sheet.animateWithin(_tripRange, range.fractionOf(target));
    }
  }

  void _setTransitAccess(TransitAccess access) {
    _rememberedAccess = access;
    _directions!.setTransitAccess(access);
    unawaited(_settings!.set(lastTransitAccess, access));
  }

  /// Whether this page is covered by one that isn't its own ([MapCover]); its own are
  /// Trip details, the steps and turn-by-turn, which it draws the map for. Null until
  /// its page is known.
  MapCover? _cover;

  /// Whether a page that isn't this one's own shows over it, or it has left the stack:
  /// go mode's screen, say, in its place or as the bubble opens it over it. While it
  /// is, the map is that page's: this page has cleared what it drew, and draws
  /// nothing, moves nothing and plans nothing; it catches up once it's back.
  bool get _covered => _cover?.covered ?? false;

  /// Whether turn-by-turn closed while [_covered], so the map comes back flat.
  bool _flattenUncovered = false;

  /// Covered: what this page drew is cleared, the map the page on top's. Uncovered:
  /// the map draws this page's trip again, with its subject, and transit is planned
  /// again if it's due.
  void _coverChanged() {
    if (!mounted) return;
    if (_covered) {
      _cancelChoice();
      _calloutTimer?.cancel();
      _callouts = const [];
      _marker.hide();
      clearOwnLayers(_map, const [
        routeSource,
        routeCalloutSource,
        transitSource,
      ], owner: this);
    } else {
      _drawRoutes();
      _placeCallouts();
      final flat = _flattenUncovered;
      _flattenUncovered = false;
      if (_navigating) {
        // Its own turn-by-turn has the camera.
      } else if (_directions!.mode == TravelMode.transit) {
        _showJourney(flat: flat);
      } else {
        _showAll(flat: flat);
      }
    }
    _scheduleRefresh();
  }

  /// Go on the selected journey: go mode follows it, its screen over this page
  /// ([startGo]).
  void _go() {
    final directions = _directions!;
    final journey = directions.journey;
    final from = directions.from;
    final to = directions.to;
    if (journey == null || from == null || to == null) return;
    unawaited(
      startGo(
        context,
        chain: ConnectionChain(journey),
        destination: to.point,
        access: directions.transitAccess,
        startName: from.label,
        destinationName: to.label,
      ),
    );
  }

  /// Opens the selected journey's Trip details over this page, which bring the sheet
  /// low enough for the map to show it.
  void _openDetails() {
    final directions = _directions!;
    final plan = directions.plan;
    final journey = directions.journey;
    if (plan == null || journey == null) return;
    _open?.close();
    _openQuestion = directions.transitQuestion;
    final scope = DirectionsScope.of(context);
    final open = _open = FollowedJourney(
      plan: plan,
      index: directions.selectedJourney,
      from: directions.from!,
      to: directions.to!,
      access: directions.transitAccess,
      legs: _legs,
      source: scope.transit,
      clock: scope.clock,
    );
    open
      ..addListener(_chainChanged)
      ..lookedUp.addListener(_relist);
    _chainChanged();
    unawaited(
      context.push(
        tripDetailsLocation(widget.to),
        extra: TripDetails(journey: open, units: _tripUnits),
      ),
    );
  }

  /// The journey open in Trip details, or the departures chosen of it, changed: fetch
  /// the legs they need, and draw them. Once it's closed, the journey selected under it
  /// is the map's subject again, if that's another.
  void _chainChanged() {
    if (_open case final open? when open.closed) {
      open
        ..removeListener(_chainChanged)
        ..lookedUp.removeListener(_relist);
      _open = null;
      if (_shownKey?.$2 != open.key) _showJourney();
    }
    _followChain();
    _drawRoutes();
    _scheduleMiss();
  }

  /// A field's tapped: edit it, full, with its text ready to be typed over.
  void _edit(RouteField field) {
    final directions = _directions!;
    final current = directions.endpoint(field);
    final text = current == null || current.isMyLocation ? '' : current.label;
    _text.value = TextEditingValue(
      text: text,
      selection: TextSelection(baseOffset: 0, extentOffset: text.length),
    );
    _forgetLeft();
    _updateSearch('');
    _search!.focus = (directions.from ?? directions.to)?.point;
    // The trip fades out where it is, however far it's scrolled.
    _tripScrolled = switch (_tripKey.currentContext) {
      final trip? => Scrollable.maybeOf(trip)?.position.pixels ?? 0,
      null => 0,
    };
    final sheet = _sheet!;
    _beforeEditing = sheet.ranges.firstOrNull?.fractionOf(sheet.extent) ?? 0;
    setState(() => _editing = field);
    _chrome.reverse();
    _focus.requestFocus();
    _sheet!.animateTo(const SheetAnchor.full());
    _scheduleRefresh();
  }

  /// Back to showing the trip, with the ends and tabs over the held row, as the search
  /// fades out where it is, however far it's scrolled.
  void _stopEditing({bool committed = false}) {
    final field = _editing;
    if (field == null) return;
    final search = _search!;
    final scrolled = switch (_inputKey.currentContext) {
      final input? => Scrollable.maybeOf(input)?.position.pixels ?? 0,
      null => 0.0,
    };
    _forgetLeft();
    _left = _LeftSearch(
      field: field,
      offset: ViewportOffset.fixed(scrolled),
      choices: _EndChoices(
        text: search.text,
        results: List.of(search.results),
        loading: search.loading,
        error: search.error,
        saved: _saved,
        locating: _directions!.locating,
        onMyLocation: () {},
        onPlace: (_) {},
      ),
    );
    // Only the fading copy needs the old query. A change of offline mode
    // mustn't send it to the other geocoder after editing ends.
    _updateSearch('');
    setState(() => _editing = null);
    _chrome.forward();
    _focus.unfocus();
    if (!committed && _beforeEditing > 0) {
      _sheet!.animateWithin(_tripRange, _beforeEditing);
    } else {
      _sheet!.animateTo(DirectionsPage.headerAnchor);
    }
    _scheduleRefresh();
  }

  void _cancelChoice() {
    _pendingSubmit?.cancel();
    _pendingSubmit = null;
    _choosing = null;
  }

  void _updateSearch(String text) {
    _cancelChoice();
    _search!.update(text);
  }

  void _searchChanged() {
    if (_pendingSubmit != null && !_search!.loading) _submit(_text.text);
  }

  /// Retained rows can still be tapped, but Search needs the latest answer.
  /// Loading includes the debounce and stays true through any older answers.
  void _submit(String text) {
    final search = _search!;
    if (_editing == null ||
        _covered ||
        _choosing != null ||
        text != search.text) {
      return;
    }
    if (search.loading) {
      _pendingSubmit ??= Timer(const Duration(seconds: 1), _cancelChoice);
    } else if (search.error == null && search.results.isNotEmpty) {
      unawaited(_choose(search.results.first));
    } else {
      _cancelChoice();
    }
  }

  Future<void> _choose(Place place) async {
    final field = _editing;
    if (field == null) return;
    _cancelChoice();
    final choice = _choosing = Object();
    try {
      await StoreScope.of(context).places.put(place);
    } on Object {
      if (!mounted || _choosing != choice) return;
      _choosing = null;
      showSheetMessage(context, "Couldn't save this place. Try again.");
      return;
    }
    if (!mounted || _choosing != choice) return;
    _directions!.setEndpoint(field, RouteEndpoint.place(place));
    _stopEditing(committed: true);
  }

  Future<void> _useMyLocation() async {
    final field = _editing;
    if (field == null) return;
    final location = DirectionsScope.of(context).location;
    _cancelChoice();
    final choice = _choosing = Object();
    bool current() => mounted && _choosing == choice;
    final result = await _directions!.useMyLocation(
      field,
      isCurrent: current,
      explain: Theme.of(context).platform == TargetPlatform.android
          ? () async =>
                current() && await showLocationDisclosure(context) == true
          : null,
    );
    if (!mounted || _choosing != choice) return;
    _choosing = null;
    switch (result) {
      case LocateResult.located:
        _stopEditing(committed: true);
      case LocateResult.serviceOff:
        showSheetMessage(
          context,
          'Location is off',
          action: 'Settings',
          onAction: location.openLocationSettings,
        );
      case LocateResult.denied:
        showSheetMessage(context, 'Cardinal needs your location for this');
      case LocateResult.deniedForever:
        showSheetMessage(
          context,
          'Location is turned off for Cardinal',
          action: 'Settings',
          onAction: location.openAppSettings,
        );
      case LocateResult.unavailable:
        showSheetMessage(context, "Your location isn't available right now");
    }
  }

  bool _confirming = false;

  void _close() => context.canPop() ? context.pop() : context.go('/');

  Future<void> _confirmLongTrip(Directions directions) async {
    if (!mounted ||
        _confirming ||
        !directions.needsConfirmation ||
        ModalRoute.isCurrentOf(context) != true) {
      return;
    }
    _confirming = true;
    final from = directions.from, to = directions.to;
    final words = AppLocalizations.of(context);
    final limit = formatDistance(longTripMeters, units: _units.onDevice);
    final proceed = await showAppDialog<bool>(
      context: context,
      title: words.longTripTitle,
      message: '${words.longTripMessage} ${words.longTripModes(limit)}',
      actions: [
        AppDialogAction(label: words.longTripCancel, value: false),
        AppDialogAction(label: words.longTripContinue, value: true),
      ],
    );
    if (!mounted) return;
    _confirming = false;
    // A request from another app may have replaced this trip under the dialog.
    if (directions.from != from || directions.to != to) {
      setState(() {});
      return;
    }
    if (ModalRoute.isCurrentOf(context) != true) return;
    if (proceed == true) {
      directions.confirmLongTrip();
    } else {
      _close();
    }
  }

  /// Fades the search for an end in as the trip fades out.
  late final Animation<double> _searching = ReverseAnimation(_chrome);

  @override
  Widget build(BuildContext context) {
    final directions = _directions!;
    final editing = _editing;
    if (_ready &&
        editing == null &&
        directions.needsConfirmation &&
        !_confirming &&
        ModalRoute.isCurrentOf(context) == true) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        unawaited(_confirmLongTrip(directions));
      });
    }
    // The trip outlasts itself by as long as it takes to fade when an end is edited.
    final trip = editing == null || !_chrome.isDismissed
        ? _trip(directions)
        : null;
    final transit = directions.mode == TravelMode.transit;
    _held = _rowFits(context) ? _scrubHeld ?? trip?.held : null;
    return PopScope(
      canPop: editing == null,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _stopEditing();
      },
      child: SheetContent(
        anchors: editing != null
            ? const [SheetAnchor.full()]
            : const [SheetAnchor.footer(), DirectionsPage.headerAnchor],
        freeRanges: editing != null ? const [] : const [_tripRange],
        initialAnchor: 1,
        initialSection: _opening,
        initialMaxFraction: 0.6,
        // The trip and editing each scroll on their own: the list is where it was
        // left on the way back from editing.
        scrollId: editing != null ? 'editing' : 'trip',
        held: _held,
        footer: trip == null
            ? null
            : FadeTransition(
                opacity: _chrome,
                child: IgnorePointer(
                  ignoring: editing != null,
                  // One way's buttons fade into another's, the same height.
                  child: AnimatedSwitcher(
                    key: ValueKey(_ready),
                    duration: const Duration(milliseconds: 200),
                    switchInCurve: Curves.easeOut,
                    switchOutCurve: Curves.easeOut,
                    layoutBuilder: (current, previous) => Stack(
                      fit: StackFit.passthrough,
                      children: [...previous, ?current],
                    ),
                    child: _needsOfflineArea(directions)
                        ? TripButtons.offline(
                            key: const ValueKey(#offline),
                            onOffline: () => context.go('/offline'),
                          )
                        : transit
                        ? TripButtons.transit(
                            key: const ValueKey(#details),
                            onDetails: _journeyReady(directions)
                                ? _openDetails
                                : null,
                            onGo: _journeyReady(directions) ? _go : null,
                          )
                        : TripButtons(
                            key: const ValueKey(#street),
                            onSteps: directions.selectedRoute == null
                                ? null
                                : _openSteps,
                            onStart: directions.selectedRoute == null
                                ? null
                                : () => startNavigation(
                                    context,
                                    directions,
                                    to: widget.to,
                                  ),
                          ),
                  ),
                ),
              ),
        slivers: editing != null
            ? _editingSlivers(editing, trip: trip?.content)
            : [
                if (_left case final left?) _leftSearch(left),
                if (trip != null) SliverToBoxAdapter(child: trip.content),
              ],
      ),
    );
  }

  /// Whether there's a journey selected for Trip details and Go to act on.
  bool _journeyReady(Directions directions) =>
      directions.journey != null &&
      !directions.loading &&
      !_waiting(directions);

  /// What shows of the trip, and the slot of it the sheet holds: the ends and tabs,
  /// and under them the rows of the way that's showing.
  ///
  /// One way's rows fade into another's where each is, as transit's start lower,
  /// under its line; and within transit, its placeholders or its message into its
  /// journeys. Each of those is a layer that fades itself, inside its slots, as the
  /// sheet paints a held row apart from the rest.
  ({Widget content, Object held}) _trip(Directions directions) {
    final now = DirectionsScope.of(context).clock();
    final units = _units.onDevice;
    final waiting = directions.loading || _waiting(directions);
    final Object held;
    final LayerBuilder rows;
    if (directions.mode != TravelMode.transit) {
      final routes = directions.routes;
      final selected = directions.selected;
      final message = _messageFor(directions);
      final driving = directions.mode == TravelMode.driving;
      held = OptionList.slotId(waiting || routes.isEmpty ? 0 : selected);
      rows = (shown, {required leaving}) => OptionList(
        routes: routes,
        selected: selected,
        loading: waiting,
        message: message,
        driving: driving,
        units: units,
        now: now,
        opening: leaving ? null : _opening,
        reveal: _Product(shown, _chrome),
        onSelect: directions.select,
        scrub: leaving ? null : _scrubSink,
      );
    } else {
      final plan = directions.plan;
      final journeys = waiting
          ? const <Journey>[]
          : plan?.journeys ?? const <Journey>[];
      final keys = journeyKeys(journeys);
      final selected = directions.selectedJourney;
      final axis = TimelineAxis.of(journeys);
      final access = directions.transitAccess;
      final message = plan != null && directions.problem == null
          ? noJourneysMessage(plan, access)
          : _messageFor(directions);
      final listed = journeys.isNotEmpty;
      held = listed
          ? JourneyRows.slotId(keys[selected])
          : OptionList.slotId(0, group: _transitGroup);
      rows = (shown, {required leaving}) {
        final transitLeaving = leaving;
        final reveal = _Product(shown, _chrome);
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            FadeTransition(
              opacity: reveal,
              child: _transitStrip(
                plan: listed ? plan : null,
                axis: listed ? axis : null,
                access: access,
              ),
            ),
            FadeLayers(
              layer: listed ? #journeys : #waiting,
              builder: (shown, {required leaving}) {
                final opening = leaving || transitLeaving ? null : _opening;
                final within = _Product(reveal, shown);
                return listed
                    ? JourneyRows(
                        journeys: journeys,
                        access: access,
                        keys: keys,
                        selected: selected,
                        axis: axis,
                        now: now,
                        opening: opening,
                        reveal: within,
                        onSelect: directions.selectJourney,
                        scrub: leaving || transitLeaving ? null : _scrubSink,
                      )
                    : OptionList(
                        group: _transitGroup,
                        routes: const [],
                        selected: 0,
                        loading: waiting,
                        message: message,
                        driving: false,
                        units: units,
                        now: now,
                        opening: opening,
                        reveal: within,
                        onSelect: (_) {},
                      );
              },
            ),
          ],
        );
      };
    }
    return (
      held: held,
      content: Column(
        key: _tripKey,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          FadeTransition(opacity: _chrome, child: _header(directions, now)),
          FadeLayers(
            // What was laid out before the way last chosen was read isn't one way
            // fading into another: it never showed.
            key: ValueKey(_ready),
            layer: directions.mode == TravelMode.transit ? #transit : #street,
            builder: rows,
          ),
        ],
      ),
    );
  }

  /// Whether a row can be held under the ends and tabs with all of them showing, the
  /// sheet as high as it goes: if not, none is, and the selected row is one of the
  /// list's like any other, as a held row would cover the tabs wherever the sheet is.
  ///
  /// It's worked out from the heights the ends, the tabs, a row and the buttons take at
  /// the text size, and from the window, never from what they say or which way shows,
  /// so it changes only as the window or the text size does. The keyboard doesn't
  /// count: it shows only while an end is edited, and the trip comes back without it.
  bool _rowFits(BuildContext context) {
    final geometry = SheetScaffold.viewOf(context).geometry;
    // What the navigation bar covers, which the buttons keep clear of.
    final navigation = geometry.padding.bottom;
    final metrics = OptionRowMetrics.of(context);
    final header =
        TripCard.heightOf(context) + ModeTabs.heightOf(context) + metrics.top;
    final buttons =
        TripButtons.heightOf(context, bottomPadding: navigation) - navigation;
    final room = geometry.fullContentHeight - navigation - buttons;
    return header + metrics.height <= room + _tolerance;
  }

  /// How far apart two heights added up in different orders may be and still be the
  /// same.
  static const _tolerance = 1e-6;

  /// Whether the trip's start is still being found, before there's a question to
  /// ask: rows wait as they do for an answer.
  bool _waiting(Directions directions) =>
      !_resumed || directions.locating || directions.needsConfirmation;

  /// The time a way's tab shows: how long its best option takes, a dash if it has
  /// none, and nothing while that's not known.
  String? _tabTime(Directions directions, TravelMode mode, DateTime now) {
    final options = directions.options(mode);
    if (options.best(now) case final best?) {
      return formatDuration(best.inMilliseconds / 1000);
    }
    final asked = directions.from != null && directions.to != null;
    return options.loading || _waiting(directions) || !asked
        ? null
        : noTimeDash;
  }

  /// The trip's ends and the tabs: what shows above the selected row at the header
  /// anchor. It's the same height whatever the tabs say and whichever is selected.
  Widget _header(Directions directions, DateTime now) => SheetSection(
    id: DirectionsPage._headerSection,
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        TripCard(
          from: directions.from,
          to: directions.to,
          onEdit: _edit,
          onClose: _close,
          onSwap: directions.from != null && directions.to != null
              ? directions.swap
              : null,
        ),
        ModeTabs(
          // The tab last chosen is selected from the first it shows, not moved to.
          key: ValueKey(_ready),
          selected: directions.mode,
          available: directions.available,
          wheelchair: directions.wheelchair,
          times: {
            for (final mode in TravelMode.values)
              mode: _tabTime(directions, mode, now),
          },
          onChanged: _setMode,
        ),
        SizedBox(height: OptionRowMetrics.of(context).top),
      ],
    ),
  );

  bool _needsOfflineArea(Directions directions) =>
      directions.problem == RouteProblem.noOfflineArea ||
      directions.problem == RouteProblem.outsideArea;

  String _messageFor(Directions directions) => switch (directions) {
    Directions(problem: RouteProblem.outsideArea) =>
      "This trip is outside the offline area. Download an offline area covering "
          "your trip, or turn off offline mode.",
    Directions(problem: RouteProblem.noOfflineArea) =>
      'Download an offline area to get directions offline, or turn off offline '
          'mode.',
    Directions(problem: RouteProblem.noRoute) => 'No route found',
    Directions(problem: RouteProblem.failed) =>
      "Couldn't get directions. Try again.",
    _ => 'Enter a start and a destination to get directions',
  };

  /// The search for the end [field], fading in; and over it [trip], what showed of the
  /// trip, fading out where it was, for as long as that takes.
  List<Widget> _editingSlivers(RouteField field, {required Widget? trip}) {
    final search = _search!;
    final input = KeyedSubtree(key: _inputKey, child: _endInput(field));
    return [
      SliverToBoxAdapter(
        child: Stack(
          clipBehavior: Clip.none,
          children: [
            FadeTransition(opacity: _searching, child: input),
            if (trip != null)
              Positioned(
                top: -_tripScrolled,
                left: 0,
                right: 0,
                child: IgnorePointer(child: ExcludeSemantics(child: trip)),
              ),
          ],
        ),
      ),
      SliverFadeTransition(
        opacity: _searching,
        sliver: ListenableBuilder(
          listenable: Listenable.merge([search, _directions!]),
          builder: (context, _) => _EndChoices(
            text: search.text,
            results: search.results,
            loading: search.loading,
            error: search.error,
            saved: _saved,
            locating: _directions!.locating,
            onMyLocation: _useMyLocation,
            onPlace: _choose,
          ),
        ),
      ),
    ];
  }

  /// The search [left] holds, as it was when editing ended, fading out over the top of
  /// what shows of the trip as it fades in: not to be tapped, or reached by moving
  /// focus, or read.
  Widget _leftSearch(_LeftSearch left) => _SliverOverTop(
    child: IgnorePointer(
      child: ExcludeSemantics(
        child: FocusTraversalGroup(
          descendantsAreTraversable: false,
          child: FadeTransition(
            opacity: _searching,
            child: Viewport(
              offset: left.offset,
              slivers: [
                SliverToBoxAdapter(
                  child: KeyedSubtree(
                    key: _inputKey,
                    child: _endInput(left.field),
                  ),
                ),
                left.choices,
              ],
            ),
          ),
        ),
      ),
    ),
  );

  /// The field the end [field] is typed in.
  Widget _endInput(RouteField field) {
    void clear() {
      // Clear just the query. Keep the trip until an endpoint is chosen,
      // so Cancel and Back can restore it without replanning.
      _text.clear();
      _updateSearch('');
      _focus.requestFocus();
    }

    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 4, 16, 8),
      child: isCupertinoOf(context)
          ? CupertinoSearchRow(
              onCancel: _stopEditing,
              field: CupertinoSearchTextField(
                controller: _text,
                focusNode: _focus,
                placeholder: field == RouteField.from
                    ? 'Search for a start'
                    : 'Search for a destination',
                onChanged: _updateSearch,
                onSubmitted: _submit,
                suffixIcon: const Icon(
                  CupertinoIcons.xmark_circle_fill,
                  semanticLabel: 'Clear',
                ),
                onSuffixTap: clear,
              ),
            )
          : TextField(
              controller: _text,
              focusNode: _focus,
              onChanged: _updateSearch,
              onSubmitted: _submit,
              decoration: InputDecoration(
                labelText: field == RouteField.from ? 'From' : 'To',
                hintText: 'Enter a place',
                border: const OutlineInputBorder(),
                isDense: true,
                prefixIcon: const Icon(Icons.location_on_outlined),
                suffixIcon: IconButton(
                  tooltip: 'Clear',
                  icon: const Icon(Icons.close),
                  onPressed: clear,
                ),
              ),
            ),
    );
  }
}

/// The search for an end as it was when editing ended, to fade out: which end, how
/// far it was scrolled, and what it offered.
class _LeftSearch {
  _LeftSearch({
    required this.field,
    required this.offset,
    required this.choices,
  });

  final RouteField field;
  final ViewportOffset offset;
  final _EndChoices choices;
}

/// Paints [child] as tall as the viewport, over the top of what it shows wherever
/// it's scrolled to, and over the slivers after it, taking no room in the scroll and
/// never hit: for what fades out over content as that fades in.
class _SliverOverTop extends SingleChildRenderObjectWidget {
  const _SliverOverTop({required Widget super.child});

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderSliverOverTop();
}

class _RenderSliverOverTop extends RenderSliverSingleBoxAdapter {
  @override
  void performLayout() {
    final child = this.child;
    if (child == null) {
      geometry = SliverGeometry.zero;
      return;
    }
    final height = constraints.viewportMainAxisExtent;
    child.layout(
      constraints.asBoxConstraints(minExtent: height, maxExtent: height),
    );
    final painted = math.min(height, constraints.remainingPaintExtent);
    geometry = SliverGeometry(
      paintExtent: painted,
      layoutExtent: 0,
      maxPaintExtent: height,
      hasVisualOverflow: painted < height,
    );
    (child.parentData! as SliverPhysicalParentData).paintOffset = Offset.zero;
  }

  @override
  bool hitTestChildren(
    SliverHitTestResult result, {
    required double mainAxisPosition,
    required double crossAxisPosition,
  }) => false;
}

/// Two animations' values multiplied: how much shows of what fades for two reasons.
class _Product extends CompoundAnimation<double> {
  _Product(Animation<double> first, Animation<double> next)
    : super(first: first, next: next);

  @override
  double get value => first.value * next.value;
}

class _Message extends StatelessWidget {
  const _Message(this.message);

  final String message;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.all(12),
      child: Text(
        message,
        textAlign: TextAlign.center,
        style: theme.textTheme.bodyMedium?.copyWith(
          color: theme.colorScheme.onSurfaceVariant,
        ),
      ),
    );
  }
}

/// What can fill the end being edited: My Location and saved places until there's text,
/// and then what the text finds.
class _EndChoices extends StatelessWidget {
  const _EndChoices({
    required this.text,
    required this.results,
    required this.loading,
    required this.error,
    required this.saved,
    required this.locating,
    required this.onMyLocation,
    required this.onPlace,
  });

  /// What's typed, what it finds, whether it's still looking, and why it couldn't.
  final String text;
  final List<Place> results;
  final bool loading;
  final Object? error;
  final List<SavedPlace> saved;
  final bool locating;
  final VoidCallback onMyLocation;
  final void Function(Place place) onPlace;

  @override
  Widget build(BuildContext context) {
    final searching = text.trim().isNotEmpty;
    final labels = results.map(searchResultText).toList();
    final message = switch (error) {
      final error? => 'Search failed: $error',
      null when searching && !loading && results.isEmpty => 'No results',
      _ => null,
    };
    if (isCupertinoOf(context)) {
      final accent = Theme.of(context).colorScheme.primary;
      Widget row(String title, String? subtitle, VoidCallback onTap) =>
          AppListTile(
            title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
            subtitle: subtitle == null
                ? null
                : Text(subtitle, maxLines: 1, overflow: TextOverflow.ellipsis),
            onTap: onTap,
          );
      return SliverMainAxisGroup(
        slivers: [
          if (loading)
            const SliverToBoxAdapter(
              child: SizedBox(height: 28, child: CupertinoActivityIndicator()),
            ),
          if (message != null) SliverToBoxAdapter(child: _Message(message)),
          if (!searching || results.isNotEmpty)
            SliverToBoxAdapter(
              child: AppListSection(
                children: searching
                    ? [
                        for (final (i, place) in results.indexed)
                          row(
                            labels[i].title,
                            labels[i].subtitle,
                            () => onPlace(place),
                          ),
                      ]
                    : [
                        AppListTile(
                          leading: locating
                              ? const CupertinoActivityIndicator()
                              : Icon(
                                  CupertinoIcons.location_fill,
                                  color: accent,
                                ),
                          title: Text(
                            'My Location',
                            style: TextStyle(color: accent),
                          ),
                          onTap: onMyLocation,
                        ),
                        for (final place in saved)
                          row(
                            savedName(place),
                            placeSubtitle(place.place),
                            () => onPlace(place.place),
                          ),
                      ],
              ),
            ),
        ],
      );
    }
    return SliverMainAxisGroup(
      slivers: [
        SliverToBoxAdapter(
          child: SizedBox(
            height: 2,
            child: loading ? const LinearProgressIndicator() : null,
          ),
        ),
        if (message != null) SliverToBoxAdapter(child: _Message(message)),
        SliverPadding(
          padding: const EdgeInsets.fromLTRB(12, 4, 12, 12),
          sliver: searching
              ? SliverList.builder(
                  itemCount: results.length,
                  itemBuilder: (context, i) => _ChoiceCard(
                    title: labels[i].title,
                    subtitle: labels[i].subtitle,
                    onTap: () => onPlace(results[i]),
                  ),
                )
              : SliverList.builder(
                  itemCount: saved.length + 1,
                  itemBuilder: (context, i) => i == 0
                      ? _MyLocationCard(locating: locating, onTap: onMyLocation)
                      : _ChoiceCard(
                          title: savedName(saved[i - 1]),
                          subtitle: placeSubtitle(saved[i - 1].place),
                          onTap: () => onPlace(saved[i - 1].place),
                        ),
                ),
        ),
      ],
    );
  }
}

/// My Location, which asks for permission when it's tapped if that's needed.
class _MyLocationCard extends StatelessWidget {
  const _MyLocationCard({required this.locating, required this.onTap});

  final bool locating;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final primary = Theme.of(context).colorScheme.primary;
    return Card.filled(
      margin: const EdgeInsets.symmetric(vertical: 4),
      clipBehavior: Clip.antiAlias,
      child: ListTile(
        leading: locating
            ? const SizedBox.square(
                dimension: 24,
                child: CircularProgressIndicator(strokeWidth: 2),
              )
            : Icon(Icons.my_location, color: primary),
        title: Text('My Location', style: TextStyle(color: primary)),
        subtitle: const Text('Use current location'),
        onTap: onTap,
      ),
    );
  }
}

class _ChoiceCard extends StatelessWidget {
  const _ChoiceCard({
    required this.title,
    required this.subtitle,
    required this.onTap,
  });

  final String title;
  final String? subtitle;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) => Card.filled(
    margin: const EdgeInsets.symmetric(vertical: 4),
    clipBehavior: Clip.antiAlias,
    child: ListTile(
      title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
      subtitle: subtitle == null
          ? null
          : Text(subtitle!, maxLines: 1, overflow: TextOverflow.ellipsis),
      onTap: onTap,
    ),
  );
}
