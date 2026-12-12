import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:routing/routing.dart';

import '../developer/developer_mode.dart';
import '../directions/route_source.dart';
import '../l10n/lookup.dart';
import '../store/store.dart';
import 'location_activity.dart';
import 'road_matcher.dart';
import 'navigation_location.dart';
import 'session_recorder.dart';
import 'shared_fixes.dart';
import 'speech.dart';
import 'trace_report.dart';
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
/// | | rerouting | still off after [offRouteHold], or at once if experimental off-route detection put you off ([NavUpdate.decidedByEstimate]); either way, only once [minRerouteInterval] has passed since the last new route was asked for |
/// | | idle | [end] |
/// | [NavigationState.rerouting] | on route | a new route came, and the session follows it |
/// | | off route | no new route came: tried again after a backoff, from [rerouteBackoff] doubling to [maxRerouteBackoff], with [rerouteFailure] saying why |
/// | | idle | [end] |
/// | [NavigationState.arrived] | idle | [end], when you say you're done; never by itself |
///
/// While rerouting, fixes still go to the old route, so the banner and progress keep
/// up; the new route replaces it when it comes.
///
/// Leaving the route cuts off whatever is being said. Off the route and while rerouting,
/// the old route's announcements aren't spoken, and aren't spoken late either; speaking
/// picks up with the new route, or with the old one's next announcement once you're back
/// on it.
///
/// There's no state for having lost your location: [lastFixAt] says how stale it is,
/// and when fixes stop because location was turned off, permission was taken away or the
/// service failed, [locationProblem] says why, until a fix comes again ([resumeLocation]
/// starts them again once it's fixed, for everyone taking them).
///
/// [end], from any state, goes to idle and stops the trip's fixes, speech, and keeping
/// the screen on. Fixes are [SharedFixes], taken with the screen off too
/// ([SharedFixes.background]), so others taking them, such as go mode, keep getting
/// them, and the service that keeps them coming with the screen off runs on while go
/// mode holds it.
///
/// [muted] silences navigation: whatever is being said stops, and nothing more is said,
/// "Rerouting" included, until it's unmuted. It's here rather than in the screen's
/// button so that every screen showing the trip, a car's included, shares it. It's the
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
/// route starts from the session's [TripSession.rerouteOrigin], the latest match when
/// there was one.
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
/// ## Measuring the drive
///
/// A driving trip is measured for traffic priors when [measureDrive] gives it a
/// [DriveMeasurement] (see `trace_report.dart`): from then on its fixes are matched by
/// the measurement, which measures the same match, rather than by the matcher. The stops
/// the trip passes are passed on to it. It finishes, uploading what it measured, when
/// the trip arrives or is ended, whichever comes first; a trip ended before its
/// measurement started measures nothing. Walking and cycling are never measured, and
/// neither is free drive.
///
/// ## Recording
///
/// A [SessionRecorder] records fixes, state changes, announcements, new routes
/// requested and commands from [start] through arrival or [end], whichever comes
/// first. Free drive isn't recorded.
///
/// Each route goes to the session with its context from the offline tiles, asked of the
/// [RoadMatcher] just before the session starts or replaces its route, so the session's
/// off-route estimate is always of the route it follows. Without a context, for want of
/// tiles or because reading them failed, the route goes alone and navigation is just the
/// same.
///
/// ## Experimental off-route detection
///
/// In developer mode, the [experimentalOffRouteDetection] setting has the session say
/// you're off the route by that estimate, the probability that you've left it, rather than
/// by how far from the route's line you are; otherwise the estimate is only recorded. The
/// session is told as it starts and whenever the setting changes during the trip, and the
/// recording says which it was, from the trip's start and at each change. Off the route
/// by the estimate, a new route is asked for without [offRouteHold]: the estimate has
/// already waited for enough fixes to be sure, where a distance can be one fix thrown off
/// by buildings.
class NavigationController extends ChangeNotifier {
  NavigationController({
    required this._routes,
    required this._location,
    required this._speaker,
    required this._screen,
    required this._matcher,
    required this._settings,
    this._startSession = RustTripSession.start,
    this._measureDrive,
    this._recorder,
  }) {
    unawaited(_readMuted());
    _watchSettings = [
      _settings.watch(developerMode).listen((on) {
        _developerModeOn = on;
        _offRouteDetectionChanged();
      }, onError: _ignore),
      _settings.watch(experimentalOffRouteDetection).listen((on) {
        _experimentalStored = on;
        _offRouteDetectionChanged();
      }, onError: _ignore),
    ];
  }

  static void _ignore(Object _) {}

  final RouteSource _routes;
  final SharedFixes _location;
  final Speaker _speaker;
  final ScreenWake _screen;
  final RoadMatcher _matcher;
  final TripSessionStarter _startSession;
  final SettingsStore _settings;
  final DriveMeasurementStarter? _measureDrive;

