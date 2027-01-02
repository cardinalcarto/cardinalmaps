/// Where you are: a dot on the map, with a circle as wide as the position's accuracy, and
/// the button that moves the map to it. While the navigation screen shows, its chevron
/// shows where you are instead.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoAlertDialog, CupertinoDialogAction, showCupertinoDialog;
import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:geolocator/geolocator.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';

import '../navigation/navigation_controller.dart';
import '../navigation/navigation_scope.dart';
import '../saved/saved_feedback.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/app_visibility.dart';
import '../ui/startup_offers.dart';
import '../ui/symbols.dart';
import 'map.dart';
import 'map_control.dart';
import 'selection.dart';

/// The style's GeoJSON source for where you are.
const locationSource = 'location';

const _empty = {'type': 'FeatureCollection', 'features': <Object>[]};
const _color = '#1a73e8';

/// Adds the location source and the layers that draw it to [style], a MapLibre style:
/// under the selected place's pin, if it has one, and over everything else.
void addLocationLayers(Map<String, Object?> style) {
  (style['sources'] as Map<String, Object?>)[locationSource] = {
    'type': 'geojson',
    'data': _empty,
  };
  final layers = style['layers'] as List<Object?>;
  final pin = layers.indexWhere(
    (l) => (l as Map)['id'] == selectionPinLayers.first,
  );
  layers.insertAll(pin < 0 ? layers.length : pin, [
    {
      'id': 'location-accuracy',
      'type': 'fill',
      'source': locationSource,
      'filter': [
        '==',
        ['geometry-type'],
        'Polygon',
      ],
      'paint': {'fill-color': _color, 'fill-opacity': 0.15},
    },
    {
      'id': 'location-dot',
      'type': 'circle',
      'source': locationSource,
      'filter': [
        '==',
        ['geometry-type'],
        'Point',
      ],
      'paint': {
        'circle-radius': 7,
        'circle-color': _color,
        'circle-stroke-width': 2.5,
        'circle-stroke-color': '#ffffff',
      },
    },
  ]);
}

/// A position from the location service.
@immutable
class Fix {
  const Fix({required this.lng, required this.lat, required this.accuracy});

  final double lng;
  final double lat;

  /// How far off the position may be, in meters.
  final double accuracy;
}

/// The dot and its accuracy circle for [fix], or nothing for null, as GeoJSON.
Map<String, Object?> locationGeoJson(Fix? fix) {
  if (fix == null) return _empty;
  return {
    'type': 'FeatureCollection',
    'features': [
      if (fix.accuracy > 0)
        {
          'type': 'Feature',
          'properties': <String, Object?>{},
          'geometry': {
            'type': 'Polygon',
            'coordinates': [_circle(fix.lng, fix.lat, fix.accuracy)],
          },
        },
      {
        'type': 'Feature',
        'properties': <String, Object?>{},
        'geometry': {
          'type': 'Point',
          'coordinates': [fix.lng, fix.lat],
        },
      },
    ],
  };
}

/// A ring of [radius] meters around a point, closed, as GeoJSON coordinates. Close
/// enough to a circle on the sphere for the radii a position's accuracy has.
List<List<double>> _circle(double lng, double lat, double radius) {
  const steps = 48;
  const earthRadius = 6371008.8;
  final dLat = radius / earthRadius * 180 / math.pi;
  final dLng = dLat / math.max(math.cos(lat * math.pi / 180), 1e-6);
  return [
    for (var i = 0; i <= steps; i++)
      [
        lng + dLng * math.cos(2 * math.pi * i / steps),
        lat + dLat * math.sin(2 * math.pi * i / steps),
      ],
  ];
}

/// Whether the map could be moved to you, and if not, why.
enum LocateResult { located, serviceOff, denied, deniedForever, unavailable }

/// The platform's location service, behind what the app needs of it, so tests can fake it.
abstract class LocationSource {
  Future<bool> serviceEnabled();
  Future<LocationPermission> checkPermission();
  Future<LocationPermission> requestPermission();
  Future<bool> hasPrecisePermission();

  /// Positions as they change.
  Stream<Fix> positions();

  /// Limit both the native location request and the wait for a recent fix.
  static const recentFixTimeout = Duration(seconds: 10);

  /// A position now, or null if there's none to be had.
  /// With [recentOnly], never fall back to an old position on failure.
  Future<Fix?> current({bool recentOnly = false});
  Future<void> openAppSettings();
  Future<void> openLocationSettings();
}

/// [LocationSource] from `geolocator`.
class GeolocatorSource implements LocationSource {
  const GeolocatorSource();

