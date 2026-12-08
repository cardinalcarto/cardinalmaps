/// The phone's end of CarPlay and Android Auto: tells the car's screen about the trip, and does what
/// the car's buttons ask.
library;

import 'dart:async';

import 'package:collection/collection.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart' show AppLifecycleState, WidgetsBinding;
import 'package:routing/routing.dart';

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
/// you ([NavigationController.freeDrive]), as `{lat, lng, bearing, speed}`, and null
/// when it has nowhere. Free drive takes fixes only while a car is connected, and with
/// [freeDriveInBackground] it takes them with the phone locked too.
///
/// With [destinations], the car is offered places to get directions to
/// ([CarDestinations]): it's sent `places` and `directions`, and says which it chose
/// with `go`.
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
    this.freeDrive = false,
    this.freeDriveInBackground = false,
    this.endTripCarLeaves = false,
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

  /// The route whose line was last sent, and the number it was sent under.
  DirectionsRoute? _route;
  int _routeId = 0;

  /// What was last sent of the trip; null when that there's none.
  Map<String, Object?>? _sent;

  static const _same = DeepCollectionEquality();

  /// Starts following the controller, and listening to the car.
  void start() {
    _channel.onCall = _called;
    controller.addListener(_changed);
    offlineMode?.addListener(_offlineModeChanged);
    if (freeDrive) controller.freeDrive.addListener(_sendHere);
    _watchUnits = settings.watch(unitSystem).listen((units) {
      if (units == _units) return;
      _units = units;
      _changed();
    });
    // A car may have connected before this engine started.
    unawaited(() async {
      if (await _quietly(() => _channel.invoke<bool>('hello')) ?? false) {
        _connect();
      }
    }());
  }

  void dispose() {
    _channel.onCall = null;
    _carGone?.cancel();
    controller.removeListener(_changed);
    offlineMode?.removeListener(_offlineModeChanged);
    unawaited(_watchUnits?.cancel());
    _disconnect();
    if (freeDrive) controller.freeDrive.removeListener(_sendHere);
  }

  void _called(String method, Object? arguments) {
    switch (method) {
      case 'connected':
        _carGone?.cancel();
        _carGone = null;
        _connect();
      case 'disconnected':
        _disconnect();
        if (endTripCarLeaves && controller.state != NavigationState.idle) {
          _carGone?.cancel();
          _carGone = Timer(carGoneGrace, _carStayedGone);
        }
      case 'go':
        unawaited(destinations?.go(arguments));
      case 'end':
        debugPrint('car: asked to end the trip (${controller.state.name})');
        unawaited(controller.end());
      case 'setMuted':
        if (arguments case final bool muted) controller.setMuted(muted);
    }
  }

  void _carStayedGone() {
    _carGone = null;
    if (_connected ||
        controller.state == NavigationState.idle ||
        _phoneShown()) {
      return;
    }
    debugPrint('car: the car went mid-trip, with the phone not showing it');
    unawaited(controller.end());
  }

  /// Sends everything again: the car's screen starts knowing nothing.
  void _connect() {
    // Told twice when a car's there as this starts: by the car, and by `hello`.
    if (_connected) return;
    _connected = true;
    _route = null;
    _sent = null;
    unawaited(_sendMap());
    _changed(force: true);
    destinations?.start(
      (method, arguments) =>
          unawaited(_quietly(() => _channel.invoke<void>(method, arguments))),
    );
    if (freeDrive) {
      _sendHere();
      // Fixes from now until the car goes.
      controller.setFreeDrive(true, background: freeDriveInBackground);
    }
  }

  void _disconnect() {
    if (!_connected) return;
    _connected = false;
    destinations?.stop();
    if (freeDrive) controller.setFreeDrive(false);
  }

  /// Tells the car where free drive puts you.
  void _sendHere() {
    if (!_connected) return;
    final here = controller.freeDrive.value;
    unawaited(
      _quietly(
        () => _channel.invoke<void>(
          'here',
          here == null
              ? null
              : {
                  CarKeys.lat: here.lat,
                  CarKeys.lng: here.lng,
                  CarKeys.bearing: here.bearing,
                  CarKeys.speed: here.speed,
                },
        ),
      ),
    );
  }

  /// Whether the car's map was last sent offline mode on.
  bool? _sentOffline;

  void _offlineModeChanged() {
    if (_connected && offlineMode?.value != _sentOffline) unawaited(_sendMap());
  }

  Future<void> _sendMap() async {
    try {
      final (tiles, view, agent, offline) = await (
        this.tiles(),
        this.view(),
        userAgent(),
        offlineMode?.current() ?? Future.value(false),
      ).wait;
      if (!_connected) return;
      _sentOffline = offline;
      await _channel.invoke<void>('map', {
        CarKeys.tileJson: tiles.tileJson,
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

  void _changed({bool force = false}) {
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
