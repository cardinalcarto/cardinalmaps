import 'dart:async';
import 'dart:math' as math;

import 'package:cardinal/map/layers.dart';
import 'package:cardinal/map/location.dart';
import 'package:cardinal/map/map.dart';
import 'package:cardinal/map/map_drawing.dart';
import 'package:cardinal/map/overlays.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_scope.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/startup_offers.dart';
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoDialogAction;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geolocator/geolocator.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_location.dart';
import '../fakes/fake_map.dart';
import '../fakes/fake_navigation.dart';
import '../fakes/fake_place_store.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_saved_store.dart';

const seattle = Fix(lng: -122.3321, lat: 47.6062, accuracy: 25);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('Android bounds ordinary location requests without a fix', (
    tester,
  ) async {
    const channel = MethodChannel('flutter.baseflow.com/geolocator');
    final messenger = tester.binding.defaultBinaryMessenger;
    final pending = Completer<Object?>();
    var asked = false;
    messenger.setMockMethodCallHandler(channel, (call) async {
      if (call.method != 'getCurrentPosition') return null;
      asked = true;
      return pending.future;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    var finished = false;
    unawaited(
      const GeolocatorSource().current().then((fix) {
        expectSync(fix, isNull);
        finished = true;
      }),
    );
    await tester.pump();
    expect(asked, isTrue);
    expect(finished, isFalse);
    await tester.pump(LocationSource.recentFixTimeout);
    expect(finished, isTrue);
    pending.complete();
    await tester.pump();
  });

  test(
    'recent-only location never falls back to a stale platform fix',
    () async {
      const channel = MethodChannel('flutter.baseflow.com/geolocator');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      final now = DateTime.now();
      final stale = now.subtract(const Duration(hours: 1));
      DateTime? next;
      messenger.setMockMethodCallHandler(channel, (call) async {
        final last = call.method == 'getLastKnownPosition';
        if (!last && next == null) throw PlatformException(code: 'unavailable');
        return {
          'timestamp': (last ? stale : next!).millisecondsSinceEpoch,
          'longitude': seattle.lng,
          'latitude': seattle.lat,
          'accuracy': seattle.accuracy,
        };
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      const source = GeolocatorSource();
      expect((await source.current())?.lng, seattle.lng);
      expect(await source.current(recentOnly: true), isNull);
      next = stale;
      expect(await source.current(recentOnly: true), isNull);
      next = now;
      expect((await source.current(recentOnly: true))?.lng, seattle.lng);
    },
  );

  group('the dot', () {
    test('is nothing without a position', () {
      expect(locationGeoJson(null)['features'], isEmpty);
    });

    test('has an accuracy circle as wide as the accuracy', () {
      final features = locationGeoJson(seattle)['features']! as List;
      expect(features, hasLength(2));
      final ring =
          ((features[0] as Map)['geometry'] as Map)['coordinates'][0] as List;
      expect(ring.first, ring.last, reason: 'a closed ring');
      // Every vertex is the accuracy away, within a few percent.
      for (final vertex in ring.cast<List<double>>()) {
        final dLat = (vertex[1] - seattle.lat) * math.pi / 180 * 6371008.8;
        final dLng =
            (vertex[0] - seattle.lng) *
            math.pi /
            180 *
            6371008.8 *
            math.cos(seattle.lat * math.pi / 180);
        expect(math.sqrt(dLat * dLat + dLng * dLng), closeTo(25, 0.5));
      }
      expect(((features[1] as Map)['geometry'] as Map)['coordinates'], [
        seattle.lng,
        seattle.lat,
      ]);
    });

    test('has no circle when the accuracy is unknown', () {
      final features =
          locationGeoJson(const Fix(lng: 0, lat: 0, accuracy: 0))['features']!
              as List;
      expect(features, hasLength(1));
    });

    test('is drawn under the selected place, in both styles', () async {
      for (final s in MapStyle.values) {
        final style = await styleFor(MapLayers(style: s));
        final ids = [
          for (final layer in style['layers']! as List) (layer as Map)['id'],
        ];
        expect(ids.sublist(ids.length - 4), [
          'location-accuracy',
          'location-dot',
          'selection-pin-trim',
          'selection-pin',
        ], reason: '$s');
        expect((style['sources']! as Map).containsKey(locationSource), isTrue);
      }
    });
  });

  group('locating', () {
    test('moves the map to you and shows the dot', () async {
      final map = FakeMap()..subject = true;
      final tracker = LocationTracker(map, source: FakeLocation(now: seattle));
      expect(await tracker.locate(), LocateResult.located);
      expect(map.flownTo, (
        lng: seattle.lng,
        lat: seattle.lat,
        zoom: locationZoom,
      ));
      expect(map.geoJson[locationSource], locationGeoJson(seattle));
      expect(
        map.subject,
        isFalse,
        reason: 'the map follows you now, not a place',
      );
    });

    test('asks for permission the first time', () async {
      final source = FakeLocation(
        permission: LocationPermission.denied,
        granted: LocationPermission.whileInUse,
        now: seattle,
      );
      final tracker = LocationTracker(FakeMap(), source: source);
      expect(await tracker.locate(), LocateResult.located);
      expect(source.asked, 1);
    });

    test('says why it could not', () async {
      Future<LocateResult> locate(FakeLocation source) =>
          LocationTracker(FakeMap(), source: source).locate();
      expect(
        await locate(FakeLocation(enabled: false, now: seattle)),
        LocateResult.serviceOff,
      );
      expect(
        await locate(
          FakeLocation(
            permission: LocationPermission.denied,
            granted: LocationPermission.denied,
          ),
        ),
        LocateResult.denied,
      );
      expect(
        await locate(
          FakeLocation(permission: LocationPermission.deniedForever),
        ),
        LocateResult.deniedForever,
      );
      expect(await locate(FakeLocation()), LocateResult.unavailable);
    });

    test('a refusal leaves the map where it was', () async {
      final map = FakeMap();
      await LocationTracker(
        map,
        source: FakeLocation(permission: LocationPermission.deniedForever),
      ).locate();
      expect(map.flownTo, isNull);
      expect(map.geoJson, isEmpty);
    });
  });

  test(
    "a platform without a location service shows nothing, and says so",
    () async {
      final broken = _Broken();
      final map = FakeMap();
      await LocationTracker(map, source: broken).startIfAllowed();
      expect(
        await LocationTracker(map, source: broken).locate(),
        LocateResult.unavailable,
      );
      expect(map.geoJson, isEmpty);
    },
  );

  group('the first launch', () {
    const title = 'Enable location?';

    Future<StartupOffers> launch(
      WidgetTester tester, {
      required FakeMap map,
      required SettingsStore settings,
      required FakeLocation source,
    }) async {
      final offers = StartupOffers();
      await tester.pumpWidget(
        MapScope(
          controller: map,
          overlays: MapOverlays(),
          drawing: MapDrawing(),
          child: StoreScope(
            store: Store.withoutDatabase(
              places: FakePlaceStore(),
              saved: FakeSavedStore(FakePlaceStore()),
              settings: settings,
            ),
            child: MaterialApp(
              // A new key each launch, so the button starts afresh.
              home: Scaffold(
                body: Center(
                  child: StartupOffersScope(
                    offers: offers,
                    child: MyLocationButton(key: UniqueKey(), source: source),
                  ),
                ),
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      return offers;
    }

    testWidgets('offers your location, and No means never again', (
      tester,
    ) async {
      final settings = SettingsStore.inMemory();
      final source = FakeLocation(
        permission: LocationPermission.denied,
        now: seattle,
      );
      final map = FakeMap();
      await launch(tester, map: map, settings: settings, source: source);
      expect(find.text(title), findsOneWidget);
      expect(
        find.textContaining('precise location during your trip'),
        findsOneWidget,
      );
      expect(find.textContaining('the screen is off'), findsOneWidget);
      expect(
        find.textContaining('approximate location for search'),
        findsOneWidget,
      );
      expect(
        find.textContaining('directions, rerouting and nearby transit'),
        findsOneWidget,
      );

      await tester.tap(find.text('No'));
      await tester.pumpAndSettle();
      expect(find.text(title), findsNothing);
      expect(source.asked, 0);
      expect(map.flownTo, isNull);

      await launch(tester, map: map, settings: settings, source: source);
      expect(find.text(title), findsNothing);
    });

    testWidgets(
      'after declining, My location explains again before asking Android',
      (tester) async {
        final source = FakeLocation(permission: LocationPermission.denied);
        await launch(
          tester,
          map: FakeMap(),
          settings: SettingsStore.inMemory(),
          source: source,
        );
        await tester.tap(find.text('No'));
        await tester.pumpAndSettle();
        await tester.tap(find.byTooltip('My location'));
        await tester.pumpAndSettle();
        expect(find.text(title), findsOneWidget);
        expect(source.asked, 0);
        await tester.tap(find.text('Yes'));
        await tester.pumpAndSettle();
        expect(source.asked, 1);
      },
    );

    testWidgets('the map releases its own fixes when the app is hidden', (
      tester,
    ) async {
      final source = FakeLocation();
      await launch(
        tester,
        map: FakeMap(),
        settings: SettingsStore.inMemory(),
        source: source,
      );
      expect(source.positionsController.hasListener, isTrue);
      tester.binding
        ..handleAppLifecycleStateChanged(AppLifecycleState.inactive)
        ..handleAppLifecycleStateChanged(AppLifecycleState.hidden)
        ..handleAppLifecycleStateChanged(AppLifecycleState.paused);
      await tester.pump();
      expect(source.positionsController.hasListener, isFalse);
      tester.binding
        ..handleAppLifecycleStateChanged(AppLifecycleState.hidden)
        ..handleAppLifecycleStateChanged(AppLifecycleState.inactive)
        ..handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      expect(source.positionsController.hasListener, isTrue);
      expect(source.asked, 0);
    });

    testWidgets(
      'iOS explains location use and waits for Continue before asking',
      (tester) async {
        final settings = SettingsStore.inMemory();
        final source = FakeLocation(
          permission: LocationPermission.denied,
          granted: LocationPermission.whileInUse,
          now: seattle,
        );
        final map = FakeMap();
        await launch(tester, map: map, settings: settings, source: source);
        expect(
          find.text(
            'We use your location to show where you are on the map, '
            'find nearby transit stops, and guide you turn by turn. '
            'Online search uses your approximate location to find places nearby.',
          ),
          findsOneWidget,
        );
        final action = tester.widget<CupertinoDialogAction>(
          find.byType(CupertinoDialogAction),
        );
        expect(action.isDefaultAction, isFalse);
        expect(action.isDestructiveAction, isFalse);
        expect(find.text('Continue'), findsOneWidget);
        await tester.tapAt(const Offset(5, 5));
        await tester.pumpAndSettle();
        await tester.binding.handlePopRoute();
        await tester.pumpAndSettle();
        expect(find.text('Continue'), findsOneWidget);
        expect(source.asked, 0);
        expect(await settings.get(locationOffered), isFalse);

        await tester.tap(find.text('Continue'));
        await tester.pumpAndSettle();
        expect(source.asked, 1);
        expect(await settings.get(locationOffered), isTrue);
        expect(map.flownTo, (
          lng: seattle.lng,
          lat: seattle.lat,
          zoom: locationZoom,
        ));
      },
      variant: TargetPlatformVariant.only(TargetPlatform.iOS),
    );

    testWidgets(
      'iOS respects a denial and does not ask again on the next launch',
      (tester) async {
        final settings = SettingsStore.inMemory();
        final source = FakeLocation(
          permission: LocationPermission.denied,
          granted: LocationPermission.deniedForever,
        );
        final map = FakeMap();
        final offers = await launch(
          tester,
          map: map,
          settings: settings,
          source: source,
        );
        await tester.tap(find.text('Continue'));
        await tester.pumpAndSettle();
        await offers.answered();
        expect(source.asked, 1);
        expect(source.listening, 0);
        expect(map.flownTo, isNull);
        expect(find.text('Settings'), findsOneWidget);
        expect(source.appSettingsOpened, 0);
        await tester.tap(find.text('Settings'));
        await tester.pumpAndSettle();
        expect(source.appSettingsOpened, 1);

        await launch(tester, map: map, settings: settings, source: source);
        expect(find.byType(CupertinoDialogAction), findsNothing);
        expect(source.asked, 1);
      },
      variant: TargetPlatformVariant.only(TargetPlatform.iOS),
    );

    testWidgets('iOS lets startup continue when it cannot ask for permission', (
      tester,
    ) async {
      for (final (source, handled) in [
        (FakeLocation(permission: LocationPermission.deniedForever), true),
        (FakeLocation(permission: LocationPermission.whileInUse), true),
        (
          FakeLocation(permission: LocationPermission.denied, enabled: false),
          false,
        ),
        (FakeLocation(permission: LocationPermission.unableToDetermine), false),
        (_Broken(), false),
      ]) {
        final settings = SettingsStore.inMemory();
        final offers = await launch(
          tester,
          map: FakeMap(),
          settings: settings,
          source: source,
        );
        expect(find.byType(CupertinoDialogAction), findsNothing);
        expect(source.asked, 0);
        expect(await settings.get(locationOffered), handled);
        await offers.answered();
      }
    }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

    testWidgets(
      'Yes asks for permission and goes to you, and is never offered again',
      (tester) async {
        final settings = SettingsStore.inMemory();
        final source = FakeLocation(
          permission: LocationPermission.denied,
          granted: LocationPermission.whileInUse,
          now: seattle,
        );
        final map = FakeMap();
        await launch(tester, map: map, settings: settings, source: source);
        await tester.tap(find.text('Yes'));
        await tester.pumpAndSettle();
        expect(source.asked, 1);
        expect(map.flownTo, (
          lng: seattle.lng,
          lat: seattle.lat,
          zoom: locationZoom,
        ));

        source.permission = LocationPermission.denied;
        await launch(tester, map: map, settings: settings, source: source);
        expect(find.text(title), findsNothing);
      },
    );

    testWidgets('the dot starts when you come back having allowed it', (
      tester,
    ) async {
      final map = FakeMap();
      final settings = SettingsStore.inMemory();
      final source = FakeLocation(permission: LocationPermission.denied);
      await settings.set(locationOffered, true);
      await launch(tester, map: map, settings: settings, source: source);
      expect(source.listening, 0);

      // Directions asked, or the system's settings did: the app resumes after either.
      source.permission = LocationPermission.whileInUse;
      tester.binding
        ..handleAppLifecycleStateChanged(AppLifecycleState.inactive)
        ..handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      expect(source.listening, 1);
    });

    testWidgets("isn't offered if you've already allowed it", (tester) async {
      final settings = SettingsStore.inMemory();
      await launch(
        tester,
        map: FakeMap(),
        settings: settings,
        source: FakeLocation(now: seattle),
      );
      expect(find.text(title), findsNothing);
      expect(await settings.get(locationOffered), isTrue);
    });

    testWidgets('dismissing it leaves it for next time', (tester) async {
      final settings = SettingsStore.inMemory();
      final source = FakeLocation(permission: LocationPermission.denied);
      await launch(tester, map: FakeMap(), settings: settings, source: source);
      await tester.tapAt(const Offset(5, 5));
      await tester.pumpAndSettle();
      expect(find.text(title), findsNothing);
      expect(await settings.get(locationOffered), isFalse);

      await launch(tester, map: FakeMap(), settings: settings, source: source);
      expect(find.text(title), findsOneWidget);
    });

    testWidgets(
      'waits for the map to finish drawing, so the map shows behind it',
      (tester) async {
        final map = _SlowMap();
        await launch(
          tester,
          map: map,
          settings: SettingsStore.inMemory(),
          source: FakeLocation(permission: LocationPermission.denied),
        );
        expect(find.text(title), findsNothing);
        map.drawn.complete();
        await tester.pumpAndSettle();
        expect(find.text(title), findsOneWidget);
      },
    );

    for (final answer in ['No', 'Yes']) {
      for (final before in [false, true]) {
        testWidgets(
          'manual $answer ${before ? "before" : "after"} drawing prevents a second offer',
          (tester) async {
            final map = _SlowMap();
            final source = FakeLocation(permission: LocationPermission.denied);
            final settings = SettingsStore.inMemory();
            final startup = await launch(
              tester,
              map: map,
              settings: settings,
              source: source,
            );
            await tester.tap(find.byTooltip('My location'));
            await tester.pumpAndSettle();
            expect(find.text(title), findsOneWidget);
            if (!before) {
              map.drawn.complete();
              await tester.pumpAndSettle();
            }
            await tester.tap(find.text(answer));
            await tester.pumpAndSettle();
            if (before) {
              map.drawn.complete();
              await tester.pumpAndSettle();
            }
            expect(find.text(title), findsNothing);
            expect(source.asked, answer == 'Yes' ? 1 : 0);
            expect(await settings.get(locationOffered), isTrue);
            await startup.answered();
          },
        );
      }
    }

    testWidgets("doesn't wait forever for a map that never finishes", (
      tester,
    ) async {
      await launch(
        tester,
        map: _SlowMap(),
        settings: SettingsStore.inMemory(),
        source: FakeLocation(permission: LocationPermission.denied),
      );
      expect(find.text(title), findsNothing);
      await tester.pump(const Duration(seconds: 11));
      await tester.pumpAndSettle();
      expect(find.text(title), findsOneWidget);
    });

    testWidgets("isn't offered without a location service", (tester) async {
      final settings = SettingsStore.inMemory();
      await launch(
        tester,
        map: FakeMap(),
        settings: settings,
        source: _Broken(),
      );
      expect(find.text(title), findsNothing);
    });
  });

  group('following', () {
    test('a pending permission check cannot restart fixes after hiding or disposal', () async {
      final source = FakeLocation();
      final tracker = LocationTracker(FakeMap(), source: source);
      final start = tracker.startIfAllowed();
      tracker.dispose();
      await start;
      expect(source.positionsController.hasListener, isFalse);
    });

    test('starts at once if you allowed it before, without asking', () async {
      final map = FakeMap();
      final source = FakeLocation();
      await LocationTracker(map, source: source).startIfAllowed();
      expect(source.asked, 0);
      source.positionsController.add(seattle);
      expect(map.geoJson[locationSource], locationGeoJson(seattle));
      expect(map.flownTo, isNull, reason: 'only the button moves the map');
    });

    test("doesn't start or ask if you haven't allowed it", () async {
      final source = FakeLocation(permission: LocationPermission.denied);
      await LocationTracker(FakeMap(), source: source).startIfAllowed();
      expect(source.asked, 0);
      expect(source.listening, 0);
    });
  });

  testWidgets('the dot stays while the trip is acquiring, hides once the chevron shows, and '
      'comes back when the screen closes', (tester) async {
    final map = FakeMap();
    final source = FakeLocation();
    final screen = NavigationScreen();
    final fixes = FakeNavigationLocation();
    final trip = fakeNavigationController(location: fixes);
    final settings = SettingsStore.inMemory();
    await settings.set(locationOffered, true);
    await tester.pumpWidget(
      MapScope(
        controller: map,
        overlays: MapOverlays(),
        drawing: MapDrawing(),
        child: StoreScope(
          store: Store.withoutDatabase(
            places: FakePlaceStore(),
            saved: FakeSavedStore(FakePlaceStore()),
            settings: settings,
          ),
          child: NavigationScope(
            controller: trip,
            screen: screen,
            child: MaterialApp(
              home: Scaffold(body: MyLocationButton(source: source)),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    source.positionsController.add(seattle);
    expect(map.geoJson[locationSource], locationGeoJson(seattle));

    // Started, with no fix good enough yet: no chevron, so the dot stays.
    trip.start(
      route: fakeRoute([
        [1.52, 42.50],
        [1.53, 42.51],
      ]),
      mode: TravelMode.driving,
      wheelchair: false,
    );
    final hide = screen.show();
    await tester.pump();
    expect(trip.state, NavigationState.acquiring);
    expect(map.geoJson[locationSource], locationGeoJson(seattle));

    // The trip starts from a fix: the chevron shows where you are, and the dot hides.
    fixes.send(fakeFix(42.5, 1.52));
    await tester.pump();
    expect(trip.state, NavigationState.onRoute);
    expect(map.geoJson[locationSource], locationGeoJson(null));
    // Where you are still comes in, unshown.
    const moved = Fix(lng: -122.34, lat: 47.61, accuracy: 10);
    source.positionsController.add(moved);
    expect(map.geoJson[locationSource], locationGeoJson(null));

    hide();
    expect(map.geoJson[locationSource], locationGeoJson(moved));
  });
}

/// A location service that isn't there, as on a platform without one.
class _Broken extends FakeLocation {
  @override
  Future<bool> serviceEnabled() =>
      Future.error(UnsupportedError('no location service'));

  @override
  Future<LocationPermission> checkPermission() =>
      Future.error(UnsupportedError('no location service'));
}

/// A map that finishes drawing when the test says.
class _SlowMap extends FakeMap {
  final drawn = Completer<void>();

  @override
  Future<void> get firstComplete => drawn.future;
}
