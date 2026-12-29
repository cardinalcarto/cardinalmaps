import 'dart:async';

import 'package:cardinal/navigation/location_activity.dart';
import 'package:cardinal/car/car_destinations.dart';
import 'package:cardinal/car/car_link.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/go/go_controller.dart' show arrivedTimeout;
import 'package:cardinal/l10n/app_localizations.dart';
import 'package:cardinal/map/location.dart' show Fix;
import 'package:cardinal/map/viewport.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/store/store.dart';
import 'package:fake_async/fake_async.dart';
import 'package:flutter/material.dart'
    show AppLifecycleState, Locale, ValueNotifier;
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart';

import '../fakes/fake_location.dart';
import '../fakes/fake_navigation.dart';
import '../fakes/fake_place_store.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_saved_store.dart';

/// Writes down what the car is sent, and says what the test has the car say.
class FakeCarChannel implements CarChannel {
  /// Whether a car was connected before the phone's engine asked.
  Object connected = false;
  final confirmation = Completer<bool>();
  final selection = Completer<int?>();
  final sent = <(String, Object?)>[];
  void Function(String method, Object? arguments)? call;

  @override
  Future<T?> invoke<T>(String method, [Object? arguments]) async {
    if (method == 'hello') return connected as T;
    sent.add((method, arguments));
    if (method == 'confirmDirections') return await confirmation.future as T;
    if (method == 'chooseDestination') return await selection.future as T?;
    return null;
  }

  @override
  set onCall(void Function(String method, Object? arguments)? onCall) =>
      call = onCall;

  /// What was sent as [method], in order.
  List<Object?> of(String method) => [
    for (final (name, arguments) in sent)
      if (name == method) arguments,
  ];
}

final words = lookupAppLocalizations(const Locale('en'));

class Harness {
  Harness({
    Object connected = false,
    bool freeDrive = false,
    bool freeDriveInBackground = false,
    bool endTripCarLeaves = false,
    bool android = false,
  }) {
    channel.connected = connected;
    link = CarLink(
      controller: controller,
      freeDrive: freeDrive,
      freeDriveInBackground: freeDriveInBackground,
      endTripCarLeaves: endTripCarLeaves,
      unattendedArrivalTimeout: android ? arrivedTimeout : null,
      phoneShown: android ? null : () => phoneShown,
      destinations: CarDestinations(
        controller: controller,
        saved: FakeSavedStore(FakePlaceStore()),
        recents: recents,
        routes: routes,
        location: origin,
        words: () => words,
        search: (query, focus, abort) async {
          searches.add((query, focus));
          return matches;
        },
        onTripStarted: () => started++,
      ),
      settings: SettingsStore.inMemory(),
      tiles: () async =>
          (tileJson: 'https://tiles.example/planet.json', basemap: null),
      view: () async =>
          const MapViewport(lng: 1.5, lat: 42.5, zoom: 17, bearing: 30),
      offlineMode: offlineMode,
      tileChanges: tileChanges,
      channel: channel,
      words: () => words,
    )..start();
  }

  final channel = FakeCarChannel();
  final origin = FakeLocation(
    now: const Fix(lng: 1.52, lat: 42.5, accuracy: 5),
  );
  final searches = <(String, LngLat)>[];
  final matches = <Place>[];
  int started = 0;
  bool phoneShown = false;
  final offlineMode = OfflineMode.fixed(false);
  final tileChanges = ValueNotifier<int>(0);
  final location = FakeNavigationLocation();
  final simulated = FakeNavigationLocation();
  final sessions = FakeSessions();
  final matcher = FakeRoadMatcher();
  final routes = FakeRoutes();
  final speaker = FakeSpeaker();
  final recents = RecentSearchStore.inMemory(SettingsStore.inMemory());
  late final NavigationController controller = fakeNavigationController(
    simulate: (route) {
      expect(route, same(this.route.navigable));
      return simulated;
    },
    location: location,
    sessions: sessions,
    matcher: matcher,
    routes: routes,
    speaker: speaker,
  );
  late final CarLink link;