  static Fix _fix(Position p) =>
      Fix(lng: p.longitude, lat: p.latitude, accuracy: p.accuracy);

  @override
  Future<bool> serviceEnabled() => Geolocator.isLocationServiceEnabled();

  @override
  Future<LocationPermission> checkPermission() => Geolocator.checkPermission();

  @override
  Future<LocationPermission> requestPermission() =>
      Geolocator.requestPermission();

  @override
  Future<bool> hasPrecisePermission() async =>
      !_android ||
      await Geolocator.getLocationAccuracy() == LocationAccuracyStatus.precise;

  /// On Android, the platform's location manager rather than Google Play services'
  /// fused provider, which asks you to turn on Google's Location Accuracy before it gives
  /// a position. The location manager uses what's on: GPS, and the platform's own fused
  /// provider where there is one.
  static LocationSettings _settings({
    int distanceFilter = 0,
    Duration? timeLimit,
  }) => _android
      ? AndroidSettings(
          distanceFilter: distanceFilter,
          forceLocationManager: true,
          timeLimit: timeLimit,
        )
      : LocationSettings(distanceFilter: distanceFilter, timeLimit: timeLimit);

  static bool get _android => defaultTargetPlatform == TargetPlatform.android;

  @override
  Stream<Fix> positions() => Geolocator.getPositionStream(
    locationSettings: _settings(distanceFilter: 2),
  ).map(_fix);

  /// How old a position can be and still count as where you are now.
  static const _recent = Duration(seconds: 30);

  /// A recent position if there is one, since a new one can take many seconds.
  @override
  Future<Fix?> current({bool recentOnly = false}) async {
    final last = await _lastKnown();
    if (last != null && DateTime.now().difference(last.timestamp) < _recent) {
      return _fix(last);
    }
    try {
      final position = await Geolocator.getCurrentPosition(
        locationSettings: _settings(
          // On Android the plugin unregisters the native listener on timeout.
          // Without a fix it can otherwise outlive the page indefinitely.
          timeLimit: _android || recentOnly
              ? LocationSource.recentFixTimeout
              : null,
        ),
      );
      if (recentOnly &&
          DateTime.now().difference(position.timestamp) >= _recent) {
        return null;
      }
      return _fix(position);
    } on Object {
      return recentOnly || last == null ? null : _fix(last);
    }
  }

  /// The last position the platform has, however old, without waiting for a new one;
  /// null without one, or without permission (never asked for).
  Future<Fix?> lastKnown() async {
    try {
      if (!locationAllowed(await checkPermission())) return null;
    } on Object {
      return null;
    }
    final last = await _lastKnown();
    return last == null ? null : _fix(last);
  }

  static Future<Position?> _lastKnown() async {
    try {
      return await Geolocator.getLastKnownPosition(
        forceAndroidLocationManager: _android,
      );
    } on Object {
      return null;
    }
  }

  @override
  Future<void> openAppSettings() => Geolocator.openAppSettings();

  @override
  Future<void> openLocationSettings() => Geolocator.openLocationSettings();
}

/// Whether the first-launch location prompt has been handled.
final locationOffered = Setting.flag('location.offered', false);

/// Whether [p] lets the app have your location.
bool locationAllowed(LocationPermission p) =>
    p == LocationPermission.always || p == LocationPermission.whileInUse;

final _disclosures = Expando<Future<void>>('location disclosure');

/// The map and Directions can both be the first place someone opts in.
/// Only ask Android after an affirmative answer, including on a later retry.
Future<bool?> showLocationDisclosure(
  BuildContext context, {
  bool firstLaunch = false,
}) async {
  final settings = StoreScope.of(context).settings;
  // A manual request can get here while the startup offer waits for the
  // map. Only the caller showing the dialog may ask Android afterwards.
  if (_disclosures[settings] case final pending?) {
    await pending;
    return null;
  }
  final done = Completer<void>();
  _disclosures[settings] = done.future;
  try {
    if (firstLaunch && await settings.get(locationOffered)) return null;
    if (!context.mounted) return null;
    final answer = await _discloseLocation(context);
    if (answer != null) await settings.set(locationOffered, true);
    return answer;
  } finally {
    _disclosures[settings] = null;
    done.complete();
  }
}

Future<bool?> _discloseLocation(BuildContext context) => showAppDialog<bool>(
  context: context,
  title: 'Enable location?',
  scrollable: true,
  message:
      'Cardinal Maps uses your location to show where you are and find nearby transit. '
      'With Trip details open, it can detect when you board. '
      'Turn-by-turn navigation and Go use precise location during your trip, '
      'even when the app is closed or the screen is off. Tap End to stop.\n\n'
      'Online, Cardinal receives your approximate location for search and can '
      'receive your precise location for directions, rerouting and nearby transit.',
  actions: const [
    AppDialogAction(label: 'No', value: false),
    AppDialogAction(label: 'Yes', value: true, isDefault: true),
  ],
);

