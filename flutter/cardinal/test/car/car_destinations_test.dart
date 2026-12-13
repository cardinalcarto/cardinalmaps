import 'dart:async';

import 'package:cardinal/car/car_destinations.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/l10n/app_localizations.dart';
import 'package:cardinal/map/location.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/store/store.dart';
import 'package:fake_async/fake_async.dart';
import 'package:flutter/material.dart' show Locale;
import 'package:flutter_test/flutter_test.dart';
import 'package:geolocator/geolocator.dart';
import 'package:routing/routing.dart';

import '../fakes/fake_location.dart';
import '../fakes/fake_navigation.dart';
import '../fakes/fake_place_store.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_saved_store.dart';

final words = lookupAppLocalizations(const Locale('en'));

Place place(String id, {String? name, double lng = 1.5}) => Place(
  id: id,
  kind: 'poi',
  name: name ?? 'Place $id',
  center: LngLat(lng, 42.5),
);

class Harness {
  Harness() {
    controller = fakeNavigationController(
      routes: routes,
      location: navigationFixes,
    );
    destinations = CarDestinations(
      controller: controller,
      saved: saved,
      recents: recents,
      routes: routes,
      location: location,
      words: () => words,
    );
  }

  final places = FakePlaceStore();
  late final saved = FakeSavedStore(places);
  final settings = SettingsStore.inMemory();
  late final recents = RecentSearchStore.inMemory(settings);
  final routes = FakeRoutes();
  final location = FakeLocation(
    now: const Fix(lng: 1.52, lat: 42.5, accuracy: 5),
  );
  final navigationFixes = FakeNavigationLocation();
  late final NavigationController controller;
  late final CarDestinations destinations;
  final sent = <(String, Object?)>[];

  List<Object?> of(String method) => [
    for (final (name, arguments) in sent)
      if (name == method) arguments,
  ];

  /// The places of [kind] last sent: `saved` or `recent`.
  List<Map<Object?, Object?>> offered(String kind) {
    final places = (of('places').last! as Map)[kind];
    return [
      for (final p in (places is Map ? places['places'] : places) as List)
        p as Map<Object?, Object?>,
    ];
  }

  Future<void> save(Place p) async {
    await places.put(p);
    await saved.savePlace(p.id);
  }

  void start() => destinations.start((method, arguments) {
    sent.add((method, arguments));
  });
}

