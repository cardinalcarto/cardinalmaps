/// The phone's end of CarPlay and Android Auto: tells the car's screen about the trip, and does what
/// the car's buttons ask.
library;

import 'dart:async';

import 'package:collection/collection.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart'
    show AppLifecycleListener, AppLifecycleState, WidgetsBinding;
import 'package:routing/routing.dart';

import '../geocoder/address.dart';
import '../l10n/app_localizations.dart';
import '../l10n/lookup.dart';
import '../map/map.dart' show MapTiles;
import '../map/viewport.dart';
import '../navigation/navigation_controller.dart';
import '../offline/offline_mode.dart';
import '../store/store.dart';
import '../units.dart';
import '../user_agent.dart';
import 'car_destinations.dart';
import 'car_keys.dart';
import 'car_trip.dart';

/// Where the car's map opens before there's a trip to follow: no closer than this, so
/// it shows the town around where the phone's map was looking.
const carOpeningMaxZoom = 14.0;

/// What carries messages to and from the app's car code: the platform's, or a fake
/// in tests.
abstract class CarChannel {
  /// Sends [method] with [arguments], for its answer.
  Future<T?> invoke<T>(String method, [Object? arguments]);

  /// Called with each message from the car's code.
  set onCall(void Function(String method, Object? arguments)? onCall);
}

/// [CarChannel] on `cardinal/car`, which `CarPlayBridge.swift` serves on iOS and
/// `CarBridge.kt` on Android.
class PlatformCarChannel implements CarChannel {
  static const _channel = MethodChannel('cardinal/car');

  @override
  Future<T?> invoke<T>(String method, [Object? arguments]) =>
      _channel.invokeMethod<T>(method, arguments);

  @override
  set onCall(void Function(String method, Object? arguments)? onCall) =>
      _channel.setMethodCallHandler(
        onCall == null
            ? null
            : (call) async => onCall(call.method, call.arguments),
      );
}

/// Keeps the car's screen in step with [controller]'s trip, through the app's car code
/// ([CarChannel]).
///
/// The car's screen is drawn by the car system's templates and, under them, by a map in a
/// Flutter engine of its own, which shares nothing with this one: what either shows is
/// what's sent from here. While a car is connected, it's sent:
///
/// - `map`, once: where the map's tiles come from, as [tiles] says, and where it opens
///   ([view], no closer than [carOpeningMaxZoom], north up), with the app's
///   `User-Agent` and whether [offlineMode] is on; and again each time that changes,
///   which the car's map takes only that from;
/// - `route`, when the trip's route changes: its line, under a number ([carRouteOf]);
/// - `trip`, when what [carTripOf] says of the trip changes, which is at each fix, and
///   null when the trip ends.
///
/// With [freeDrive], it's also sent `here` while there's no trip: where free drive puts
/// you ([NavigationController.freeDrive]), with the posted limit when known, and null
/// when it has nowhere. Android Auto tells us when its map is visible, independently
/// of the longer-lived session that handles guidance and the instrument cluster.
///
/// With [destinations], the car is offered places to get directions to
/// ([CarDestinations]): it's sent `places` and `directions`, and says which it chose
/// with `go`. For a long trip, `confirmDirections` asks the car for approval
/// before routing. Only a true answer starts the request.
///
/// Nothing is sent with no car connected, so the phone alone does no more work than
/// before. The car's code says when one connects (`connected`), which sends it all
/// again, and when it's gone (`disconnected`).
///
/// With [endTripCarLeaves], a trip under way as the car goes ends with it, unless the
/// phone's screen is showing the app ([phoneShown]): CarPlay's, since iOS shows nothing of
/// a trip the car left behind but its location indicator. It ends [carGoneGrace] after,
/// if the car hasn't come back by then, as wireless CarPlay does after a moment's
/// dropout, nor the phone shown it. Android Auto's carries on, in
/// the navigation notification, with its End.
///
/// The car's End ends the trip ([NavigationController.end]) and its mute button sets
/// [NavigationController.setMuted], as the phone's do, so both screens show the same.
///
/// [freeDrive] and [destinations] are for the car code that shows them, which handles
/// `here`, `places` and `directions`, and sends `go`: Android Auto's and CarPlay's.
class CarLink {
  CarLink({
    required this.controller,
    required this.settings,
    required this.tiles,
    required this.view,
    this.offlineMode,
    this.tileChanges,
    this.freeDrive = false,
    this.freeDriveInBackground = false,
    this.endTripCarLeaves = false,
    this.unattendedArrivalTimeout,
    this.destinations,
    bool Function()? phoneShown,
    CarChannel? channel,
    AppLocalizations Function()? words,
  }) : _phoneShown = phoneShown ?? _appResumed,
       _channel = channel ?? PlatformCarChannel(),
       _words = words ?? deviceLocalizations;

