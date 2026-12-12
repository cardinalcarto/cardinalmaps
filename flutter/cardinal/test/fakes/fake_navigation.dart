import 'dart:async';
import 'dart:typed_data';

import 'package:cardinal/navigation/location_activity.dart';
import 'package:cardinal/navigation/road_matcher.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_location.dart';
import 'package:cardinal/navigation/shared_fixes.dart';
import 'package:cardinal/navigation/speech.dart';
import 'package:cardinal/navigation/trace_report.dart';
import 'package:cardinal/navigation/trip_session.dart';
import 'package:cardinal/store/store.dart';
import 'package:routing/routing.dart';

import 'fake_routes.dart';

/// A fix at [lat], [lng], as accurate as [accuracy] says.
NavLocation fakeFix(
  double lat,
  double lng, {
  double accuracy = 5,
  double? course,
  double? speed,
  int timestampMs = 1763000000000,
}) => NavLocation(
  lat: lat,
  lng: lng,
  horizontalAccuracy: accuracy,
  course: course,
  speed: speed,
  timestampMs: timestampMs,
);

/// An update while navigating, off the route or not, with [spoken] due, showing
/// [visual] with the maneuver [toManeuver] meters off; [decidedByEstimate] if
/// experimental off-route detection judged it.
NavUpdate fakeUpdate({
  TripStatus status = TripStatus.navigating,
  NavDeviation deviation = NavDeviation.onRoute,
  bool decidedByEstimate = false,
  NavSpokenInstruction? spoken,
  NavLocation? location,
  NavLocation? snapped,
  NavLocation? effective,
  bool matched = false,
  int stepIndex = 0,
  int geometryIndex = 0,
  NavVisualInstruction? visual,
  double? toManeuver,
  NavSpeedLimit speedLimit = const NavSpeedLimit(kind: SpeedLimitKind.unknown),
}) => NavUpdate(
  status: status,
  location: location,
  effectiveLocation: effective ?? location,
  matched: matched,
  snappedLocation: snapped,
  stepIndex: stepIndex,
  geometryIndex: geometryIndex,
  deviation: deviation,
  deviationMeters: deviation == NavDeviation.offRoute ? 100 : 0,
  decidedByEstimate: decidedByEstimate,
  spokenInstruction: spoken,
  visualInstruction: visual,
  progress: toManeuver == null
      ? null
      : NavProgress(
          distanceToNextManeuver: toManeuver,
          durationToNextManeuver: toManeuver / 10,
          distanceRemaining: toManeuver + 1000,
          durationRemaining: toManeuver / 10 + 100,
        ),
  speedLimit: speedLimit,
);

/// A step of a navigated route along [roadName], with nothing else to it but how its
/// speed limits are signed, and where traffic keeps.
NavStep fakeNavStep(
  String? roadName, {
  SpeedLimitSign? sign,
  SpeedLimitUnit? unit,
  NavDrivingSide? drivingSide,
}) => NavStep(
  roadName: roadName,
  instruction: 'Drive along ${roadName ?? 'the road'}.',
  distance: 100,
  duration: 10,
  exits: const [],
  visualInstructions: const [],
  spokenInstructions: const [],
  geometry: const [],
  geometryStart: 0,
  speedLimitSign: sign,
  speedLimitUnit: unit,
  drivingSide: drivingSide,
);

/// A step [distance] long whose banner, for the maneuver at its end, says [text], for
/// a maneuver of [type] and [modifier].
NavStep fakeManeuverStep(
  String text, {
  double distance = 100,
  ManeuverType? type,
  ManeuverModifier? modifier,
  String? roadName,
  List<String> exitNumbers = const [],
  List<NavLane> lanes = const [],
}) => NavStep(
  roadName: roadName,
  instruction: text,
  distance: distance,
  duration: distance / 10,
  exits: const [],
  visualInstructions: [
    fakeVisual(
      fakeContent(
        text,
        type: type,
        modifier: modifier,
        exitNumbers: exitNumbers,
      ),
      sub: lanes.isEmpty ? null : fakeLanes(lanes),
    ),
  ],
  spokenInstructions: const [],
  geometry: const [],
  geometryStart: 0,
);

/// A banner line saying [text], for a maneuver of [type] and [modifier], with [lanes]
/// and [exitNumbers].
NavInstructionContent fakeContent(
  String text, {
  ManeuverType? type,
  ManeuverModifier? modifier,
  List<NavLane> lanes = const [],
  List<String> exitNumbers = const [],
}) => NavInstructionContent(
  text: text,
  maneuverType: type,
  maneuverModifier: modifier,
  lanes: lanes,
  exitNumbers: exitNumbers,
);

