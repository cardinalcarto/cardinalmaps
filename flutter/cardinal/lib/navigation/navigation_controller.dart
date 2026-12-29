import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:routing/routing.dart';

import '../developer/developer_mode.dart';
import '../directions/route_source.dart';
import '../store/store.dart';
import 'location_activity.dart';
import 'road_matcher.dart';
import 'navigation_location.dart';
import 'session_recorder.dart';
import 'shared_fixes.dart';
import 'speech.dart';
import 'trip_session.dart';

/// Where a trip stands, as [NavigationController] tracks it.
enum NavigationState {
  /// No trip.
  idle,

  /// Started, with no fix yet good enough to start from.
  acquiring,

  /// Following the route.
  onRoute,

  /// Away from the route, waiting to see if you come back before asking for a new one.
  offRoute,

  /// Asking for a new route, while the old one keeps following you.
  rerouting,

  /// At the destination, until you say you're done.
  arrived,
}

/// Why the last try at a new route failed.
enum RerouteFailure {
  /// The router found no way from where you are: off any road it knows, say.
  noRoute,

  /// Where you are is outside the offline area's streets.
  outsideOfflineArea,

  /// There's no offline area to route in.
  noOfflineArea,

  /// Anything else.
  failed;

  static RerouteFailure of(Object error) => switch (error) {
    DirectionsError(kind: DirectionsErrorKind.noRoute) => noRoute,
    OutsideOfflineArea() => outsideOfflineArea,
    NoOfflineArea() => noOfflineArea,
    _ => failed,
  };
}

/// How navigation travels for [TravelMode]: transit isn't navigated.
NavigationMode? navigationMode(TravelMode mode) => switch (mode) {
  TravelMode.driving => NavigationMode.driving,
  TravelMode.cycling => NavigationMode.cycling,
  TravelMode.walking => NavigationMode.walking,
  TravelMode.transit => null,
};

/// The worst accuracy a fix may have to start a trip from, in meters.
///
/// The session starts on the step nearest the first fix, so it must be good enough to
/// tell which road you're on; the first fixes after the location service starts are often
/// from cell towers and Wi-Fi, hundreds of meters off, and GPS replaces them within
/// seconds. 50 m tells a block's streets apart, and is what a phone with a view of the sky
/// gives in its first few seconds of GPS.
const acquiringAccuracy = 50.0;

/// Keep optional detector setup below a typical one-second GPS interval.
const routeContextTimeout = Duration(milliseconds: 500);

/// How long you must stay off the route before a new one is asked for.
///
/// Ferrostar already says you're off only a fix after you are, and only for a fix within
/// its accuracy limit, so this only has to ride out a few seconds of fixes thrown off by
/// buildings, or a car pulled briefly into a lot beside the road: at 50 km/h, 3 s is 40 m,
/// short enough that the new route still starts near where you turned off.
const offRouteHold = Duration(seconds: 3);

/// The least time between asking for one new route and the next.
///
/// Each new route starts its announcements over, so routes asked for back to back, as
/// when weaving through a parking lot, would talk over each other; a new route also starts
/// from your heading, so one that's right rarely needs replacing within 10 s.
const minRerouteInterval = Duration(seconds: 10);

/// How long to wait before trying again after a new route couldn't be found, at first.
///
/// The offline router answers in well under a second, so a failure isn't a slow answer
/// but no answer from here: off any road, or outside the area. Waiting as long as between
/// reroutes lets you move somewhere it may find one.
const rerouteBackoff = Duration(seconds: 10);

/// The longest wait before trying again: each failure doubles the wait up to this, so a
/// trip that's stuck off the road tries once a minute rather than draining the battery.
const maxRerouteBackoff = Duration(seconds: 60);

/// Whether navigation's announcements are silenced (see [NavigationController.muted]).
final navigationMuted = Setting.flag('navigation.muted', false);

