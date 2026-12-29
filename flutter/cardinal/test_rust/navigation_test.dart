// A simulated trip through the real navigation session: Ferrostar's controller in the
// routing library, over a route the offline router made from the Andorra fixture tiles,
// driven by the app's navigation controller and simulated fixes.
//
// It runs on the host, not on a device, with the host build of `routing_flutter`. Build
// it first, from `crates/`:
//
//   cargo build --release -p routing_flutter
//
// then, from `flutter/cardinal`:
//
//   timeout 45 flutter test --timeout 10s test_rust
//
// It's kept out of `test/`, whose tests never load the routing library, and out of
// `integration_test/`, which `flutter test` runs on a device.
import 'dart:async';
import 'dart:io';

import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/navigation/road_matcher.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/location_activity.dart';
import 'package:cardinal/navigation/navigation_location.dart';
import 'package:cardinal/navigation/shared_fixes.dart';
import 'package:cardinal/navigation/speed_limit.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart';
// The routing package's tests load the host build the same way; the app has no other
// reason to load it from a path.
// ignore: implementation_imports
import 'package:routing/src/rust/frb_generated.dart';

import '../test/fakes/fake_navigation.dart';
import '../test/fakes/fake_routes.dart';

/// The fixture tiles, built by mainline Valhalla 3.9.1 (`build_extract`).
const tiles = '../../valinor/valhalla-graphtile/fixtures/andorra-tiles.tar';

String library() {
  final name = Platform.isMacOS
      ? 'librouting_flutter.dylib'
      : Platform.isWindows
      ? 'routing_flutter.dll'
      : 'librouting_flutter.so';
  return '../../crates/target/release/$name';
}

/// [RoadMatcher] over [router] directly, as [OfflineRoadMatcher] is over the offline area's.
class RouterRoadMatcher implements RoadMatcher {
  RouterRoadMatcher(this.router);

  final OfflineRouter router;
  int matched = 0;

  @override
  Future<FreeDriveMatch?> matchFreeDrive(List<NavLocation> fixes) =>
      router.matchFreeDrive(fixes: fixes);

  @override
  Future<MatchedPosition?> match(
    NavigationMode mode,
    List<NavLocation> fixes, {
    required bool wheelchair,
  }) async {
    final position = await router.matchPosition(
      mode: mode,
      wheelchair: wheelchair,
      fixes: fixes,
    );
    if (position != null) matched++;
    return position;
  }

  @override
  Future<RouteContext?> routeContext(
    NavigableRoute route,
    NavigationMode mode, {
    required bool wheelchair,
  }) => router.routeContext(route: route, mode: mode, wheelchair: wheelchair);
}

/// Simulated fixes along [route] that come one at a time, each when [next] is called,
/// as [SimulatedLocationSource]'s would: a second's drive apart, stamped by [now].
///
/// The test paces them to the controller, which keeps only the newest fix while one is
/// being handled: fixes on a timer would be skipped on a slow machine, and a short step
/// with them, with its announcement.
class PacedLocationSource extends NavigationLocationSource {
  PacedLocationSource(this.route, {required this.now});

  final NavigableRoute route;
  final DateTime Function() now;
  StreamController<NavLocation>? _fixes;
  LocationSimulation? _simulation;
  double _speed = 0;

  @override
  Stream<NavLocation> fixes(LocationActivity activity) {
    final fixes = _fixes = StreamController<NavLocation>();
    _speed = SimulatedLocationSource.speed(activity);
    final simulation = _simulation = LocationSimulation(
      route: route,
      resampleDistance: _speed,
      bias: SimulationBias.none,
      biasMeters: 0,
    );
    fixes.add(_stamped(simulation.current(), _speed));
    return fixes.stream;
  }

  /// Sends the next fix: the last again, standing still, once the simulation has
  /// finished.
  void next() {
    final fixes = _fixes;
    final simulation = _simulation;
    if (fixes == null || simulation == null || fixes.isClosed) return;
    fixes.add(
      simulation.isFinished()
          ? _stamped(simulation.current(), 0)
          : _stamped(simulation.advance(), _speed),
    );
  }

  NavLocation _stamped(NavLocation fix, double speed) => NavLocation(
    lat: fix.lat,
    lng: fix.lng,
    horizontalAccuracy: SimulatedLocationSource.accuracy,
    course: fix.course,
    courseAccuracy: fix.course == null ? null : 10,
    speed: speed,
    speedAccuracy: 1,
    timestampMs: now().millisecondsSinceEpoch,
  );
}