  final route = fakeRoute([
    [1.52, 42.50],
    [1.53, 42.51],
  ]);

  void start(FakeAsync async) {
    controller.start(route: route, mode: TravelMode.driving, wheelchair: false);
    async.flushMicrotasks();
  }

  /// A fix that puts you [toManeuver] meters from a turn.
  void fix(FakeAsync async, double toManeuver) {
    final update = fakeUpdate(
      snapped: fakeFix(42.505, 1.525),
      visual: fakeVisual(fakeContent('Turn right', type: ManeuverType.turn)),
      toManeuver: toManeuver,
    );
    if (sessions.sessions.isEmpty) {
      sessions.start = update;
    } else {
      sessions.last.next = update;
    }
    location.send(fakeFix(42.5, 1.52));
    async.flushMicrotasks();
  }

  void arrive(FakeAsync async) {
    fix(async, 10);
    sessions.last.next = fakeUpdate(status: TripStatus.complete);
    location.send(fakeFix(42.51, 1.53));
    async.flushMicrotasks();
    expect(controller.state, NavigationState.arrived);
  }

  void car(FakeAsync async, String method, [Object? arguments]) {
    channel.call!(method, arguments);
    async.flushMicrotasks();
  }
}

void run(
  void Function(FakeAsync async, Harness h) body, {
  Object connected = false,
  bool freeDrive = false,
  bool freeDriveInBackground = false,
  bool endTripCarLeaves = false,
  bool android = false,
}) {
  FakeAsync().run((async) {
    final h = Harness(
      connected: connected,
      android: android,
      freeDrive: freeDrive,
      freeDriveInBackground: freeDriveInBackground,
      endTripCarLeaves: endTripCarLeaves,
    );
    async.flushMicrotasks();
    body(async, h);
    unawaited(h.controller.end());
    h.link.dispose();
    async.flushMicrotasks();
    async.flushTimers();
  });
}