/// A banner with [primary], and [secondary] under it if given, and [sub], such as lane
/// guidance.
NavVisualInstruction fakeVisual(
  NavInstructionContent primary, {
  NavInstructionContent? secondary,
  NavInstructionContent? sub,
}) => NavVisualInstruction(
  primary: primary,
  secondary: secondary,
  sub: sub,
  triggerDistanceBeforeManeuver: 400,
);

/// A lane with arrows pointing [directions], [active] for the maneuver toward
/// [activeDirection].
NavLane fakeLane(
  List<String> directions, {
  bool active = false,
  String? activeDirection,
}) => NavLane(
  active: active,
  directions: directions,
  activeDirection: activeDirection,
);

/// Lane guidance for a banner: a sub line of no text with [lanes].
NavInstructionContent fakeLanes(List<NavLane> lanes) =>
    fakeContent('', lanes: lanes);

/// An announcement with [id], saying [text].
NavSpokenInstruction fakeSpoken(String id, [String? text]) =>
    NavSpokenInstruction(
      text: text ?? 'say $id',
      utteranceId: id,
      triggerDistanceBeforeManeuver: 100,
    );

/// A session that answers each fix as told, and records what it's asked.
///
/// [next] is what the next fix (or a new route) gets; it stays until changed. A call is
/// held while [hold] is set, until the test completes it, so tests can see fixes queue.
class FakeTripSession implements TripSession {
  FakeTripSession({NavUpdate? start}) : _current = start ?? fakeUpdate();

  NavUpdate _current;
  NavUpdate? next;
  Completer<void>? hold;
  final fixes = <NavLocation>[];

  /// The match given with each of [fixes].
  final matches = <MatchedPosition?>[];
  final replaced = <(NavigableRoute, NavLocation)>[];

  /// The context given with each of [replaced].
  final replacedContexts = <RouteContext?>[];

  /// The origin of each new route asked for.
  final rerouteFrom = <NavLocation>[];

  /// Each time experimental off-route detection was turned on or off, in order.
  final experimentalOffRouteDetection = <bool>[];
  bool disposed = false;

  /// How many calls are running now, which must never be more than one.
  int inFlight = 0;
  int mostInFlight = 0;

  Future<NavUpdate> _answer() async {
    inFlight++;
    if (inFlight > mostInFlight) mostInFlight = inFlight;
    try {
      await hold?.future;
      return _current = next ?? _current;
    } finally {
      inFlight--;
    }
  }

  @override
  NavUpdate current() => _current;

  @override
  Future<NavUpdate> updateLocation(
    NavLocation location,
    MatchedPosition? matched,
  ) {
    fixes.add(location);
    matches.add(matched);
    return _answer();
  }

  /// Where navigation last put you, as the real session's origin is.
  @override
  NavLocation rerouteOrigin() =>
      _current.effectiveLocation ?? fixes.lastOrNull ?? fakeFix(0, 0);

  @override
  DirectionsRequest rerouteRequest(DirectionsAdapter adapter) {
    rerouteFrom.add(rerouteOrigin());
    return DirectionsRequest(
      url: 'offline:route',
      headers: const {},
      body: Uint8List(0),
    );
  }

  @override
  Future<NavUpdate> replaceRoute(
    NavigableRoute route,
    NavLocation location,
    RouteContext? context,
  ) {
    replaced.add((route, location));
    replacedContexts.add(context);
    return _answer();
  }

  @override
  Future<void> setExperimentalOffRouteDetection(bool on) async {
    inFlight++;
    if (inFlight > mostInFlight) mostInFlight = inFlight;
    try {
      experimentalOffRouteDetection.add(on);
    } finally {
      inFlight--;
    }
  }

  @override
  void dispose() => disposed = true;
}

/// Starts [FakeTripSession]s, keeping each for the test.
class FakeSessions {
  final started = <(NavigableRoute, NavigationMode, NavLocation)>[];

  /// The context each of [started] was given.
  final contexts = <RouteContext?>[];

  /// Whether each of [started] started with experimental off-route detection on.
  final experimentalOffRouteDetection = <bool>[];
  final sessions = <FakeTripSession>[];

  /// What the next session starts at.
  NavUpdate? start;

  Future<TripSession> call(
    NavigableRoute route,
    NavigationMode mode,
    NavLocation location,
    RouteContext? context, {
    required bool experimentalOffRouteDetection,
  }) async {
    started.add((route, mode, location));
    contexts.add(context);
    this.experimentalOffRouteDetection.add(experimentalOffRouteDetection);
    final session = FakeTripSession(start: start);
    sessions.add(session);
    return session;
  }

  FakeTripSession get last => sessions.last;
}

/// A matcher that answers [answer] (no match, by default), and records what it's asked.
///
/// A route's context is [context] (none, by default), or [contextError] thrown; held
/// while [contextHold] is set, until the test completes it.
class FakeRoadMatcher implements RoadMatcher {
  MatchedPosition? answer;
  final asked = <(NavigationMode, List<NavLocation>, {bool wheelchair})>[];