void main() {
  setUpAll(() async {
    await RustLib.init(externalLibrary: ExternalLibrary.open(library()));
  });

  Future<(OfflineRouter, DirectionsRoute)> drive() async {
    final router = await OfflineRouter.open(tileSets: [tiles]);
    final adapter = DirectionsAdapter.valhalla(
      endpointUrl: 'offline:route',
      costing: 'auto',
      alternates: 0,
      language: 'de-AT',
      units: DistanceUnits.kilometers,
      wheelchair: false,
    );
    final request = adapter.request(
      from: const DirectionsPoint(lat: 42.5078, lng: 1.5211),
      to: const DirectionsPoint(lat: 42.5355, lng: 1.583),
    );
    final response = await router.route(body: request.body);
    final route = (await adapter.parse(body: response.body)).first;
    return (router, route);
  }

  test('Android Auto drives the route to arrival without GPS', () async {
    final (router, route) = await drive();
    final gps = FakeNavigationLocation();
    var clock = DateTime.utc(2026, 11, 14);
    final controller = NavigationController(
      routes: FakeRoutes(),
      location: SharedFixes(gps),
      simulate: (route) => SimulatedLocationSource(
        route,
        interval: const Duration(milliseconds: 10),
        now: () => clock = clock.add(const Duration(seconds: 1)),
      ),
      speaker: FakeSpeaker(),
      screen: FakeScreenWake(),
      settings: SettingsStore.inMemory(),
      matcher: RouterRoadMatcher(router),
    )..autoDriveEnabled = true;
    addTearDown(controller.dispose);
    final arrived = Completer<void>();
    controller.addListener(() {
      if (controller.state == NavigationState.arrived && !arrived.isCompleted) {
        arrived.complete();
      }
    });
    controller.start(route: route, mode: TravelMode.driving, wheelchair: false);
    await arrived.future.timeout(const Duration(seconds: 40));
    expect(gps.activities, isEmpty);
    expect(controller.testDrive, isTrue);
    await controller.end();
  }, timeout: const Timeout(Duration(seconds: 60)));

  test('a simulated trip arrives on matched positions, saying each '
      'announcement once', () async {
    final (router, route) = await drive();
    final expected = [
      for (final step in route.navigable.steps())
        for (final spoken in step.spokenInstructions) spoken.text,
    ];
    expect(expected, isNotEmpty);

    final routes = FakeRoutes();
    final speaker = FakeSpeaker();
    final matcher = RouterRoadMatcher(router);
    var clock = DateTime.utc(2026, 11, 14);
    // Fixes a second's drive apart, each once the one before has been handled.
    final source = PacedLocationSource(
      route.navigable,
      // Stamped a second apart, as they'd come: the matcher won't join fixes that
      // would have taken longer to drive between than the time between them.
      now: () => clock = clock.add(const Duration(seconds: 1)),
    );
    final controller = NavigationController(
      routes: routes,
      location: SharedFixes(source),
      speaker: speaker,
      screen: FakeScreenWake(),
      settings: SettingsStore.inMemory(),
      matcher: matcher,
    );
    final states = <NavigationState>[];
    var updates = 0;
    var followedMatches = 0;
    var decidedByEstimate = 0;
    final speedLimits = <SpeedLimitToShow?>{};
    NavUpdate? handled;
    controller.addListener(() {
      final update = controller.update;
      // Each fix handled gives a new update: then the next fix comes.
      if (update != null && !identical(update, handled)) {
        handled = update;
        source.next();
      }
      if (update != null && controller.state == NavigationState.onRoute) {
        updates++;
        if (update.matched) followedMatches++;
        if (update.decidedByEstimate) decidedByEstimate++;
        speedLimits.add(speedLimitOf(controller));
      }
      if (states.isEmpty || states.last != controller.state) {
        states.add(controller.state);
      }
    });

    controller.start(route: route, mode: TravelMode.driving, wheelchair: false);
    final watch = Stopwatch()..start();
    // Each fix is matched with up to the whole trip before it, which takes a few seconds
    // in all here and several times that on a slower machine.
    while (controller.state != NavigationState.arrived &&
        watch.elapsed < const Duration(seconds: 40)) {
      await Future<void>.delayed(const Duration(milliseconds: 20));
    }

    expect(states, [
      NavigationState.acquiring,
      NavigationState.onRoute,
      NavigationState.arrived,
    ]);
    // Valhalla has no de-AT, so the route is in de-DE, and spoken in it.
    expect(speaker.languages, ['de-DE']);
    expect(speaker.said, expected);
    expect(routes.rerouted, isEmpty);
    // Fixes on the road's line all match it, and are followed.
    expect(matcher.matched, greaterThan(10));
    expect(followedMatches, greaterThan(updates * 0.9));
    // With offline context and default settings, every fix after the start
    // should be judged by the off-route estimate.
    expect(decidedByEstimate, updates - 1);
    expect(controller.update!.stepIndex, controller.steps.length);
    // Andorra's limits are posted in km/h on Vienna signs, and the route's streets are
    // 50 km/h where the map says.
    expect(
      speedLimits,
      contains((
        sign: SpeedLimitSign.vienna,
        unit: SpeedLimitUnit.kilometersPerHour,
        speed: 50,
      )),
    );
    expect(speedLimits, contains(null));
    expect(speedLimitOf(controller), isNull);
    await controller.end();
    controller.dispose();
  }, timeout: const Timeout(Duration(seconds: 60)));
}