Future<LocationPermission> permissionToLocate(
  LocationSource source, {
  Future<bool> Function()? explain,
}) async {
  final permission = await source.checkPermission();
  if (permission != LocationPermission.denied) return permission;
  if (explain != null && await explain() != true) return permission;
  return source.requestPermission();
}

/// Follows where you are once you've allowed it, and shows it on [map].
class LocationTracker {
  LocationTracker(this.map, {this.source = const GeolocatorSource()});

  final SparkleMapController map;
  final LocationSource source;

  /// The latest position, if any.
  Fix? get fix => _fix;
  Fix? _fix;
  StreamSubscription<Fix>? _positions;
  bool _visible = true;

  /// An active trip has its own fixes. The map dot never needs to keep
  /// a second location stream alive while the phone UI is hidden.
  void setVisible(bool visible) {
    _visible = visible;
    if (visible) {
      unawaited(startIfAllowed());
    } else {
      unawaited(_positions?.cancel());
      _positions = null;
      _fix = null;
    }
  }

  /// Starts showing where you are if you've already allowed it, without asking. A
  /// platform without a location service shows nothing.
  Future<void> startIfAllowed() async {
    try {
      if (locationAllowed(await source.checkPermission()) &&
          await source.serviceEnabled()) {
        _follow();
      }
    } on Object {
      return;
    }
  }

  void _follow() {
    if (!_visible) return;
    _positions ??= source.positions().listen(_show, onError: (Object _) {});
  }

  void _show(Fix fix) {
    _fix = fix;
    if (!_hidden) map.setGeoJson(locationSource, locationGeoJson(fix));
  }

  /// Whether the dot and its circle are off the map, while position updates keep
  /// coming, so that they're back where you are when shown again.
  bool get hidden => _hidden;
  bool _hidden = false;
  set hidden(bool hidden) {
    if (hidden == _hidden) return;
    _hidden = hidden;
    map.setGeoJson(locationSource, locationGeoJson(hidden ? null : _fix));
  }

  /// Moves the map to where you are, asking for permission first if it hasn't been given.
  Future<LocateResult> locate({Future<bool> Function()? explain}) async {
    try {
      return await _locate(explain);
    } on Object {
      // A platform without a location service.
      return LocateResult.unavailable;
    }
  }

  Future<LocateResult> _locate(Future<bool> Function()? explain) async {
    if (!await source.serviceEnabled()) return LocateResult.serviceOff;
    final permission = await permissionToLocate(source, explain: explain);
    if (permission == LocationPermission.deniedForever) {
      return LocateResult.deniedForever;
    }
    if (!locationAllowed(permission)) return LocateResult.denied;
    if (!_visible) return LocateResult.unavailable;
    _follow();
    final fix = _fix ?? await source.current();
    if (fix == null || !_visible) return LocateResult.unavailable;
    _show(fix);
    map.clearSubject();
    map.flyTo(
      lng: fix.lng,
      lat: fix.lat,
      zoom: math.max(locationZoom, map.camera?.zoom ?? 0),
    );
    return LocateResult.located;
  }

  void dispose() => setVisible(false);
}

/// The zoom the map moves to you at, unless it's already closer.
const locationZoom = 15.0;

/// The button that moves the map to where you are, and keeps the dot there.
class MyLocationButton extends StatefulWidget {
  const MyLocationButton({super.key, this.source = const GeolocatorSource()});

  final LocationSource source;

  @override
  State<MyLocationButton> createState() => _MyLocationButtonState();
}

class _MyLocationButtonState extends State<MyLocationButton> {
  LocationTracker? _tracker;

  /// Whether the navigation screen shows, and its trip: once the trip has a fix to start
  /// from, its chevron is where you are, so the dot hides until the screen closes. While
  /// the trip is still acquiring there's no chevron yet, so the dot stays. The button
  /// stays built under the screen (see `NavigationLayer`), so it hears all of it.
  NavigationScreen? _navigation;
  NavigationController? _trip;