  /// What records each trip; null records nothing.
  final SessionRecorder? _recorder;

  /// The trip can stay on screen after the recording has ended at arrival.
  SessionRecorder? get _recording =>
      _recorder?.recording == true ? _recorder : null;

  /// The trip's measurement, once it has started; null when not measuring.
  DriveMeasurement? _measurement;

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

  /// The [developerMode] and [experimentalOffRouteDetection] settings; null until read.
  bool? _developerModeOn;
  bool? _experimentalStored;

  /// Whether navigation uses experimental off-route detection: off until both settings
  /// have been read ([effectiveExperimentalOffRouteDetection]).
  bool _experimentalOffRouteDetection = false;

  /// Follows a change to either setting: during a trip, it's recorded, and the session,
  /// once there is one, is told.
  void _offRouteDetectionChanged() {
    final on = switch ((_developerModeOn, _experimentalStored)) {
      (final developer?, final stored?) =>
        effectiveExperimentalOffRouteDetection(
          developerMode: developer,
          stored: stored,
        ),
      _ => false,
    };
    if (on == _experimentalOffRouteDetection) return;
    _experimentalOffRouteDetection = on;
    if (_state == NavigationState.idle) return;
    _recordOffRouteDetection();
    final session = _session;
    if (session != null) {
      unawaited(_call(() => session.setExperimentalOffRouteDetection(on)));
    }
  }

  /// Records whether experimental off-route detection is on.
  void _recordOffRouteDetection() => _recording?.text(
    SessionLogLevel.info,
    SessionLogSource.dart,
    'navigation: experimental off-route detection: '
    '${_experimentalOffRouteDetection ? 'on' : 'off'}',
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
    if (muted) unawaited(_speaker.stop());
    notifyListeners();
  }

  /// Which trip this is: each [start] and [end] moves it on, so that work for an earlier
  /// trip that finishes late is dropped.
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

  /// What [offRouteHold] or the backoff after a failure is timed with.
  Timer? _hold;

  /// Running from when a new route is asked for until [minRerouteInterval] after.
  Timer? _interval;