void run(void Function(FakeAsync async, Harness h) body) {
  FakeAsync().run((async) {
    final h = Harness();
    body(async, h);
    h.destinations.stop();
    unawaited(h.controller.end());
    async.flushMicrotasks();
    async.flushTimers();
  });
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  /// What [carSavedPlaces] shows, by entry IDs and list names.
  Object shape(CarSavedList shown) => {
    if (shown.pinned.isNotEmpty)
      'pinned': [for (final p in shown.pinned) p.entryId],
    'places': [for (final p in shown.places) p.entryId],
    for (final child in shown.lists) child.list!.name: shape(child),
  };

  test('saved places keep their lists, the pinned ones first at the top', () {
    final a = place('a'), b = place('b'), c = place('c');
    final tree = SavedTree(
      lists: const [
        SavedList(id: 1, parent: null, name: 'Food'),
        SavedList(id: 2, parent: null, name: 'Empty'),
      ],
      places: [
        SavedPlace(entryId: 1, place: a, parent: 1),
        SavedPlace(entryId: 5, place: a, parent: 1),
        SavedPlace(entryId: 2, place: b, parent: null),
        SavedPlace(entryId: 3, place: c, parent: null, pinned: true),
        SavedPlace(entryId: 4, place: a, parent: null),
      ],
    );
    // Each place once in a list; the pinned one isn't again among the top's places;
    // the empty list isn't shown.
    expect(shape(carSavedPlaces(tree)), {
      'pinned': [3],
      'places': [2, 4],
      'Food': {
        'places': [1],
      },
    });
  });

  test('a pinned place in a list is sent in both, under an ID for each', () {
    run((async, h) {
      unawaited(() async {
        final food = await h.saved.createList('Food');
        await h.places.put(place('s1', name: 'Saved one'));
        await h.saved.setLocations('s1', {food});
        final copy = (await h.saved.watch().first).allPlaces.single;
        await h.saved.setPinned([copy.entryId], true);
      }());
      async.flushMicrotasks();
      h.start();
      async.flushMicrotasks();
      final saved = (h.of('places').last! as Map)['saved'] as Map;
      final pinned = ((saved['pinned'] as List).single as Map)['id'];
      final food = (saved['lists'] as List).single as Map;
      final inFood = ((food['places'] as List).single as Map)['id'];
      expect(pinned, isNot(inFood));
      // Both can be driven to.
      unawaited(h.destinations.go(inFood));
      async.flushMicrotasks();
      expect(h.routes.asked, hasLength(1));
      h.routes.asked.single.answer.complete([]);
      async.flushMicrotasks();
      unawaited(h.destinations.go(pinned));
      async.flushMicrotasks();
      expect(h.routes.asked, hasLength(2));
      expect(h.routes.asked.last.to, h.routes.asked.first.to);
    });
  });

  test('lists deeper than the car shows are opened in the deepest', () {
    final tree = SavedTree(
      lists: const [
        SavedList(id: 1, parent: null, name: 'Trips'),
        SavedList(id: 2, parent: 1, name: 'Spain'),
        SavedList(id: 3, parent: 2, name: 'Madrid'),
        SavedList(id: 4, parent: 3, name: 'Museums'),
      ],
      places: [
        SavedPlace(entryId: 1, place: place('a'), parent: 4),
        SavedPlace(entryId: 2, place: place('b'), parent: 3),
        SavedPlace(entryId: 3, place: place('c'), parent: 2),
      ],
    );
    expect(shape(carSavedPlaces(tree)), {
      'places': <int>[],
      'Trips': {
        'places': <int>[],
        'Spain': {
          'places': [1, 2, 3],
        },
      },
    });
  });

  test('sends the saved places and the recent searches, as they change', () {
    run((async, h) {
      unawaited(h.save(place('s1', name: 'Saved one')));
      unawaited(h.recents.record(place('r1', name: 'Recent one')));
      async.flushMicrotasks();
      h.start();
      async.flushMicrotasks();
      final places = h.of('places').last! as Map;
      expect(places['title'], words.carDestinations);
      expect(places['pinnedTitle'], words.carPinned);
      expect(places['recentTitle'], words.carRecentSearches);
      expect((places['saved'] as Map)['title'], words.carSavedPlaces);
      expect(h.offered('saved').single, {
        'id': startsWith('saved/'),
        'name': 'Saved one',
      });
      expect(h.offered('recent').single, {
        'id': 'recent/r1',
        'name': 'Recent one',
      });

      unawaited(h.recents.record(place('r2', name: 'Recent two')));
      async.flushMicrotasks();
      expect(h.offered('recent').map((p) => p['name']), [
        'Recent two',
        'Recent one',
      ]);
    });
  });

  test("a saved place in a list is sent in it, and can be driven to", () {
    run((async, h) {
      unawaited(() async {
        final food = await h.saved.createList('Food');
        await h.places.put(place('s1', name: 'Saved one', lng: 1.6));
        await h.saved.setLocations('s1', {food});
      }());
      async.flushMicrotasks();
      h.start();
      async.flushMicrotasks();
      final saved = (h.of('places').last! as Map)['saved'] as Map;
      expect(saved['places'], isEmpty);
      final food = (saved['lists'] as List).single as Map;
      expect(food['id'], startsWith('list/'));
      expect(food['name'], 'Food');
      expect(food['lists'], isEmpty);
      final chosen = ((food['places'] as List).single as Map)['id'];
      unawaited(h.destinations.go(chosen));
      async.flushMicrotasks();
      expect(h.routes.asked.single.to, const LngLat(1.6, 42.5));
    });
  });

  test('nothing is sent once stopped', () {
    run((async, h) {
      h.start();
      async.flushMicrotasks();
      h.destinations.stop();
      h.sent.clear();
      unawaited(h.recents.record(place('r1')));
      async.flushMicrotasks();
      expect(h.sent, isEmpty);
    });
  });

  test('a place chosen is driven to from where you are, by its best route', () {
    run((async, h) {
      unawaited(h.save(place('s1', name: 'Saved one', lng: 1.6)));
      async.flushMicrotasks();
      h.start();
      async.flushMicrotasks();
      unawaited(h.destinations.go(h.offered('saved').single['id']));
      async.flushMicrotasks();
      final asked = h.routes.asked.single;
      expect(asked.mode, TravelMode.driving);
      expect(asked.wheelchair, isFalse);
      expect(asked.from, const LngLat(1.52, 42.5));
      expect(asked.to, const LngLat(1.6, 42.5));

      final best = fakeRoute([
        [1.52, 42.5],
        [1.6, 42.5],
      ]);
      final other = fakeRoute([
        [1.52, 42.5],
        [1.6, 42.6],
      ]);
      asked.answer.complete([best, other]);
      async.flushMicrotasks();
      expect(h.controller.state, NavigationState.acquiring);
      expect(h.controller.route, same(best));
      expect(h.controller.mode, TravelMode.driving);
      expect(h.controller.destinationName, 'Saved one');
      expect(h.of('directions'), isEmpty);
    });
  });

  test('says why when your location can\'t be had, as a trip does', () {
    for (final (setUp, status) in [
      (
        (FakeLocation l) => l.permission = LocationPermission.denied,
        words.navigationLocationDenied,
      ),
      ((FakeLocation l) => l.enabled = false, words.navigationLocationOff),
      ((FakeLocation l) => l.now = null, words.navigationLocationFailed),
    ]) {
      run((async, h) {
        unawaited(h.recents.record(place('r1')));
        h.start();
        async.flushMicrotasks();
        setUp(h.location);
        unawaited(h.destinations.go('recent/r1'));
        async.flushMicrotasks();
        expect(h.location.asked, 0, reason: 'a car never asks for permission');
        expect(h.routes.asked, isEmpty);
        expect(h.controller.state, NavigationState.idle);
        expect(h.of('directions'), [
          {'status': status},
        ]);
      });
    }
  });

  test('says why when there is no route', () {
    for (final (answer, status) in [
      (
        () => Future<List<DirectionsRoute>>.value([]),
        words.navigationRerouteNoRoute,
      ),
      (
        () => Future<List<DirectionsRoute>>.error(const NoOfflineArea()),
        words.navigationRerouteNoOfflineArea,
      ),
      (
        () => Future<List<DirectionsRoute>>.error(const OutsideOfflineArea()),
        words.navigationRerouteOutsideArea,
      ),
      (
        () => Future<List<DirectionsRoute>>.error(StateError('router')),
        words.carDirectionsFailed,
      ),
    ]) {
      run((async, h) {
        unawaited(h.recents.record(place('r1')));
        h.start();
        async.flushMicrotasks();
        unawaited(h.destinations.go('recent/r1'));
        async.flushMicrotasks();
        h.routes.asked.single.answer.complete(answer());
        async.flushMicrotasks();
        expect(h.controller.state, NavigationState.idle);
        expect(h.of('directions'), [
          {'status': status},
        ]);
      });
    }
  });

  test('what was wrong goes with the next place chosen, and with a trip', () {
    run((async, h) {
      unawaited(h.recents.record(place('r1')));
      h.start();
      async.flushMicrotasks();
      unawaited(h.destinations.go('recent/r1'));
      async.flushMicrotasks();
      h.routes.asked.single.answer.complete([]);
      async.flushMicrotasks();
      unawaited(h.destinations.go('recent/r1'));
      async.flushMicrotasks();
      expect(h.of('directions'), [
        {'status': words.navigationRerouteNoRoute},
        null,
      ]);

      h.routes.asked.last.answer.complete([]);
      async.flushMicrotasks();
      h.controller.start(
        route: fakeRoute([
          [1.52, 42.5],
          [1.6, 42.5],
        ]),
        mode: TravelMode.driving,
        wheelchair: false,
      );
      async.flushMicrotasks();
      expect(h.of('directions').last, isNull);
      expect(h.of('directions'), hasLength(4));
    });
  });

  test('directions that come after the car went start no trip', () {
    run((async, h) {
      unawaited(h.recents.record(place('r1')));
      h.start();
      async.flushMicrotasks();
      unawaited(h.destinations.go('recent/r1'));
      async.flushMicrotasks();
      final asked = h.routes.asked.single;
      h.destinations.stop();
      expect(asked.abort, completes);
      asked.answer.complete([
        fakeRoute([
          [1.52, 42.5],
          [1.6, 42.5],
        ]),
      ]);
      async.flushMicrotasks();
      expect(h.controller.state, NavigationState.idle);
    });
  });

  test(
    'nothing is asked while a trip is under way, or for a place not offered',
    () {
      run((async, h) {
        unawaited(h.recents.record(place('r1')));
        h.start();
        async.flushMicrotasks();
        unawaited(h.destinations.go('recent/elsewhere'));
        async.flushMicrotasks();
        expect(h.routes.asked, isEmpty);
        // The car is waiting to hear: it's told the place can't be got to.
        expect(h.of('directions'), [
          {'status': words.carDirectionsFailed},
        ]);

        h.controller.start(
          route: fakeRoute([
            [1.52, 42.5],
            [1.6, 42.5],
          ]),
          mode: TravelMode.driving,
          wheelchair: false,
        );
        unawaited(h.destinations.go('recent/r1'));
        async.flushMicrotasks();
        expect(h.routes.asked, isEmpty);
      });
    },
  );
}