/// Navigation along a route: takes fixes, follows the route with Ferrostar's session,
/// asks for a new route when you leave it, and speaks each announcement once.
///
/// It depends on no widgets, so the phone's screen, Android Auto and CarPlay can all show
/// the same trip; they listen to it, as a [ChangeNotifier].
///
/// ## States
///
/// | State | Leaves to | When |
/// |---|---|---|
/// | [NavigationState.idle] | acquiring | [start] |
/// | [NavigationState.acquiring] | on route | a fix within [acquiringAccuracy] starts the session |
/// | | idle | [end] |
/// | [NavigationState.onRoute] | off route | the session says you're off the route |
/// | | arrived | the session says the trip is complete |
/// | | idle | [end] |
/// | [NavigationState.offRoute] | on route | the session says you're back on the line (and, if that update also completes the trip, on to arrived) |
/// | | rerouting | still off after [offRouteHold], or at once if the estimate confirmed a departure ([NavUpdate.decidedByEstimate]); either way, only once [minRerouteInterval] has passed since the last new route was asked for |
/// | | idle | [end] |
/// | [NavigationState.rerouting] | on route | a new route came, or two consecutive updates put you back on the original route |
/// | | arrived | the original route completed while waiting |
/// | | off route | no new route came: tried again after a backoff, from [rerouteBackoff] doubling to [maxRerouteBackoff], with [rerouteFailure] saying why |
/// | | idle | [end] |
/// | [NavigationState.arrived] | idle | [end], when you say you're done or Android's unattended arrival timer expires |
///
/// While rerouting, fixes still go to the old route, so the banner and progress keep
/// up. Rejoining it or arriving supersedes the answer, even if the router
/// or a context lookup is still working.
///
/// Leaving the route cuts off whatever is being said. Off the route and while rerouting,
/// the old route's announcements aren't spoken, and aren't spoken late either; speaking
/// picks up with the new route, or with the old one's next announcement once you're back
/// on it. The rerouting earcon plays when the first request goes out, after any
/// hold and minimum interval. A failed request retries silently.
///
/// There's no state for having lost your location: [lastFixAt] says how stale it is,
/// and when fixes stop because location was turned off, permission was taken away or the
/// service failed, [locationProblem] says why, until a fix comes again ([resumeLocation]
/// starts them again once it's fixed, for everyone taking them).
///
/// Arrival releases the trip's fixes and screen lock while the final instruction
/// plays. [end], from any state, goes to idle and stops speech too.
/// Fixes are [SharedFixes], taken with the screen off too
/// ([SharedFixes.background]), so others taking them, such as go mode, keep getting
/// them, and the service that keeps them coming with the screen off runs on while go
/// mode holds it.
///
/// [muted] stops both speech and the rerouting earcon until navigation is unmuted.
/// Every screen showing the trip, a car's included, shares it. It's the
/// app's [navigationMuted] setting, so it lasts across trips and restarts: someone who
/// muted wants quiet until they say otherwise, not a voice at the next trip's start.
///
/// Fixes are handled one at a time, in order, since each session call must finish before
/// the next is made. A fix that comes while one is being handled waits; a newer one
/// replaces it, so a slow call never builds up a backlog of stale fixes.
///
/// Once the session has started, each fix is matched to the roads with the fixes of the
/// [MatchWindow] before it, and the session is given both: it follows the match where
/// the match is plausible, which lets it tell a parallel road from the route, and the fix
/// where it isn't (see `NavigationSession.updateLocation` in the routing library). A new
/// route starts from the session's [TripSession.rerouteOrigin].
///
/// ## Free drive
///
/// With no trip, [setFreeDrive] can have it take fixes anyway, to show where you are on
/// a car's screen: each is matched to the roads as a trip's are, driving, and
/// [freeDrive] says where that puts you. It's here rather than beside the controller
/// because while a trip is under way the trip's position replaces it: free drive keeps
/// taking fixes, but passes them over and says nothing, and picks up again once the
/// trip ends. The trip's matches start from free drive's recent fixes. Free drive
/// changes nothing else: it isn't a state, and it tells [freeDrive]'s listeners, not
/// this one's.
///
/// ## Recording
///
/// A [SessionRecorder] records fixes, state changes, announcements, new routes
/// requested and commands from [start] through arrival or [end], whichever comes
/// first. Free drive isn't recorded.
///
/// Each route goes to the session with its context from the offline tiles, asked of the
/// [RoadMatcher] just before the session starts or replaces its route, so the session's
/// off-route estimate is always of the route it follows.
///
/// ## Off-route detection
///
/// By default the session uses the estimated probability of having left the route.
/// Without route context, or when [useOffRouteEstimate] is off in developer mode,
/// it uses distance from the route. Only distance-based departures wait for
/// [offRouteHold] because the estimate already accounts for uncertainty across fixes.
/// The session and the recording get the choice at trip start and on each change.
class NavigationController extends ChangeNotifier {
  NavigationController({
    required this._routes,
    required this._location,
    required this._speaker,
    required this._screen,
    required this._matcher,
    required this._settings,
    this._startSession = RustTripSession.start,
    this._simulate = SimulatedLocationSource.new,
    this._recorder,
  }) {
    unawaited(_readMuted());
    _watchSettings = [
      _settings.watch(developerMode).listen((on) {
        _developerModeOn = on;
        _offRouteDetectionChanged();
      }, onError: _ignore),
      _settings.watch(useOffRouteEstimate).listen((on) {
        _storedUseOffRouteEstimate = on;
        _offRouteDetectionChanged();
      }, onError: _ignore),
    ];
  }

  static void _ignore(Object _) {}

  final RouteSource _routes;
  final SharedFixes _location;
  final NavigationLocationSource Function(NavigableRoute) _simulate;

  /// Android Auto can request a test drive for the rest of its session.
  /// Latch it at Start so a real trip never switches to simulated fixes.
  bool autoDriveEnabled = false;
  bool get testDrive => _testDrive;
  bool _testDrive = false;
  final Speaker _speaker;
  final ScreenWake _screen;
  final RoadMatcher _matcher;
  final TripSessionStarter _startSession;
  final SettingsStore _settings;