  RouteContext? context;
  Object? contextError;
  Completer<void>? contextHold;
  Completer<void>? matchHold;

  /// The routes contexts were asked for, as asked.
  final contextsAsked = <(NavigableRoute, NavigationMode, {bool wheelchair})>[];

  @override
  Future<MatchedPosition?> match(
    NavigationMode mode,
    List<NavLocation> fixes, {
    required bool wheelchair,
  }) async {
    asked.add((mode, fixes, wheelchair: wheelchair));
    await matchHold?.future;
    return answer;
  }

  @override
  Future<RouteContext?> routeContext(
    NavigableRoute route,
    NavigationMode mode, {
    required bool wheelchair,
  }) async {
    contextsAsked.add((route, mode, wheelchair: wheelchair));
    await contextHold?.future;
    if (contextError case final error?) throw error;
    return context;
  }
}

/// A route's context with [edges] edges, which says whether it was disposed.
class FakeRouteContext implements RouteContext {
  FakeRouteContext([this.edges = 3]);

  final int edges;

  @override
  int edgeCount() => edges;

  @override
  bool isDisposed = false;

  @override
  void dispose() => isDisposed = true;
}

/// Fixes sent by the test.
class FakeNavigationLocation extends NavigationLocationSource {
  StreamController<NavLocation>? _controller;
  final activities = <LocationActivity>[];
  int cancelled = 0;

  /// Whether fixes are needed with the screen off, as last told.
  bool background = false;

  bool get listening => _controller != null;

  @override
  void keepInBackground(bool needed) => background = needed;

  @override
  Stream<NavLocation> fixes(LocationActivity activity) {
    activities.add(activity);
    final controller = StreamController<NavLocation>(sync: true);
    controller.onCancel = () {
      cancelled++;
      if (_controller == controller) _controller = null;
    };
    _controller = controller;
    return controller.stream;
  }

  void send(NavLocation fix) => _controller!.add(fix);
  void fail(Object error) => _controller!.addError(error);

  /// Ends the stream, as a platform's may after an error.
  Future<void> close() async {
    final controller = _controller!;
    _controller = null;
    await controller.close();
  }
}

/// A speaker that writes down what it's told.
class FakeSpeaker implements Speaker {
  final languages = <String>[];
  final said = <String>[];
  int stopped = 0;

  /// What's said and each stop, in order, so tests can tell what a stop cut off.
  final log = <String>[];

  @override
  Future<void> prepare(String language) async => languages.add(language);

  @override
  Future<void> speak(String text) async {
    said.add(text);
    log.add(text);
  }

  @override
  Future<void> stop() async {
    stopped++;
    log.add('(stop)');
  }
}

/// Whether the screen would be kept on.
class FakeScreenWake implements ScreenWake {
  bool on = false;

  @override
  Future<void> keepOn() async => on = true;

  @override
  Future<void> release() async => on = false;
}

/// A controller over fakes: its own, or those given.
NavigationController fakeNavigationController({
  FakeRoutes? routes,
  FakeNavigationLocation? location,
  FakeSessions? sessions,
  FakeRoadMatcher? matcher,
  FakeSpeaker? speaker,
  SettingsStore? settings,
  SharedFixes? fixes,
}) => NavigationController(
  routes: routes ?? FakeRoutes(),
  location: fixes ?? SharedFixes(location ?? FakeNavigationLocation()),
  speaker: speaker ?? FakeSpeaker(),
  screen: FakeScreenWake(),
  matcher: matcher ?? FakeRoadMatcher(),
  settings: settings ?? SettingsStore.inMemory(),
  startSession: (sessions ?? FakeSessions()).call,
);

/// A drive's measurement that answers [answer] and records what it's told.
class FakeDriveMeasurement implements DriveMeasurement {
  MatchedPosition? answer;
  final matched = <List<NavLocation>>[];
  int finished = 0;

  @override
  Future<MatchedPosition?> match(List<NavLocation> fixes) async {
    matched.add(fixes);
    return answer;
  }

  @override
  Future<void> finish() async => finished++;
}

/// Starts [FakeDriveMeasurement]s, or none while [measuring] is off; held while [hold]
/// is set, until the test completes it.
class FakeDriveMeasurements {
  bool measuring = true;
  Completer<void>? hold;
  final started = <FakeDriveMeasurement>[];
  int asked = 0;

  FakeDriveMeasurement get last => started.last;

  /// When each measurement asked for started.
  final startedAt = <DateTime>[];

  /// The route each measurement asked for was of.
  final routes = <NavigableRoute>[];

  Future<DriveMeasurement?> call(DateTime at, NavigableRoute route) async {
    routes.add(route);
    asked++;
    startedAt.add(at);
    await hold?.future;
    if (!measuring) return null;
    final measurement = FakeDriveMeasurement();
    started.add(measurement);
    return measurement;
  }
}