  final NavigationController controller;

  /// Whether the car is shown where you are with no trip (see `here` above).
  final bool freeDrive;

  /// Whether free drive's fixes are asked for with the screen off: CarPlay's, since
  /// whether iOS counts the CarPlay scene as foreground for location isn't known.
  /// Android Auto's needn't be: Android counts the car's host as foreground.
  final bool freeDriveInBackground;

  /// Whether a trip under way ends as the car goes, if the phone isn't showing it.
  final bool endTripCarLeaves;

  /// On Android the trip can outlive both screens. Once arrived, end it
  /// after this long with the phone hidden and no car connected. Arrival
  /// itself releases the trip's fixes, independently of this UI timeout.
  final Duration? unattendedArrivalTimeout;
  Timer? _arrival;
  AppLifecycleListener? _lifecycle;

  /// How long a car that went has to come back before the trip ends with it
  /// ([endTripCarLeaves]).
  static const carGoneGrace = Duration(seconds: 15);

  /// Ends the trip once [carGoneGrace] is up, while the car's gone.
  Timer? _carGone;

  /// Whether the phone's screen is showing the app.
  final bool Function() _phoneShown;

  /// Showing the app, if only behind Control Center or a call's banner (inactive).
  static bool _appResumed() => switch (WidgetsBinding.instance.lifecycleState) {
    AppLifecycleState.resumed || AppLifecycleState.inactive => true,
    _ => false,
  };

  /// What the car offers to get directions to, if it offers any.
  final CarDestinations? destinations;
  final SettingsStore settings;

  /// Where the map's tiles come from.
  final Future<MapTiles> Function() tiles;
  final Listenable? tileChanges;

  /// Where the car's map opens: where you are as last known, or where the phone's
  /// map is looking, or was when the app last closed.
  final Future<MapViewport> Function() view;

  /// Offline mode, which the car's map follows as the phone's does; off without it.
  final OfflineMode? offlineMode;

  final CarChannel _channel;
  final AppLocalizations Function() _words;

  UnitSystem _units = UnitSystem.locale;
  StreamSubscription<UnitSystem>? _watchUnits;
  bool _connected = false;
  bool _visible = false;

  /// The route whose line was last sent, and the number it was sent under.
  DirectionsRoute? _route;
  int _routeId = 0;

  /// What was last sent of the trip; null when that there's none.
  Map<String, Object?>? _sent;

  static const _same = DeepCollectionEquality();

  /// Starts following the controller, and listening to the car.
  void start() {
    if (unattendedArrivalTimeout != null) {
      _lifecycle = AppLifecycleListener(onStateChange: (_) => _updateArrival());
      _updateArrival();
    }
    _channel.onCall = _called;
    controller.addListener(_changed);
    offlineMode?.addListener(_offlineModeChanged);
    tileChanges?.addListener(_tilesChanged);
    if (freeDrive) controller.freeDrive.addListener(_sendHere);
    _watchUnits = settings.watch(unitSystem).listen((units) {
      if (units == _units) return;
      _units = units;
      _changed();
    });
    // A car may have connected before this engine started.
    unawaited(() async {
      final session = await _quietly(() => _channel.invoke<Object>('hello'));
      // CarPlay answers with a boolean. Android Auto includes the state of
      // the session that may have started this engine.
      if (session == true || session is Map) {
        _connect(session);
      }
    }());
  }