  /// What records each trip; null records nothing.
  final SessionRecorder? _recorder;

  /// The trip can stay on screen after the recording has ended at arrival.
  SessionRecorder? get _recording =>
      _recorder?.recording == true ? _recorder : null;

  NavigationState get state => _state;
  NavigationState _state = NavigationState.idle;

  /// Moves to [next], recording the change.
  void _setState(NavigationState next) {
    if (next == _state) return;
    final previous = _state;
    _state = next;
    _recording?.state(previous.name, next.name);
  }

  /// How the trip travels; null when idle.
  TravelMode? get mode => _mode;
  TravelMode? _mode;

  /// Whether the trip is walking by wheelchair, as its route was found: its new routes
  /// and its matches to the roads are by wheelchair too. False when idle.
  bool get wheelchair => _wheelchair;
  bool _wheelchair = false;
  NavigationMode? _navigationMode;

  /// The route being followed: the one started with, or the latest new one. Null when
  /// idle.
  DirectionsRoute? get route => _route;
  DirectionsRoute? _route;

  /// What the trip's destination is called, as directions named it, to say you've
  /// arrived there; null when idle, or when it has no name to give, as when it's where
  /// you are.
  String? get destinationName => _destinationName;
  String? _destinationName;

  /// [route]'s steps, which [NavUpdate.stepIndex] indexes.
  List<NavStep> get steps => _steps;
  List<NavStep> _steps = const [];

  /// The locale [route]'s announcements are in, and spoken in.
  String? get language => _language;
  String? _language;

  /// Where navigation stood after the latest fix; null until the session starts.
  NavUpdate? get update => _update;
  NavUpdate? _update;

  /// When the latest fix was taken, however poor; null until one comes.
  DateTime? get lastFixAt => _lastFixAt;
  DateTime? _lastFixAt;

  /// Why fixes stopped coming, until one comes again.
  LocationProblem? get locationProblem => _locationProblem;
  LocationProblem? _locationProblem;

  /// Why the last try at a new route failed, until one is found or you're back on the
  /// route.
  RerouteFailure? get rerouteFailure => _rerouteFailure;
  RerouteFailure? _rerouteFailure;

  /// What the last failed try at a new route threw, for logs.
  Object? get rerouteError => _rerouteError;
  Object? _rerouteError;

  /// Whether announcements are silenced, until [setMuted] says otherwise: the stored
  /// [navigationMuted] setting, once it's been read, which is well before the first
  /// announcement of a trip can come due.
  bool get muted => _muted;
  bool _muted = false;

  /// Whether [setMuted] has been called, so the stored setting, read late, doesn't undo
  /// it.
  bool _mutedSet = false;

  late final List<StreamSubscription<bool>> _watchSettings;

  // Start with the normal navigation policy even if settings arrive after the first fix.
  bool _developerModeOn = false;
  bool _storedUseOffRouteEstimate = useOffRouteEstimate.defaultValue;
  bool _estimateDecides = useOffRouteEstimate.defaultValue;

  void _offRouteDetectionChanged() {
    final on = effectiveUseOffRouteEstimate(
      developerMode: _developerModeOn,
      stored: _storedUseOffRouteEstimate,
    );
    if (on == _estimateDecides) return;
    _estimateDecides = on;
    if (_state == NavigationState.idle) return;
    _recordOffRouteDetection();
    final session = _session;
    if (session != null) {
      unawaited(_call(() => session.setEstimateDecides(on)));
    }
  }

  /// Records the preference. Each fix records whether an estimate actually decided it.
  void _recordOffRouteDetection() => _recording?.text(
    SessionLogLevel.info,
    SessionLogSource.dart,
    'navigation: use off-route estimate: '
    '${_estimateDecides ? 'on' : 'off'}',
  );

  Future<void> _readMuted() async {
    final muted = await _settings.get(navigationMuted);
    if (_mutedSet || muted == _muted) return;
    _muted = muted;
    notifyListeners();
  }

  /// Silences announcements, or lets them be heard again, on this trip and the next
  /// ones, and stores that as the [navigationMuted] setting.
  ///
  /// Muting stops whatever is being said at once: someone who mutes wants quiet now,
  /// not after the sentence. Announcements that come due while muted are passed over
  /// for good, not said late on unmuting: by then they're about a point you may be past.
  /// Unmuting says nothing by itself; the next announcement due is heard.
  void setMuted(bool muted) {
    _mutedSet = true;
    // Stored even when it's no change here: the stored value may not have been read
    // yet, and may differ.
    unawaited(_settings.set(navigationMuted, muted));
    if (muted == _muted) return;
    _muted = muted;
    if (_state != NavigationState.idle) {
      _recording?.command(muted ? SessionCommand.mute : SessionCommand.unmute);
    }
    if (muted) {
      _roundabout = null;
      unawaited(_speaker.stop());
    }
    notifyListeners();
  }