void main() {
  test('a cold Android Auto test drive ends with its session', () {
    run((async, h) {
      h.start(async);
      expect(h.controller.testDrive, isTrue);
      expect(h.location.listening, isFalse);
      expect(h.simulated.activities, [LocationActivity.driving]);
      expect(
        (h.channel.of('trip').last as Map)['end'],
        words.navigationEndTestDrive,
      );
      h.simulated.send(fakeFix(42.5, 1.52));
      async.flushMicrotasks();
      expect(h.sessions.sessions, hasLength(1));
      h.car(async, 'disconnected');
      expect(h.controller.state, NavigationState.idle);
      expect(h.simulated.listening, isFalse);
      h.car(async, 'connected', {'visible': true});
      h.start(async);
      expect(h.controller.testDrive, isFalse);
      expect(h.location.listening, isTrue);
    }, connected: {'visible': true, 'autoDrive': true});
  });

  test('auto drive affects the next drive, never an existing trip', () {
    run((async, h) {
      h.start(async);
      h.car(async, 'autoDrive');
      expect(h.controller.testDrive, isFalse);
      expect(h.location.listening, isTrue);
      h.car(async, 'end');
      h.start(async);
      expect(h.controller.testDrive, isTrue);
      expect(h.simulated.listening, isTrue);
      h.car(async, 'end');
      h.controller.start(
        route: h.route,
        mode: TravelMode.walking,
        wheelchair: false,
      );
      async.flushMicrotasks();
      expect(h.controller.testDrive, isFalse);
      expect(h.location.listening, isTrue);
    }, connected: true);
  });

  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'a cold navigation intent drives from here without searching a point',
    () {
      run((async, h) {
        final asked = h.routes.asked.single;
        expect(asked.from, const LngLat(1.52, 42.5));
        expect(asked.to, const LngLat(1.53, 42.51));
        expect(h.searches, isEmpty);
        expect(h.channel.of('chooseDestination'), isEmpty);
        asked.answer.complete([h.route]);
        async.flushMicrotasks();
        expect(h.controller.state, NavigationState.acquiring);
        expect(h.started, 1);
      }, connected: {'visible': true, 'navigate': 'geo:42.51,1.53'});
    },
  );

  test('a warm Assistant request offers matches and routes the chosen one', () {
    run((async, h) {
      h.matches.addAll([
        pointPlace(const LngLat(1.55, 42.53), name: 'Market'),
        pointPlace(const LngLat(1.53, 42.51), name: 'Market Square'),
      ]);
      h.car(async, 'navigate', 'geo:42.5,1.52?q=Public+market');
      expect(h.searches, [('Public market', const LngLat(1.52, 42.5))]);
      final choices = h.channel.of('chooseDestination').single as Map;
      expect(choices['title'], words.carDestinations);
      expect((choices['places'] as List).last['name'], 'Market Square');
      expect(h.routes.asked, isEmpty);
      h.origin.now = const Fix(lng: 1.522, lat: 42.505, accuracy: 5);
      h.channel.selection.complete(1);
      async.flushMicrotasks();
      final asked = h.routes.asked.single;
      expect(asked.from, const LngLat(1.522, 42.505));
      expect(asked.to, const LngLat(1.53, 42.51));
      asked.answer.complete([h.route]);
      async.flushMicrotasks();
      expect(h.controller.destinationName, 'Market Square');
    }, connected: true);
  });

  for (final result in ['back', 'failure', 'success', 'host stop']) {
    test('replacing a destination during guidance with $result', () {
      run((async, h) {
        h.start(async);
        final original = h.controller.tripId;
        h.car(async, 'navigate', 'geo:0,0?q=42.51,1.53(Library)');
        final choices = h.channel.of('chooseDestination').single as Map;
        expect(choices['title'], words.carReplaceDestination);
        expect(h.routes.asked, isEmpty);
        expect(h.controller.tripId, original);
        h.channel.selection.complete(result == 'back' ? null : 0);
        async.flushMicrotasks();
        if (result != 'back') {
          expect(h.controller.tripId, original);
          final asked = h.routes.asked.single;
          if (result == 'host stop') {
            h.car(async, 'end');
            expect(asked.abort, completes);
          }
          asked.answer.complete(result == 'failure' ? [] : [h.route]);
          async.flushMicrotasks();
        }
        if (result == 'host stop') {
          expect(h.controller.state, NavigationState.idle);
        } else if (result == 'success') {
          expect(h.controller.tripId, isNot(original));
          expect(h.controller.destinationName, 'Library');
        } else {
          expect(h.controller.tripId, original);
          expect(h.controller.state, NavigationState.acquiring);
        }
      }, connected: true);
    });
  }

  test('a newer request and disconnect both cancel outstanding directions', () {
    run((async, h) {
      h.car(async, 'navigate', 'geo:42.51,1.53');
      final previous = h.routes.asked.single;
      h.car(async, 'navigate', 'geo:42.53,1.55');
      final next = h.routes.asked.last;
      expect(previous.abort, completes);
      previous.answer.complete([h.route]);
      async.flushMicrotasks();
      expect(h.controller.state, NavigationState.idle);
      h.car(async, 'disconnected');
      expect(next.abort, completes);
      next.answer.complete([h.route]);
      async.flushMicrotasks();
      expect(h.controller.state, NavigationState.idle);
      expect(h.started, 0);
    }, connected: true);
  });

  test('unsupported or unresolvable requests explain why without driving', () {
    run((async, h) {
      h.car(async, 'navigate', 'geo:0,0?q=Park&mode=w');
      expect(
        (h.channel.of('directions').last as Map)['status'],
        words.carUnsupportedDirections,
      );
      h.car(async, 'navigate', 'geo:0,0?q=Unknown');
      expect(
        (h.channel.of('directions').last as Map)['status'],
        words.carDestinationNotFound,
      );
      expect(h.routes.asked, isEmpty);
    }, connected: true);
  });

  test('a route that takes too long is cancelled and cannot start later', () {
    run((async, h) {
      h.car(async, 'navigate', 'geo:42.51,1.53');
      final asked = h.routes.asked.single;
      async.elapse(const Duration(seconds: 10));
      expect(asked.abort, completes);
      expect(
        (h.channel.of('directions').last as Map)['status'],
        words.carDirectionsFailed,
      );
      asked.answer.complete([h.route]);
      async.flushMicrotasks();
      expect(h.controller.state, NavigationState.idle);
    }, connected: true);
  });

  test('nothing is sent with no car connected', () {
    run((async, h) {
      h.start(async);
      h.fix(async, 240);
      expect(h.channel.sent, isEmpty);
    });
  });

  test('a car that connects is sent the map, the route and the trip', () {
    run((async, h) {
      h.start(async);
      h.fix(async, 240);
      h.car(async, 'connected');
      expect(h.channel.of('map').single, {
        'tileJson': 'https://tiles.example/planet.json',
        'basemap': null,
        // Where the phone's map looks, north up and no closer than a town.
        'view': const MapViewport(lng: 1.5, lat: 42.5, zoom: 14).arg,
        'userAgent': 'Cardinal/0.2.0+2',
        'offline': false,
      });
      final route = h.channel.of('route').single! as Map;
      expect(route['line'], [1.52, 42.50, 1.53, 42.51]);
      final trip = h.channel.of('trip').single! as Map;
      expect(trip['route'], route['id']);
      expect(trip['instruction'], 'Turn right');
    });
  });

  test('a connected car gets fresh map settings after a release change', () {
    run((async, h) {
      h.car(async, 'connected');
      h.tileChanges.value++;
      async.flushMicrotasks();
      expect(h.channel.of('map'), hasLength(2));
      h.car(async, 'disconnected');
      h.tileChanges.value++;
      async.flushMicrotasks();
      expect(h.channel.of('map'), hasLength(2));
    });
  });

  test('the car is sent the map again when offline mode changes', () {
    run((async, h) {
      h.car(async, 'connected');
      expect(h.channel.of('map'), hasLength(1));
      h.offlineMode.set(true);
      async.flushMicrotasks();
      final maps = h.channel.of('map');
      expect(maps, hasLength(2));
      expect((maps.last! as Map)['offline'], isTrue);
      // Not again for nothing new.
      h.offlineMode.set(true);
      async.flushMicrotasks();
      expect(h.channel.of('map'), hasLength(2));
    });
  });

  test('a car connected before the app started is sent them as it starts', () {
    run(connected: true, (async, h) {
      expect(h.channel.of('map'), hasLength(1));
      // No trip yet.
      expect(h.channel.of('trip'), [null]);
      expect(h.channel.of('route'), isEmpty);
    });
  });

  test('the trip is sent again only when what it says changes', () {
    run((async, h) {
      h.car(async, 'connected');
      h.start(async);
      h.fix(async, 240);
      final sent = h.channel.of('trip').length;
      // The same place and the same rounded distances.
      h.fix(async, 240);
      expect(h.channel.of('trip'), hasLength(sent));
      h.fix(async, 90);
      expect(h.channel.of('trip'), hasLength(sent + 1));
      // One route, sent once.
      expect(h.channel.of('route'), hasLength(1));
    });
  });

  test('the car is told the trip ended, and the next sends its route', () {
    run((async, h) {
      h.car(async, 'connected');
      h.start(async);
      h.fix(async, 240);
      unawaited(h.controller.end());
      async.flushMicrotasks();
      expect(h.channel.of('trip').last, isNull);
      h.start(async);
      expect(h.channel.of('route'), hasLength(2));
    });
  });

  test('nothing more is sent once the car is gone', () {
    run((async, h) {
      h.car(async, 'connected');
      h.car(async, 'disconnected');
      final sent = h.channel.sent.length;
      h.start(async);
      h.fix(async, 240);
      expect(h.channel.sent, hasLength(sent));
    });
  });

  test("the car's End ends the trip", () {
    run((async, h) {
      h.car(async, 'connected');
      h.start(async);
      h.car(async, 'end');
      expect(h.controller.state, NavigationState.idle);
    });
  });

  test(
    'CarPlay cancellation with the phone locked stops a reroute immediately',
    () {
      run(
        freeDrive: true,
        freeDriveInBackground: true,
        endTripCarLeaves: true,
        (async, h) {
          h.car(async, 'connected');
          h.start(async);
          h.fix(async, 240);
          final session = h.sessions.last;
          session.next = fakeUpdate(deviation: NavDeviation.offRoute);
          h.location.send(fakeFix(42.5, 1.52));
          async.elapse(offRouteHold);
          expect(h.controller.state, NavigationState.rerouting);
          final stops = h.speaker.stopped;

          // CarPlay sends End directly, without a disconnection or its grace period.
          h.channel.call!('end', null);
          expect(h.controller.state, NavigationState.idle);
          expect(h.speaker.stopped, stops + 1);
          expect(h.channel.of('trip').last, isNull);

          h.routes.rerouted.single.answer.complete(h.route);
          async.flushMicrotasks();
          expect(session.disposed, isTrue);
          expect(session.replaced, isEmpty);
          expect(h.channel.of('trip').last, isNull);
          expect(h.speaker.log.last, '(stop)');
        },
      );
    },
  );

  test("the car's mute button mutes the trip, and the car hears so", () {
    run((async, h) {
      h.car(async, 'connected');
      h.start(async);
      h.car(async, 'setMuted', true);
      expect(h.controller.muted, isTrue);
      expect((h.channel.of('trip').last! as Map)['muted'], isTrue);
    });
  });

  test('with free drive, a car is shown where you are with no trip', () {
    run(freeDrive: true, (async, h) {
      expect(h.location.listening, isFalse);
      h.car(async, 'connected');
      expect(h.location.listening, isTrue);
      expect(h.location.activities, [LocationActivity.driving]);
      h.matcher.answer = const MatchedPosition(
        lat: 42.501,
        lng: 1.521,
        kind: MatchKind.matched,
        heading: 80,
      );
      h.location.send(fakeFix(42.5, 1.52, speed: 12));
      async.flushMicrotasks();
      expect(h.channel.of('here'), [
        null,
        {'lat': 42.501, 'lng': 1.521, 'bearing': 80.0, 'speed': 12.0},
      ]);
      // Even without movement, a new limit or a lost match updates the sign.
      h.matcher.limit = const MatchedSpeedLimit(
        limit: NavSpeedLimit(kind: SpeedLimitKind.limited, kph: 97),
        sign: SpeedLimitSign.mutcd,
        unit: SpeedLimitUnit.milesPerHour,
      );
      h.location.send(fakeFix(42.5, 1.52, speed: 12, timestampMs: 2000));
      async.flushMicrotasks();
      expect((h.channel.of('here').last as Map)['speedLimit'], {
        'sign': 'mutcd',
        'unit': 'milesPerHour',
        'value': 60,
      });
      h.matcher.answer = null;
      h.location.send(fakeFix(42.5, 1.52, speed: 12, timestampMs: 3000));
      async.flushMicrotasks();
      expect(
        (h.channel.of('here').last as Map).containsKey('speedLimit'),
        isFalse,
      );
      // A trip takes its place.
      h.start(async);
      expect(h.channel.of('here').last, isNull);
    });
  });

  test('free drive stops taking fixes as the car goes', () {
    run(freeDrive: true, (async, h) {
      h.car(async, 'connected');
      h.car(async, 'disconnected');
      expect(h.location.listening, isFalse);
      unawaited(h.controller.end());
      async.flushMicrotasks();
      expect(h.location.listening, isFalse);
    });
  });

  test('Android Auto takes free-drive fixes only for the visible map', () {
    run(connected: {'visible': false}, freeDrive: true, (async, h) {
      expect(h.location.listening, isFalse);
      h.car(async, 'visible', true);
      expect(h.location.listening, isTrue);
      h.car(async, 'visible', false);
      expect(h.location.listening, isFalse);
      h.start(async);
      h.fix(async, 150);
      expect(h.location.listening, isTrue);
      expect(h.location.background, isTrue);
      expect(h.channel.of('trip'), isNotEmpty);
      h.car(async, 'visible', true);
      h.arrive(async);
      expect(h.location.listening, isFalse);
      h.car(async, 'end');
      expect(h.location.listening, isTrue);
      expect(h.location.background, isFalse);
      h.car(async, 'disconnected');
      h.car(async, 'visible', true);
      expect(h.location.listening, isFalse);
    });
  });

  test("free drive's fixes are kept with the phone locked only if asked", () {
    run(freeDrive: true, (async, h) {
      h.car(async, 'connected');
      expect(h.location.background, isFalse);
    });
    run(freeDrive: true, freeDriveInBackground: true, (async, h) {
      h.car(async, 'connected');
      expect(h.location.background, isTrue);
      h.car(async, 'disconnected');
      async.flushMicrotasks();
      expect(h.location.background, isFalse);
    });
  });

  test(
    'a trip the car leaves ends, if asked and the phone is not showing it',
    () {
      run(endTripCarLeaves: true, (async, h) {
        h.car(async, 'connected');
        h.start(async);
        h.phoneShown = true;
        h.car(async, 'disconnected');
        async.elapse(CarLink.carGoneGrace);
        expect(h.controller.state, isNot(NavigationState.idle));
        h.car(async, 'connected');
        h.phoneShown = false;
        h.car(async, 'disconnected');
        // Not at once: the car may be back in a moment.
        async.elapse(CarLink.carGoneGrace - const Duration(seconds: 1));
        expect(h.controller.state, isNot(NavigationState.idle));
        async.elapse(const Duration(seconds: 1));
        expect(h.controller.state, NavigationState.idle);
      });
      run((async, h) {
        h.car(async, 'connected');
        h.start(async);
        h.car(async, 'disconnected');
        expect(h.controller.state, isNot(NavigationState.idle));
      });
    },
  );

  test('a trip goes on if the car comes back within the grace', () {
    run(endTripCarLeaves: true, (async, h) {
      h.car(async, 'connected');
      h.start(async);
      h.car(async, 'disconnected');
      async.elapse(const Duration(seconds: 3));
      h.car(async, 'connected');
      async.elapse(CarLink.carGoneGrace * 2);
      expect(h.controller.state, isNot(NavigationState.idle));
    });
  });

  test('a trip goes on if the phone shows it before the grace is up', () {
    run(endTripCarLeaves: true, (async, h) {
      h.car(async, 'connected');
      h.start(async);
      h.car(async, 'disconnected');
      async.elapse(const Duration(seconds: 3));
      h.phoneShown = true;
      async.elapse(CarLink.carGoneGrace);
      expect(h.controller.state, isNot(NavigationState.idle));
    });
  });

  group('Android unattended arrival', () {
    final lifecycle =
        TestWidgetsFlutterBinding.instance.handleAppLifecycleStateChanged;

    void detach() {
      lifecycle(AppLifecycleState.inactive);
      lifecycle(AppLifecycleState.hidden);
      lifecycle(AppLifecycleState.paused);
      lifecycle(AppLifecycleState.detached);
    }

    setUp(() => lifecycle(AppLifecycleState.resumed));
    tearDown(() => lifecycle(AppLifecycleState.resumed));

    test('arrival releases location immediately and the screen times out', () {
      run(android: true, (async, h) {
        h.start(async);
        detach();
        async.elapse(const Duration(hours: 1));
        expect(h.location.background, isTrue);
        h.arrive(async);
        async.elapse(arrivedTimeout - const Duration(seconds: 1));
        expect(h.location.listening, isFalse);
        expect(h.location.background, isFalse);
        expect(h.controller.state, NavigationState.arrived);
        async.elapse(const Duration(seconds: 1));
        expect(h.controller.state, NavigationState.idle);
        expect(h.location.listening, isFalse);
        expect(h.location.background, isFalse);
      });
    });

    test('showing the phone or connecting a car resets the timeout', () {
      run(android: true, (async, h) {
        h.start(async);
        h.arrive(async);
        async.elapse(arrivedTimeout);
        expect(h.controller.state, NavigationState.arrived);
        detach();
        async.elapse(const Duration(minutes: 4));
        lifecycle(AppLifecycleState.resumed);
        async.elapse(arrivedTimeout);
        expect(h.controller.state, NavigationState.arrived);
        detach();
        async.elapse(const Duration(minutes: 4));
        h.car(async, 'connected');
        async.elapse(arrivedTimeout);
        expect(h.controller.state, NavigationState.arrived);
        h.car(async, 'disconnected');
        async.elapse(arrivedTimeout);
        expect(h.controller.state, NavigationState.idle);
      });
    });

    test('the timer cannot end a later trip', () {
      run(android: true, (async, h) {
        h.start(async);
        h.arrive(async);
        detach();
        unawaited(h.controller.end());
        h.start(async);
        async.elapse(arrivedTimeout);
        expect(h.controller.state, NavigationState.acquiring);
      });
    });
  });

  test('without free drive, no fixes are taken for the car', () {
    run((async, h) {
      h.car(async, 'connected');
      expect(h.location.listening, isFalse);
      expect(h.channel.of('here'), isEmpty);
    });
  });

  test("the car is offered places, and what it chooses is driven to", () {
    run((async, h) {
      unawaited(
        h.recents.record(
          const Place(
            id: 'r1',
            kind: 'poi',
            name: 'Recent one',
            center: LngLat(1.6, 42.5),
          ),
        ),
      );
      h.car(async, 'connected');
      final places = h.channel.of('places').last! as Map;
      expect((places['recent'] as List).single, {
        'id': 'recent/r1',
        'name': 'Recent one',
      });
      h.car(async, 'go', 'recent/r1');
      h.routes.asked.single.answer.complete([h.route]);
      async.flushMicrotasks();
      expect(h.controller.state, NavigationState.acquiring);
      expect(h.channel.of('trip').last, isNotNull);
    });
  });

  for (final answer in ['continue', 'cancel', 'disconnect']) {
    test('a long trip chosen in the car waits for confirmation ($answer)', () {
      run((async, h) {
        unawaited(
          h.recents.record(
            const Place(
              id: 'far',
              name: 'Far away',
              kind: 'poi',
              center: LngLat(10, 42.5),
            ),
          ),
        );
        h.car(async, 'connected');
        h.car(async, 'go', 'recent/far');
        expect(h.channel.of('confirmDirections').single, {
          'status': words.longTripMessage,
          'cancel': words.longTripCancel,
          'proceed': words.longTripContinue,
        });
        expect(h.routes.asked, isEmpty);
        if (answer == 'disconnect') h.car(async, 'disconnected');
        h.channel.confirmation.complete(answer != 'cancel');
        async.flushMicrotasks();
        if (answer == 'continue') {
          expect(h.routes.asked.single.mode, TravelMode.driving);
        } else {
          expect(h.routes.asked, isEmpty);
        }
      });
    });
  }

  test('places stop with the car', () {
    run((async, h) {
      h.car(async, 'connected');
      h.car(async, 'disconnected');
      final sent = h.channel.sent.length;
      unawaited(
        h.recents.record(
          const Place(id: 'r1', kind: 'poi', center: LngLat(1.6, 42.5)),
        ),
      );
      async.flushMicrotasks();
      expect(h.channel.sent, hasLength(sent));
    });
  });
}