  /// The dot appears as soon as you've allowed it, however that happened: directions can
  /// ask, and so can the system's settings, and the app resumes after either.
  late final AppLifecycleListener _lifecycle = AppLifecycleListener(
    onStateChange: (state) {
      if (!appVisible || state == AppLifecycleState.resumed) {
        _tracker?.setVisible(appVisible);
      }
    },
  );

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (_tracker != null) return;
    _tracker = LocationTracker(MapScope.of(context), source: widget.source)
      ..setVisible(appVisible);
    final scope = NavigationScope.maybeOf(context);
    _navigation = scope?.screen?..addListener(_navigationChanged);
    _trip = scope?.controller?..addListener(_navigationChanged);
    _navigationChanged();
    _lifecycle;
    final settings = StoreScope.of(context).settings;
    // Other startup offers wait until this one, and the permission it asks for, is
    // answered.
    final offered = Completer<void>();
    final offers = StartupOffersScope.maybeOf(context);
    final previous = offers?.answeredSoFar();
    offers?.hold(offered.future);
    WidgetsBinding.instance.addPostFrameCallback((_) async {
      try {
        await previous;
        if (mounted) await _offer(settings);
      } finally {
        offered.complete();
      }
    });
  }

  /// How long the offer waits for the map to finish drawing, at most: offline, it may
  /// never.
  static const _mapWait = Duration(seconds: 10);

  /// Waits for the map before the first-launch prompt. On iOS only the system
  /// asks for permission. Elsewhere you can decline or dismiss the offer first.
  Future<void> _offer(SettingsStore settings) async {
    final ios = Theme.of(context).platform == TargetPlatform.iOS;
    if (await settings.get(locationOffered)) return;
    final source = _tracker!.source;
    final LocationPermission permission;
    try {
      if (ios && !await source.serviceEnabled()) return;
      permission = await source.checkPermission();
    } on Object {
      // No location service available.
      return;
    }
    // On iOS geolocator reports an explicit denial as deniedForever.
    // Unanswered and restricted requests both appear as denied.
    if (locationAllowed(permission) ||
        (ios && permission == LocationPermission.deniedForever)) {
      await settings.set(locationOffered, true);
      return;
    }
    if (ios && permission != LocationPermission.denied) return;
    await _tracker!.map.firstComplete.timeout(_mapWait, onTimeout: () {});
    if (!mounted) return;
    final proceed = await _showOffer(ios: ios);
    if (proceed == null) return;
    if (ios) await settings.set(locationOffered, true);
    if (proceed && mounted) await _locate(explained: true);
  }

  Future<bool?> _showOffer({required bool ios}) {
    if (ios) {
      return showCupertinoDialog<bool>(
        context: context,
        builder: (context) => PopScope(
          canPop: false,
          child: CupertinoAlertDialog(
            content: const Text(
              'We use your location to show where you are on the map, '
              'find nearby transit stops, and guide you turn by turn. '
              'Online search uses your approximate location to find places nearby.',
            ),
            actions: [
              CupertinoDialogAction(
                onPressed: () => Navigator.pop(context, true),
                child: const Text('Continue'),
              ),
            ],
          ),
        ),
      );
    }
    return showLocationDisclosure(context, firstLaunch: true);
  }

  void _navigationChanged() => _tracker!.hidden =
      (_navigation?.shown ?? false) &&
      switch (_trip?.state) {
        null || NavigationState.idle || NavigationState.acquiring => false,
        _ => true,
      };

  @override
  void dispose() {
    _navigation?.removeListener(_navigationChanged);
    _trip?.removeListener(_navigationChanged);
    _lifecycle.dispose();
    _tracker?.dispose();
    super.dispose();
  }

  Future<void> _locate({bool explained = false}) async {
    final tracker = _tracker!;
    final result = await tracker.locate(
      explain:
          !explained && Theme.of(context).platform == TargetPlatform.android
          ? () async => mounted && await showLocationDisclosure(context) == true
          : null,
    );
    if (!mounted) return;
    final (
      String message,
      String? action,
      VoidCallback? onAction,
    ) = switch (result) {
      LocateResult.located => ('', null, null),
      LocateResult.serviceOff => (
        'Location is off',
        'Settings',
        tracker.source.openLocationSettings,
      ),
      LocateResult.denied => (
        'Cardinal needs your location to show where you are',
        null,
        null,
      ),
      LocateResult.deniedForever => (
        'Location is turned off for Cardinal',
        'Settings',
        tracker.source.openAppSettings,
      ),
      LocateResult.unavailable => (
        "Your location isn't available right now",
        null,
        null,
      ),
    };
    if (message.isEmpty) return;
    showSheetMessage(context, message, action: action, onAction: onAction);
  }

  @override
  Widget build(BuildContext context) => MapControl(
    tooltip: 'My location',
    icon: AppSymbols.of(context).myLocation,
    onPressed: _locate,
  );
}