  /// Which trip this is: each [start] and [end] moves it on, so that work for an earlier
  /// trip that finishes late is dropped.
  int get tripId => _trip;
  int _trip = 0;
  // A replacement keeps the session but supersedes unfinished road matches.
  int _routeRevision = 0;
  TripSession? _session;
  StreamSubscription<NavLocation>? _fixes;
  NavLocation? _lastFix;
  NavLocation? _pending;
  int _nextFixId = 1;
  bool _handling = false;

  /// The fixes the next one is matched with, every fix that came included, even those
  /// replaced before they were handled.
  final _window = MatchWindow();

  /// The end of the original route, which every new route goes to.
  LngLat? _destination;

  /// The utterances said, or passed over off the route, on this trip, by ID, so each is
  /// said at most once.
  final _spoken = <String>{};

  /// The last step for the queued roundabout instructions and whether
  /// the approach and its repeat were combined into one short prompt.
  ({int through, bool combined})? _roundabout;

  /// What [offRouteHold] or the backoff after a failure is timed with.
  Timer? _hold;

  /// Running from when a new route is asked for until [minRerouteInterval] after.
  Timer? _interval;

  /// A rejoin can resume guidance while the request is still outstanding.
  bool _rerouteInFlight = false;
  bool _waitingToReroute = false;
  Duration _backoff = rerouteBackoff;

  /// The last of the session calls made so far, which the next waits for.
  Future<void> _calls = Future.value();

  /// Where free drive last put you; null while it isn't taking fixes, or before its
  /// first (see [setFreeDrive]).
  ValueListenable<FreeDrivePosition?> get freeDrive => _freeDrive;
  final _freeDrive = ValueNotifier<FreeDrivePosition?>(null);

  /// Whether free drive is wanted, which it's done whenever there's no trip.
  bool _freeDriveWanted = false;

  /// Which run of free drive's positions this is: it moves on when free drive stops and
  /// when a trip starts, so a match that finishes late is dropped.
  int _freeRun = 0;
  StreamSubscription<NavLocation>? _freeFixes;
  NavLocation? _freePending;
  bool _freeHandling = false;

  /// Takes fixes, matched to the roads, for [freeDrive], or stops. While a trip is under
  /// way it shows nothing, and picks up as the trip ends.
  ///
  /// With [background], the fixes are asked for with the screen off too
  /// ([SharedFixes.fixes]): taken as free drive starts, it holds until it stops.
  void setFreeDrive(bool on, {bool background = false}) {
    if (on == _freeDriveWanted) return;
    _freeDriveWanted = on;
    if (on) {
      _freeFixes = _location
          .fixes(LocationActivity.driving, background: background)
          .listen(
            _onFreeFix,
            onError: (Object error) {
              // Nothing to show for it: the chevron stays where it was, and fixes come
              // again once it's put right.
              debugPrint('navigation: free drive: $error');
            },
          );
    } else {
      final fixes = _freeFixes;
      _freeFixes = null;
      if (fixes != null) unawaited(fixes.cancel());
      _clearFreeDrive();
    }
  }

  /// Forgets where free drive put you, and drops any match still to come.
  void _clearFreeDrive() {
    _freeRun++;
    _freePending = null;
    _freeHandling = false;
    _freeDrive.value = null;
  }

  void _onFreeFix(NavLocation fix) {
    // The trip takes it, and matches it with the same window.
    if (_state != NavigationState.idle) return;
    _window.add(fix);
    _freePending = fix;
    if (!_freeHandling) unawaited(_handleFreeFixes(_freeRun));
  }

  Future<void> _handleFreeFixes(int run) async {
    _freeHandling = true;
    try {
      while (run == _freeRun) {
        final fix = _freePending;
        if (fix == null) break;
        _freePending = null;
        final matched = await _matcher.matchFreeDrive(_window.fixes);
        if (run != _freeRun) return;
        _freeDrive.value = FreeDrivePosition.of(
          fix,
          matched,
          before: _freeDrive.value,
        );
      }
    } finally {
      if (run == _freeRun) _freeHandling = false;
    }
  }

  /// Starts navigating [route], traveling by [mode], which can't be transit, and by
  /// wheelchair if [mode] is walking and [wheelchair] is set, as [route] was found, to
  /// the place called [destinationName], if it has a name. Fixes start coming, the
  /// screen stays on, and the route's announcements are spoken as they're due.
  ///
  /// Only from idle: [end] the trip under way first.
  void start({
    required DirectionsRoute route,
    required TravelMode mode,
    required bool wheelchair,
    String? destinationName,
  }) {
    if (_state != NavigationState.idle) {
      throw StateError('a trip is under way ($_state)');
    }
    final navigation = navigationMode(mode);
    if (navigation == null) {
      throw ArgumentError.value(mode, 'mode', "can't be navigated");
    }
    final byWheelchair = mode.byWheelchair(wheelchair: wheelchair);
    _nextFixId = 1;
    _testDrive = autoDriveEnabled && mode == TravelMode.driving;
    if (!_testDrive) {
      _recorder?.start(mode: navigation, wheelchair: byWheelchair);
    }
    _recording?.command(SessionCommand.start);
    _recordOffRouteDetection();
    _trip++;
    _mode = mode;
    _wheelchair = byWheelchair;
    _navigationMode = navigation;
    _route = route;
    _destinationName = destinationName;
    _steps = route.navigable.steps();
    _language = route.navigable.language();
    final end = route.geometry.last;
    _destination = LngLat(end.lng, end.lat);
    _setState(NavigationState.acquiring);
    unawaited(_speaker.prepare(_language!));
    unawaited(_screen.keepOn());
    // The trip's position replaces free drive's.
    _clearFreeDrive();
    _listen();
    notifyListeners();
  }