  void dispose() {
    _lifecycle?.dispose();
    _arrival?.cancel();
    _channel.onCall = null;
    _carGone?.cancel();
    controller.removeListener(_changed);
    offlineMode?.removeListener(_offlineModeChanged);
    tileChanges?.removeListener(_tilesChanged);
    unawaited(_watchUnits?.cancel());
    _disconnect();
    if (freeDrive) controller.freeDrive.removeListener(_sendHere);
  }

  void _called(String method, Object? arguments) {
    switch (method) {
      case 'connected':
        if (_carGone != null) debugPrint('car: reconnected during grace');
        _carGone?.cancel();
        _carGone = null;
        _connect(arguments);
      case 'visible':
        _visible = arguments == true;
        _updateFreeDrive();
      case 'autoDrive':
        if (_connected) controller.autoDriveEnabled = true;
      case 'disconnected':
        _disconnect();
        _updateArrival();
        if (endTripCarLeaves && controller.state != NavigationState.idle) {
          _carGone?.cancel();
          _carGone = Timer(carGoneGrace, _carStayedGone);
          debugPrint('car: disconnected, waiting ${carGoneGrace.inSeconds}s');
        }
      case 'go':
        unawaited(
          destinations?.go(arguments, confirmLongTrip: _confirmLongTrip),
        );
      case 'navigate':
        _navigate(arguments);
      case 'end':
        debugPrint('car: asked to end the trip (${controller.state.name})');
        destinations?.cancel();
        unawaited(controller.end());
      case 'setMuted':
        if (arguments case final bool muted) controller.setMuted(muted);
    }
  }

  void _navigate(Object? uri) {
    if (!_connected) return;
    unawaited(
      destinations?.navigate(
        uri,
        choose: _chooseDestination,
        confirmLongTrip: _confirmLongTrip,
      ),
    );
  }

  Future<int?> _chooseDestination(List<Place> places, bool replacing) {
    final words = _words();
    return _quietly(
      () => _channel.invoke<int>('chooseDestination', {
        CarKeys.title: replacing
            ? words.carReplaceDestination
            : words.carDestinations,
        CarKeys.places: [
          for (final place in places)
            {
              CarKeys.name: placeTitle(place),
              CarKeys.detail: placeSubtitle(place),
            },
        ],
      }),
    );
  }

  Future<bool?> _confirmLongTrip() {
    final words = _words();
    return _quietly(
      () => _channel.invoke<bool>('confirmDirections', {
        CarKeys.status: words.longTripMessage,
        CarKeys.cancel: words.longTripCancel,
        CarKeys.proceed: words.longTripContinue,
      }),
    );
  }

  void _carStayedGone() {
    _carGone = null;
    if (_connected || controller.state == NavigationState.idle) return;
    if (_phoneShown()) {
      debugPrint('car: phone showing trip at end of grace');
      return;
    }
    debugPrint('car: the car went mid-trip, with the phone not showing it');
    unawaited(controller.end());
  }

  /// Sends everything again: the car's screen starts knowing nothing.
  void _connect(Object? session) {
    // Told twice when a car's there as this starts: by the car, and by `hello`.
    if (_connected) return;
    _connected = true;
    _visible = session is! Map || session['visible'] == true;
    controller.autoDriveEnabled =
        session is Map && session['autoDrive'] == true;
    _route = null;
    _sent = null;
    unawaited(_sendMap());
    _changed(force: true);
    destinations?.start(
      (method, arguments) =>
          unawaited(_quietly(() => _channel.invoke<void>(method, arguments))),
    );
    if (session case {'navigate': final String uri}) _navigate(uri);
    if (freeDrive) _sendHere();
  }