  /// Whether a hold ended while [_interval] was running, so a new route is asked for when
  /// it ends.
  bool _waitingForInterval = false;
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
        final matched = await _matcher.match(
          NavigationMode.driving,
          _window.fixes,
          wheelchair: false,
        );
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
    _recorder?.start(mode: navigation, wheelchair: byWheelchair);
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
    if (navigation == NavigationMode.driving) {
      unawaited(_startMeasuring(_trip, DateTime.now(), route.navigable));
    }
    notifyListeners();
  }

  Future<void> _startMeasuring(
    int trip,
    DateTime started,
    NavigableRoute route,
  ) async {
    final start = _measureDrive;
    if (start == null) return;
    final measurement = await start(started, route);
    if (measurement == null) return;
    if (trip != _trip || _state == NavigationState.arrived) {
      // Ended (or arrived) before it started: it measured nothing.
      await measurement.finish();
      return;
    }
    _measurement = measurement;
  }

  /// Finishes the trip's measurement, uploading what it measured.
  void _finishMeasuring() {
    final measurement = _measurement;
    _measurement = null;
    if (measurement != null) unawaited(measurement.finish());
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
    _fixes = _location
        .fixes(LocationActivity.of(_navigationMode!), background: true)
        .listen(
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
        final experimental = _experimentalOffRouteDetection;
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
            experimentalOffRouteDetection: experimental,
          );
        });
        if (session == null) return;
        if (trip != _trip) {
          unawaited(_call(() async => session.dispose()));
          return;
        }
        _session = session;
        // A change while the session was starting, which had no session to tell.
        final now = _experimentalOffRouteDetection;
        if (now != experimental) {
          unawaited(_call(() => session.setExperimentalOffRouteDetection(now)));
        }
        _setState(NavigationState.onRoute);
        _apply(session.current());
      case NavigationState.arrived:
        // The trip is over; the fix only keeps [lastFixAt] fresh.
        notifyListeners();
      case NavigationState.onRoute ||
          NavigationState.offRoute ||
          NavigationState.rerouting:
        final session = _session!;
        final revision = _routeRevision;
        // [fix] is the newest to come, so the window ends with it.
        final measurement = _measurement;
        final matched = measurement != null
            ? await measurement.match(_window.fixes)
            : await _matcher.match(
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
      case NavigationState.rerouting ||
          NavigationState.acquiring ||
          NavigationState.arrived ||
          NavigationState.idle:
        // Rerouting waits for its answer whatever the old route says.
        break;
    }
    // After the state moves, so the update that takes you off the route is held to the
    // off-route rule, and the one that brings you back on is spoken.
    _speak(update.spokenInstruction);
    // Keep the arrival announcement, then stop all capture even if the arrival
    // screen stays open and keeps receiving fixes.
    if (_state == NavigationState.arrived) {
      _recording?.command(SessionCommand.end);
      _recording?.end();
    }
    notifyListeners();
  }

  /// Says [spoken] if it hasn't been said on this trip, and only while on the route or
  /// arriving, and not [muted].
  ///
  /// Off the route, and while rerouting, the old route's announcements are about turns
  /// you're no longer heading for, so they're dropped rather than said. They're marked as
  /// said all the same, so one that came due while you were off isn't said late if you
  /// come back onto the line: by then it's about a point you may already be past.
  void _speak(NavSpokenInstruction? spoken) {
    if (spoken == null || !_spoken.add(spoken.utteranceId) || _muted) return;
    switch (_state) {
      case NavigationState.onRoute || NavigationState.arrived:
        _recording?.spoken(spoken.text);
        unawaited(_speaker.speak(spoken.text));
      case NavigationState.offRoute ||
          NavigationState.rerouting ||
          NavigationState.acquiring ||
          NavigationState.idle:
        break;
    }
  }

  /// Off the route, a new route is asked for after [offRouteHold], or [atOnce], each
  /// subject to [minRerouteInterval].
  void _leave({required bool atOnce}) {
    _setState(NavigationState.offRoute);
    // Whatever is being said, or waiting to be, is about the route you just left: cut it
    // off rather than let it run on while you're heading somewhere else.
    unawaited(_speaker.stop());
    // Said once as you leave, not on each try for a new route, so a reroute that keeps
    // failing doesn't keep repeating it. Only in the route's own language: with no
    // translation for it, staying quiet beats another language in this voice.
    final rerouting = localizationsFor(_language!)?.rerouting;
    if (rerouting != null && !_muted) {
      _recording?.spoken(rerouting);
      unawaited(_speaker.speak(rerouting));
    }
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
    _waitingForInterval = false;
    _rerouteFailure = null;
    _rerouteError = null;
    _backoff = rerouteBackoff;
  }

  void _arrive() {
    _setState(NavigationState.arrived);
    _finishMeasuring();
    _hold?.cancel();
    _hold = null;
    _waitingForInterval = false;
  }

  void _holdEnded() {
    _hold = null;
    if (_state != NavigationState.offRoute) return;
    if (_interval != null) {
      _waitingForInterval = true;
      return;
    }
    unawaited(_reroute(_trip));
  }

  void _intervalEnded() {
    _interval = null;
    if (!_waitingForInterval) return;
    _waitingForInterval = false;
    _holdEnded();
  }

  Future<void> _reroute(int trip) async {
    final session = _session!;
    final from = session.rerouteOrigin();
    _recording?.rerouteRequest(from);
    _setState(NavigationState.rerouting);
    _interval = Timer(minRerouteInterval, _intervalEnded);
    notifyListeners();
    try {
      final route = await _routes.reroute(
        mode: _mode!,
        wheelchair: _wheelchair,
        from: LngLat(from.lng, from.lat),
        to: _destination!,
        request: (adapter) =>
            _call(() async => session.rerouteRequest(adapter)),
      );
      if (trip != _trip) return;
      final context = await _routeContext(route.navigable, trip);
      if (trip != _trip) {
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
      if (trip != _trip) return;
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
      if (trip != _trip) return;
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
    _waitingForInterval = false;
    _backoff = rerouteBackoff;
    _pending = null;
    _handling = false;
    _finishMeasuring();
    final session = _session;
    _session = null;
    if (session != null) unawaited(_call(() async => session.dispose()));
    final fixes = _fixes;
    _fixes = null;
    _mode = null;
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
    _recording?.end();
    return Future.wait([
      if (fixes != null) fixes.cancel(),
      _speaker.stop(),
      _screen.release(),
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
  });

  /// Where [fix], [matched] to the roads or not, puts you. The bearing is the matched
  /// road's, else the fix's course, else the one [before] had, since a fix standing
  /// still has no course.
  factory FreeDrivePosition.of(
    NavLocation fix,
    MatchedPosition? matched, {
    FreeDrivePosition? before,
  }) => FreeDrivePosition(
    lat: matched?.lat ?? fix.lat,
    lng: matched?.lng ?? fix.lng,
    bearing: matched?.heading ?? fix.course ?? before?.bearing ?? 0,
    speed: fix.speed,
  );

  final double lat;
  final double lng;

  /// In degrees clockwise from north.
  final double bearing;

  /// In meters per second, as the fix measured it; null if it didn't.
  final double? speed;

  @override
  bool operator ==(Object other) =>
      other is FreeDrivePosition &&
      other.lat == lat &&
      other.lng == lng &&
      other.bearing == bearing &&
      other.speed == speed;

  @override
  int get hashCode => Object.hash(lat, lng, bearing, speed);

  @override
  String toString() => 'FreeDrivePosition($lat, $lng, $bearing, $speed)';
}