  /// Ends the trip, from any state: stops the fixes, speech, and keeping the screen on.
  Future<void> end() async {
    if (_state == NavigationState.idle) return;
    final stopping = _stop();
    notifyListeners();
    await stopping;
  }

  /// Starts fixes again, after [locationProblem] said why they stopped and it's been put
  /// right: for everyone taking them, as they're [SharedFixes]. [locationProblem] stays
  /// until a fix comes.
  Future<void> resumeLocation() async {
    if (_state == NavigationState.idle) return;
    _recording?.command(SessionCommand.resumeLocation);
    _location.resume();
  }

  void _listen() {
    final trip = _trip;
    final activity = LocationActivity.of(_navigationMode!);
    // Free drive and Go still see real fixes. A test drive needs neither
    // the device's GPS nor its foreground location service.
    final stream = _testDrive
        ? _simulate(_route!.navigable).fixes(activity)
        : _location.fixes(activity, background: true);
    _fixes = stream.listen(
      (fix) {
        if (trip == _trip) _onFix(fix);
      },
      onError: (Object error) {
        if (trip != _trip) return;
        debugPrint('navigation: location: $error');
        _locationProblem = error is NavigationLocationError
            ? error.problem
            : LocationProblem.failed;
        _recording?.locationProblem(_locationProblem!.name);
        notifyListeners();
      },
    );
  }

  void _onFix(NavLocation fix) {
    if (_state == NavigationState.idle) return;
    // Number arrivals before pending fixes can coalesce. Keep the same ID when a
    // fix both updates the old route and starts a replacement.
    final recording = _recording;
    if (recording != null) {
      fix = NavLocation(
        lat: fix.lat,
        lng: fix.lng,
        horizontalAccuracy: fix.horizontalAccuracy,
        course: fix.course,
        courseAccuracy: fix.courseAccuracy,
        speed: fix.speed,
        speedAccuracy: fix.speedAccuracy,
        timestampMs: fix.timestampMs,
        fixId: _nextFixId++,
      );
      recording.fix(fix);
    }
    _lastFix = fix;
    _window.add(fix);
    _lastFixAt = DateTime.fromMillisecondsSinceEpoch(fix.timestampMs.toInt());
    _locationProblem = null;
    // While acquiring, keep the newest usable origin through a burst of fixes.
    if (_state == NavigationState.acquiring &&
        fix.horizontalAccuracy > acquiringAccuracy &&
        (_pending?.horizontalAccuracy ?? double.infinity) <=
            acquiringAccuracy) {
      return;
    }
    _pending = fix;
    if (!_handling) unawaited(_handlePending(_trip));
  }

  Future<void> _handlePending(int trip) async {
    _handling = true;
    try {
      while (trip == _trip) {
        final fix = _pending;
        if (fix == null) break;
        _pending = null;
        try {
          await _handle(fix, trip);
        } on Object catch (e) {
          debugPrint('navigation: fix: $e');
        }
      }
    } finally {
      if (trip == _trip) _handling = false;
    }
  }

  Future<void> _handle(NavLocation fix, int trip) async {
    switch (_state) {
      case NavigationState.idle:
        return;
      case NavigationState.acquiring:
        if (fix.horizontalAccuracy > acquiringAccuracy) {
          notifyListeners();
          return;
        }
        final route = _route!.navigable;
        final mode = _navigationMode!;
        final context = await _routeContext(route, trip);
        final estimateDecides = _estimateDecides;
        final session = await _call<TripSession?>(() async {
          // The previous trip may still have a worker in flight. Check again
          // before capturing this trip's route and recording on dispatch.
          if (trip != _trip) {
            context?.dispose();
            return null;
          }
          // A more recent good fix may have arrived during setup.
          final latest = _pending;
          final useLatest =
              latest != null && latest.horizontalAccuracy <= acquiringAccuracy;
          if (useLatest) _pending = null;
          return _startSession(
            route,
            mode,
            useLatest ? latest : fix,
            context,
            estimateDecides: estimateDecides,
          );
        });
        if (session == null) return;
        if (trip != _trip) {
          unawaited(_call(() async => session.dispose()));
          return;
        }
        _session = session;
        // A change while the session was starting, which had no session to tell.
        final now = _estimateDecides;
        if (now != estimateDecides) {
          unawaited(_call(() => session.setEstimateDecides(now)));
        }
        _setState(NavigationState.onRoute);
        _apply(session.current());
      case NavigationState.arrived:
        return;
      case NavigationState.onRoute ||
          NavigationState.offRoute ||
          NavigationState.rerouting:
        final session = _session!;
        final revision = _routeRevision;
        // [fix] is the newest to come, so the window ends with it.
        final matched = await _matcher.match(
          _navigationMode!,
          _window.fixes,
          wheelchair: _wheelchair,
        );
        if (trip != _trip || revision != _routeRevision) return;
        final update = await _call(() => session.updateLocation(fix, matched));
        if (trip != _trip || revision != _routeRevision) return;
        _apply(update);
    }
  }