  void _updateFreeDrive() {
    if (!freeDrive) return;
    controller.setFreeDrive(
      _connected && _visible && controller.state == NavigationState.idle,
      background: freeDriveInBackground,
    );
  }

  void _disconnect() {
    if (!_connected) return;
    _connected = false;
    destinations?.stop();
    controller.autoDriveEnabled = false;
    if (controller.testDrive) unawaited(controller.end());
    _updateFreeDrive();
  }

  /// Tells the car where free drive puts you.
  void _sendHere() {
    if (!_connected) return;
    final here = controller.freeDrive.value;
    unawaited(_quietly(() => _channel.invoke<void>('here', carHereOf(here))));
  }

  /// Whether the car's map was last sent offline mode on.
  bool? _sentOffline;

  void _offlineModeChanged() {
    if (_connected && offlineMode?.value != _sentOffline) unawaited(_sendMap());
  }

  int _tileGeneration = 0;
  void _tilesChanged() {
    _tileGeneration++;
    if (_connected) unawaited(_sendMap());
  }

  int _mapRequest = 0;
  Future<void> _sendMap() async {
    final request = ++_mapRequest;
    try {
      final (tiles, view, agent, offline) = await (
        this.tiles(),
        this.view(),
        userAgent(),
        offlineMode?.current() ?? Future.value(false),
      ).wait;
      if (!_connected || request != _mapRequest) return;
      _sentOffline = offline;
      await _channel.invoke<void>('map', {
        CarKeys.tileJson: tiles.tileJson,
        if (_tileGeneration != 0) CarKeys.tileGeneration: _tileGeneration,
        CarKeys.basemap: tiles.basemap,
        CarKeys.userAgent: agent,
        CarKeys.offline: offline,
        CarKeys.view: MapViewport(
          lng: view.lng,
          lat: view.lat,
          zoom: view.zoom,
        ).zoomedOutTo(carOpeningMaxZoom).arg,
      });
    } on Object catch (e) {
      // The trip is still shown in the car's templates, over no map.
      debugPrint('car: map: $e');
    }
  }

  void _updateArrival() {
    final timeout = unattendedArrivalTimeout;
    if (timeout == null) return;
    if (controller.state != NavigationState.arrived ||
        _connected ||
        _phoneShown()) {
      _arrival?.cancel();
      _arrival = null;
      return;
    }
    // Clear only the arrival screen. Go mode may still need its own fixes.
    _arrival ??= Timer(timeout, () => unawaited(controller.end()));
  }

  void _changed({bool force = false}) {
    _updateFreeDrive();
    _updateArrival();
    // The trip the car left behind is over: a later one isn't ended for it.
    if (controller.state == NavigationState.idle) {
      _carGone?.cancel();
      _carGone = null;
    }
    if (!_connected) return;
    final route = controller.route;
    if (route == null) {
      // The car's map lets go of the line as the trip ends: the next trip sends its
      // own, even along the same route.
      _route = null;
    } else if (!identical(route, _route)) {
      _route = route;
      _routeId++;
      unawaited(
        _quietly(
          () => _channel.invoke<void>(
            'route',
            carRouteOf(_routeId, route.geometry),
          ),
        ),
      );
    }
    final trip = carTripOf(
      controller,
      words: _words(),
      units: _units.onDevice,
      route: _routeId,
    );
    if (!force && _same.equals(trip, _sent)) return;
    _sent = trip;
    unawaited(_quietly(() => _channel.invoke<void>('trip', trip)));
  }

  static Future<T?> _quietly<T>(Future<T?> Function() call) async {
    try {
      return await call();
    } on Object catch (e) {
      // Navigation goes on without the car's screen.
      debugPrint('car: $e');
      return null;
    }
  }
}