  /// What the offline tiles say of [route], for the session to have with it; null when
  /// they can't say. Never throws: a failure is recorded as a warning, unless [trip] has
  /// ended meanwhile, and the route goes to the session without one.
  Future<RouteContext?> _routeContext(NavigableRoute route, int trip) async {
    try {
      var expired = false;
      final lookup = _matcher.routeContext(
        route,
        _navigationMode!,
        wheelchair: _wheelchair,
      );
      // Timing out does not cancel the native worker. Free a late result here
      // because it will never be transferred to the session.
      return await lookup
          .then((context) {
            if (!expired) return context;
            context?.dispose();
            return null;
          })
          .timeout(
            routeContextTimeout,
            onTimeout: () {
              expired = true;
              throw TimeoutException(
                'context lookup timed out',
                routeContextTimeout,
              );
            },
          );
    } on Object catch (e) {
      if (trip == _trip) {
        _recording?.text(
          SessionLogLevel.warning,
          SessionLogSource.dart,
          'navigation: route context: $e',
        );
      }
      return null;
    }
  }

  /// Makes [call] once the session calls before it are done.
  Future<T> _call<T>(Future<T> Function() call) {
    final result = _calls.then((_) => call());
    _calls = result.then<void>((_) {}, onError: (Object _) {});
    return result;
  }

  void _apply(NavUpdate update) {
    final previous = _update;
    _update = update;
    switch (_state) {
      case NavigationState.onRoute:
        if (update.status == TripStatus.complete) {
          _arrive();
        } else if (update.deviation == NavDeviation.offRoute) {
          _leave(atOnce: update.decidedByEstimate);
        }
      case NavigationState.offRoute:
        if (update.deviation != NavDeviation.offRoute) {
          _backOn();
          if (update.status == TripStatus.complete) _arrive();
        } else if (update.decidedByEstimate &&
            _hold != null &&
            _rerouteFailure == null) {
          // A newly enabled detector confirmed the departure. End only the
          // distance hold, preserving failure backoff and the minimum interval.
          _hold!.cancel();
          _holdEnded();
        }
      case NavigationState.rerouting:
        // A single match on the old road can be a transient snap during a turn.
        if (update.status == TripStatus.complete) {
          _backOn();
          _arrive();
        } else if (update.deviation != NavDeviation.offRoute &&
            previous?.deviation != NavDeviation.offRoute) {
          _backOn();
        }
      case NavigationState.acquiring ||
          NavigationState.arrived ||
          NavigationState.idle:
        break;
    }
    // After the state moves, so the update that takes you off the route is held to the
    // off-route rule, and the one that brings you back on is spoken.
    _speak(update);
    // Keep the arrival announcement in the recording.
    if (_state == NavigationState.arrived) {
      _recording?.command(SessionCommand.end);
      _recording?.end();
    }
    notifyListeners();
  }

  /// Says the instruction due if it hasn't been said, and only while on the route or
  /// arriving, and not [muted].
  ///
  /// Off the route, and while rerouting, the old route's announcements are about turns
  /// you're no longer heading for, so they're dropped rather than said. They're marked as
  /// said all the same, so one that came due while you were off isn't said late if you
  /// come back onto the line: by then it's about a point you may already be past.
  void _speak(NavUpdate update) {
    // Clear any backlog before queuing the next turn, even if no instruction
    // is due on the fix that takes us out of the roundabout.
    final through = _roundabout?.through;
    if (through != null &&
        (update.stepIndex > through || _state == NavigationState.arrived)) {
      _roundabout = null;
      unawaited(_speaker.stop());
    }
    final spoken = update.spokenInstruction;
    if (spoken == null || !_spoken.add(spoken.utteranceId) || _muted) return;
    switch (_state) {
      case NavigationState.onRoute || NavigationState.arrived:
        final text = _roundaboutGuidance(update, spoken);
        if (text == null) return;
        _recording?.spoken(text);
        unawaited(_speaker.speak(text));
      case NavigationState.offRoute ||
          NavigationState.rerouting ||
          NavigationState.acquiring ||
          NavigationState.idle:
        break;
    }
  }

  /// At a small roundabout the approach, repeat and exit can all fall
  /// within one sentence. Keep the exit choice and let the next turn be
  /// heard. Other maneuvers keep the router's wording and timing.
  String? _roundaboutGuidance(NavUpdate update, NavSpokenInstruction spoken) {
    final i = update.stepIndex;
    if (i >= _steps.length || _state == NavigationState.arrived) {
      return spoken.text;
    }
    final step = _steps[i];
    final type =
        update.visualInstruction?.primary.maneuverType ??
        step.visualInstructions.lastOrNull?.primary.maneuverType;
    final entering =
        type == ManeuverType.roundabout ||
        type == ManeuverType.rotary ||
        type == ManeuverType.roundaboutTurn;
    if (!entering && !_isRoundaboutExit(type)) return spoken.text;

    // Allow about three seconds for a short exit prompt, twice that for
    // the full entry instruction. Use the current speed where possible:
    // a recorded 11 m circle took 2 s despite a route estimate of 9 s.
    const exitSeconds = 3;
    final speed = update.location?.speed;
    final progress = update.progress;
    final seconds = speed != null && speed > 0 && progress != null
        ? progress.distanceToNextManeuver / speed
        : progress?.durationToNextManeuver ?? step.duration;
    if (!entering) {
      // Only omit a quick follow-up to a combined prompt. A standalone
      // exit instruction can also give the next turn.
      final circle = _roundabout;
      if (circle != null &&
          circle.through == i &&
          circle.combined &&
          seconds < exitSeconds) {
        return null;
      }
      _roundabout = (through: i, combined: false);
      return spoken.text;
    }

    final next = _steps.elementAtOrNull(i + 1);
    final exit = next?.visualInstructions.lastOrNull?.primary.maneuverType;
    final through = _isRoundaboutExit(exit) ? i + 1 : i;
    // A reroute just before the circle can give a departure sentence
    // followed by the entire final prompt, then repeat it seconds later.
    // Use the router's own words and ID, in any language.
    if (seconds <= 2 * exitSeconds) {
      for (final prompt in step.spokenInstructions) {
        if (prompt.triggerDistanceBeforeManeuver <
                spoken.triggerDistanceBeforeManeuver &&
            prompt.text.isNotEmpty &&
            spoken.text.endsWith(prompt.text)) {
          if (!_spoken.add(prompt.utteranceId)) return null;
          _roundabout = (through: through, combined: true);
          return prompt.text;
        }
      }
    }
    _roundabout = (through: through, combined: false);
    return spoken.text;
  }

  static bool _isRoundaboutExit(ManeuverType? type) =>
      type == ManeuverType.exitRoundabout || type == ManeuverType.exitRotary;

  /// Off the route, a new route is asked for after [offRouteHold], or [atOnce], each
  /// subject to [minRerouteInterval].
  void _leave({required bool atOnce}) {
    _setState(NavigationState.offRoute);
    _roundabout = null;
    // Whatever is being said, or waiting to be, is about the route you just left: cut it
    // off rather than let it run on while you're heading somewhere else.
    unawaited(_speaker.stop());
    _hold?.cancel();
    if (atOnce) {
      _hold = null;
      _holdEnded();
    } else {
      _hold = Timer(offRouteHold, _holdEnded);
    }
  }

  void _backOn() {
    _setState(NavigationState.onRoute);
    _hold?.cancel();
    _hold = null;
    _waitingToReroute = false;
    _rerouteFailure = null;
    _rerouteError = null;
    _backoff = rerouteBackoff;
  }

  void _arrive() {
    _setState(NavigationState.arrived);
    _pending = null;
    unawaited(_fixes?.cancel());
    _fixes = null;
    unawaited(_screen.release());
    _hold?.cancel();
    _hold = null;
    _waitingToReroute = false;
  }

  void _holdEnded() {
    _hold = null;
    if (_state != NavigationState.offRoute) return;
    _waitingToReroute = true;
    _tryReroute();
  }

  void _tryReroute() {
    if (!_waitingToReroute || _interval != null || _rerouteInFlight) return;
    _waitingToReroute = false;
    unawaited(_reroute(_trip));
  }

  Future<void> _reroute(int trip) async {
    _rerouteInFlight = true;
    bool pending() => trip == _trip && _state == NavigationState.rerouting;
    final session = _session!;
    final from = session.rerouteOrigin();
    // Wait for the hold and minimum interval, just as the request does. A
    // brief departure can clear before then. Retries stay quiet.
    if (!_muted && _rerouteFailure == null) {
      _recording?.text(
        SessionLogLevel.info,
        SessionLogSource.dart,
        'navigation: rerouting earcon',
      );
      _speaker.playRerouting();
    }
    _recording?.rerouteRequest(from);
    _setState(NavigationState.rerouting);
    _interval = Timer(minRerouteInterval, () {
      _interval = null;
      _tryReroute();
    });
    notifyListeners();
    try {
      final snapshot = RerouteContext(
        previous: _route!.navigable,
        geometryIndex: _update!.geometryIndex,
        origin: from,
        fixes: _window.fixes,
      );
      if (!_mode!.allowsLongTrips && isLongTrip(snapshot.from, _destination!)) {
        throw const DirectionsError(
          kind: DirectionsErrorKind.noRoute,
          message: 'Beyond the distance limit for walking and cycling',
        );
      }
      final route = await _routes.reroute(
        mode: _mode!,
        wheelchair: _wheelchair,
        context: snapshot,
        to: _destination!,
        request: (adapter) => _call(() async {
          if (!pending()) throw StateError('reroute superseded');
          return session.rerouteRequest(adapter);
        }),
      );
      if (!pending()) return;
      final context = await _routeContext(route.navigable, trip);
      if (!pending()) {
        context?.dispose();
        return;
      }
      // From where you are now, which may be past where the new route was asked from.
      final at = _lastFix!;
      // Queue the replacement synchronously with taking its origin. Any match
      // still outstanding predates it, and the pending fix is the origin itself.
      _routeRevision++;
      _pending = null;
      final update = await _call(
        () => session.replaceRoute(route.navigable, at, context),
      );
      if (!pending()) return;
      _route = route;
      _steps = route.navigable.steps();
      // The same as the old route's, unless the device's language changed on the way.
      final language = route.navigable.language();
      if (language != _language) {
        _language = language;
        unawaited(_speaker.prepare(language));
      }
      _backOn();
      _apply(update);
    } on Object catch (e) {
      if (!pending()) return;
      debugPrint('navigation: reroute: $e');
      _rerouteFailure = RerouteFailure.of(e);
      _rerouteError = e;
      _setState(NavigationState.offRoute);
      _hold = Timer(_backoff, _holdEnded);
      _backoff = Duration(
        microseconds: math.min(
          _backoff.inMicroseconds * 2,
          maxRerouteBackoff.inMicroseconds,
        ),
      );
      notifyListeners();
    } finally {
      if (trip == _trip) {
        _rerouteInFlight = false;
        _tryReroute();
      }
    }
  }

  /// Back to idle, letting go of everything the trip held.
  Future<void> _stop() {
    _recording?.command(SessionCommand.end);
    _trip++;
    _setState(NavigationState.idle);
    _hold?.cancel();
    _hold = null;
    _interval?.cancel();
    _interval = null;
    _rerouteInFlight = false;
    _waitingToReroute = false;
    _backoff = rerouteBackoff;
    _pending = null;
    _handling = false;
    final session = _session;
    _session = null;
    if (session != null) unawaited(_call(() async => session.dispose()));
    final fixes = _fixes;
    _fixes = null;
    _mode = null;
    _testDrive = false;
    _wheelchair = false;
    _navigationMode = null;
    _route = null;
    _destinationName = null;
    _steps = const [];
    _language = null;
    _update = null;
    _lastFix = null;
    _window.clear();
    _lastFixAt = null;
    _locationProblem = null;
    _rerouteFailure = null;
    _rerouteError = null;
    _destination = null;
    _spoken.clear();
    _roundabout = null;
    _recording?.end();
    return Future.wait([
      if (fixes != null) fixes.cancel(),
      _speaker.stop(),
      if (fixes != null) _screen.release(),
    ]);
  }

  @override
  void dispose() {
    for (final subscription in _watchSettings) {
      unawaited(subscription.cancel());
    }
    setFreeDrive(false);
    if (_state != NavigationState.idle) unawaited(_stop());
    _freeDrive.dispose();
    super.dispose();
  }
}

/// Where free drive puts you ([NavigationController.freeDrive]): on the road a fix was
/// matched to, heading the way the road goes, or at the fix itself, heading its course,
/// when it couldn't be matched.
@immutable
class FreeDrivePosition {
  const FreeDrivePosition({
    required this.lat,
    required this.lng,
    required this.bearing,
    this.speed,
    this.limit,
  });

  /// Where [fix], [matched] to the roads or not, puts you. The bearing is the matched
  /// road's, else the fix's course, else the one [before] had, since a fix standing
  /// still has no course.
  factory FreeDrivePosition.of(
    NavLocation fix,
    FreeDriveMatch? matched, {
    FreeDrivePosition? before,
  }) => FreeDrivePosition(
    limit: matched?.limit,
    lat: matched?.position.lat ?? fix.lat,
    lng: matched?.position.lng ?? fix.lng,
    bearing: matched?.position.heading ?? fix.course ?? before?.bearing ?? 0,
    speed: fix.speed,
  );

  final double lat;
  final double lng;

  /// In degrees clockwise from north.
  final double bearing;

  /// In meters per second, as the fix measured it; null if it didn't.
  final double? speed;

  final MatchedSpeedLimit? limit;

  @override
  bool operator ==(Object other) =>
      other is FreeDrivePosition &&
      other.lat == lat &&
      other.lng == lng &&
      other.bearing == bearing &&
      other.speed == speed &&
      other.limit == limit;

  @override
  int get hashCode => Object.hash(lat, lng, bearing, speed, limit);

  @override
  String toString() => 'FreeDrivePosition($lat, $lng, $bearing, $speed)';
}
