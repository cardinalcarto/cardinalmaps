import 'dart:async';

import 'package:cardinal/directions/map_requests.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/geocoder/geocoder.dart' show Viewport;
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geolocator/geolocator.dart' show LocationPermission;
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart' hide Viewport;

import '../fakes/fake_geocoder.dart';
import '../fakes/fake_location.dart';
import '../fakes/fake_place_store.dart';

const _cityHall = 'City Hall, 1 Dr Carlton B Goodlett Pl, San Francisco';

Place _poi(String id, double lng, double lat, {String? name}) =>
    Place(id: id, kind: 'poi', name: name, center: LngLat(lng, lat));

class _PendingGeocoder extends FakeGeocoder {
  final answer = Completer<List<Place>>();

  @override
  Future<List<Place>> search(
    String query, {
    LngLat? focus,
    Viewport? viewport,
    String? lang,
    bool prefix = false,
    bool typos = false,
    int? limit,
    Future<void>? abort,
  }) {
    asked.add(query);
    return answer.future;
  }
}

void main() {
  group('Android navigation intents', () {
    DirectionsRequest? parse(String url) =>
        MapRequest.fromAndroidNavigation(url);

    test('the query is the destination even when the origin is present', () {
      expect(
        parse('geo:1.1,2.2?q=Coffee+%26+Tea&mode=w&intent=navigation'),
        const DirectionsRequest(
          to: RequestedPlace.query('Coffee & Tea'),
          mode: TravelMode.walking,
        ),
      );
      expect(
        MapRequest.fromMessage({
          'type': 'navigate',
          'url': 'geo:42.55,1.51?entry=assistant',
        }),
        const DirectionsRequest(
          to: RequestedPlace.point(LngLat(1.51, 42.55)),
          mode: TravelMode.driving,
        ),
      );
      expect(
        parse('geo:0,0?q=42.55,1.51(Office)&mode=b'),
        const DirectionsRequest(
          to: RequestedPlace.point(LngLat(1.51, 42.55), name: 'Office'),
          mode: TravelMode.cycling,
        ),
      );
      expect(parse('geo:0,0?q=Station&mode=r')?.mode, TravelMode.transit);
    });

    test('bad coordinates and unsupported constraints never start a drive', () {
      for (final uri in [
        'https://example.org/',
        'geo:NaN,1',
        'geo:3,Infinity',
        'geo:90.1,0',
        'geo:0,181',
        'geo:0,0?q=91,1',
        'geo:0,0?q=0,181(Office)',
        'geo:2,3;crs=moon',
        'geo:0,0?q=',
        'geo:0,0?q=A&q=B',
        'geo:0,0?q=%ff',
        'geo:0,0?q=Test%0aTrip',
        'geo:0,0?q=Park&mode=x',
        'geo:0,0?q=Park&avoid=tf',
        'geo:0,0?q=Park&intent=add_a_stop',
      ]) {
        expect(parse(uri), isNull, reason: uri);
      }
    });
  });

  group('geo-navigation URLs', () {
    MapRequest? parse(String url) =>
        MapRequest.fromGeoNavigation(Uri.parse(url));

    test('directions to an address, from a coordinate, by the path', () {
      expect(
        parse(
          'geo-navigation:///directions'
          '?source=37.7749,-122.4194'
          '&destination=${Uri.encodeQueryComponent(_cityHall)}',
        ),
        const DirectionsRequest(
          from: RequestedPlace.point(LngLat(-122.4194, 37.7749)),
          to: RequestedPlace.query(_cityHall),
        ),
      );
    });

    test('directions with the action as the host, and waypoints in order', () {
      expect(
        parse(
          'geo-navigation://directions?destination=Ferry+Building'
          '&waypoint=Coit%20Tower&waypoint=-33.8568,151.2153',
        ),
        const DirectionsRequest(
          to: RequestedPlace.query('Ferry Building'),
          waypoints: [
            RequestedPlace.query('Coit Tower'),
            RequestedPlace.point(LngLat(151.2153, -33.8568)),
          ],
        ),
      );
    });

    test('a coordinate out of range is text to look up', () {
      expect(
        parse('geo-navigation:///directions?destination=91,10'),
        const DirectionsRequest(to: RequestedPlace.query('91,10')),
      );
    });

    test('a place by coordinate, or by address', () {
      expect(
        parse('geo-navigation:///place?coordinate=47.6062,-122.3321'),
        const PlaceRequest(RequestedPlace.point(LngLat(-122.3321, 47.6062))),
      );
      final address = Uri.encodeQueryComponent(_cityHall);
      expect(
        parse('geo-navigation:///place?address=$address'),
        const PlaceRequest(RequestedPlace.query(_cityHall)),
      );
    });

    test('a place by coordinate can carry a name', () {
      expect(
        parse('geo-navigation:///place?coordinate=1.5,2.5&name=Home'),
        const PlaceRequest(
          RequestedPlace.point(LngLat(2.5, 1.5), name: 'Home'),
        ),
      );
    });

    test('nothing to go on, or another scheme, is no request', () {
      expect(parse('geo-navigation:///directions'), isNull);
      expect(parse('geo-navigation:///place?address=%20'), isNull);
      expect(parse('maps:///?daddr=Somewhere'), isNull);
    });
  });

  group('geo: URIs', () {
    MapRequest? parse(String url) => MapRequest.fromGeo(Uri.parse(url));

    test('a point, with an altitude and parameters', () {
      const point = PlaceRequest(
        RequestedPlace.point(LngLat(-122.399677, 37.786971)),
      );
      expect(parse('geo:37.786971,-122.399677'), point);
      expect(parse('geo:37.786971,-122.399677,250;u=35'), point);
      expect(parse('geo:37.786971,-122.399677;crs=wgs84'), point);
    });

    test('another coordinate system is no request', () {
      expect(parse('geo:37.786971,-122.399677;crs=moon-2011'), isNull);
    });

    test("an address to look up, as Android's 0,0 asks", () {
      expect(
        parse('geo:0,0?q=1+Infinite+Loop,+Cupertino,+CA'),
        const PlaceRequest(
          RequestedPlace.query('1 Infinite Loop, Cupertino, CA'),
        ),
      );
    });

    test('a labeled point', () {
      expect(
        parse('geo:0,0?q=47.6205,-122.3493(Space%20Needle)'),
        const PlaceRequest(
          RequestedPlace.point(
            LngLat(-122.3493, 47.6205),
            name: 'Space Needle',
          ),
        ),
      );
    });

    test('a name at a point is the place of that name there', () {
      expect(
        parse('geo:47.6205,-122.3493?q=Space+Needle'),
        const PlaceRequest(
          RequestedPlace.point(
            LngLat(-122.3493, 47.6205),
            name: 'Space Needle',
          ),
        ),
      );
    });

    test('nothing to go on, or another scheme, is no request', () {
      expect(parse('geo:'), isNull);
      expect(parse('geo:abc,def'), isNull);
      expect(parse('geo-navigation:///place?coordinate=1,2'), isNull);
    });

    test('they come from iOS as URLs', () {
      expect(
        MapRequest.fromMessage({'type': 'url', 'url': 'geo:0,0?q=Seattle'}),
        const PlaceRequest(RequestedPlace.query('Seattle')),
      );
    });
  });

  group('messages from iOS', () {
    test("Maps' directions from where you are to a named point", () {
      expect(
        MapRequest.fromMessage({
          'type': 'directions',
          'from': {'current': true},
          'to': {
            'lat': 47.6205,
            'lng': -122.3493,
            'name': 'Space Needle',
            'street': 'Broad St',
            'housenumber': '400',
            'postcode': '98109',
            'city': 'Seattle',
            'region': 'WA',
            'countryCode': 'US',
          },
          'mode': 'walking',
        }),
        const DirectionsRequest(
          from: RequestedPlace.myLocation(),
          to: RequestedPlace.point(
            LngLat(-122.3493, 47.6205),
            name: 'Space Needle',
            address: Address(
              street: 'Broad St',
              housenumber: '400',
              postcode: '98109',
            ),
            countryCode: 'US',
            city: 'Seattle',
            region: 'WA',
          ),
          mode: TravelMode.walking,
        ),
      );
    });

    test('an end with no coordinate is its address to look up', () {
      expect(
        MapRequest.fromMessage({
          'type': 'directions',
          'from': null,
          'to': {'address': '1 Main St, Springfield'},
          'mode': null,
        }),
        const DirectionsRequest(
          to: RequestedPlace.query('1 Main St, Springfield'),
        ),
      );
    });

    test('an unusable source item cannot become a missing source', () {
      expect(
        MapRequest.fromMessage({
          'type': 'directions',
          'from': {'address': '  '},
          'to': {'lat': 1, 'lng': 2},
        }),
        isNull,
      );
    });

    test('a URL is read as one', () {
      expect(
        MapRequest.fromMessage({
          'type': 'url',
          'url': 'geo-navigation:///place?coordinate=1.5,2.5',
        }),
        const PlaceRequest(RequestedPlace.point(LngLat(2.5, 1.5))),
      );
    });

    test('anything else is no request', () {
      expect(MapRequest.fromMessage(null), isNull);
      expect(MapRequest.fromMessage({'type': 'directions'}), isNull);
      expect(MapRequest.fromMessage({'type': 'other'}), isNull);
    });
  });

  test("a point place's ID gives back its point", () {
    const point = LngLat(-122.3493, 47.6205);
    expect(pointPlaceId(point), 'point:47.620500,-122.349300');
    expect(pointOfPlaceId(pointPlaceId(point)), point);
    expect(pointOfPlaceId('poi:1'), isNull);
    expect(pointOfPlaceId('point:100,0'), isNull);
  });

  test('directions locations carry a start and a mode only when given', () {
    expect(directionsLocation('poi:1'), '/place/poi%3A1/directions');
    expect(
      directionsLocation(
        'poi:1',
        from: 'point:1.000000,2.000000',
        mode: TravelMode.transit,
      ),
      '/place/poi%3A1/directions?from=point%3A1.000000%2C2.000000&mode=transit',
    );
  });

  group('opening requests', () {
    late GoRouter router;
    late FakePlaceStore places;
    late FakeGeocoder online;
    late FakeGeocoder offline;
    late int tripsEnded;
    late MapRequests requests;

    Future<void> start(
      WidgetTester tester, {
      bool offlineMode = false,
      FakeGeocoder? geocoder,
      bool Function()? tripInProgress,
    }) async {
      router = GoRouter(
        routes: [
          GoRoute(
            path: '/',
            builder: (context, state) => const Text('home'),
            routes: [
              GoRoute(
                path: 'place/:id',
                builder: (context, state) => const Text('place'),
                routes: [
                  GoRoute(
                    path: 'directions',
                    builder: (context, state) => const Text('directions'),
                  ),
                ],
              ),
            ],
          ),
        ],
      );
      addTearDown(router.dispose);
      places = FakePlaceStore();
      online = geocoder ?? FakeGeocoder();
      offline = FakeGeocoder();
      tripsEnded = 0;
      requests = MapRequests(
        router: router,
        places: places,
        offline: offline,
        online: online,
        offlineMode: OfflineMode.fixed(offlineMode),
        location: FakeLocation(permission: LocationPermission.denied),
        tripInProgress: tripInProgress,
        endTrip: () async => tripsEnded++,
      );
      await tester.pumpWidget(MaterialApp.router(routerConfig: router));
    }

    String location() => router.state.uri.toString();

    testWidgets(
      'cold Android handoff takes the last request and stays offline',
      (tester) async {
        await start(tester, offlineMode: true, tripInProgress: () => false);
        offline.results = [_poi('poi:1', 1, 2)];
        final messenger =
            TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
        messenger.setMockMethodCallHandler(requests.channel, (call) async {
          expect(call.method, 'ready');
          return [
            {'type': 'navigate', 'url': 'geo:0,0?q=Earlier'},
            {'type': 'navigate', 'url': 'geo:1,2?q=Coffee+shop'},
          ];
        });
        addTearDown(() => requests.channel.setMethodCallHandler(null));
        await requests.start();
        await tester.pumpAndSettle();
        expect(offline.asked, ['Coffee shop']);
        expect(online.asked, isEmpty);
        expect(
          location(),
          directionsLocation('poi:1', mode: TravelMode.driving),
        );
        expect(tripsEnded, 0);
      },
    );

    testWidgets(
      'Android cannot end a trip started while looking up directions',
      (tester) async {
        final geocoder = _PendingGeocoder();
        var active = false;
        await start(tester, geocoder: geocoder, tripInProgress: () => active);
        final first = requests.open(
          MapRequest.fromAndroidNavigation('geo:0,0?q=Park'),
        );
        await tester.pump();
        active = true;
        geocoder.answer.complete([_poi('poi:1', 1, 2)]);
        await first;
        await requests.open(
          MapRequest.fromAndroidNavigation('geo:0,0?q=Another'),
        );
        expect(geocoder.asked, ['Park']);
        expect(tripsEnded, 0);
        expect(location(), '/');
        await tester.pump(const Duration(seconds: 5));
        await tester.pumpAndSettle();
      },
    );

    testWidgets('Maps can request cycling from My Location to a point', (
      tester,
    ) async {
      await start(tester);
      await requests.open(
        MapRequest.fromMessage({
          'type': 'directions',
          'from': {'current': true},
          'to': {'lat': 1, 'lng': 2},
          'mode': 'cycling',
        }),
      );
      await tester.pumpAndSettle();
      final id = pointPlaceId(const LngLat(2, 1));
      expect(location(), directionsLocation(id, mode: TravelMode.cycling));
      expect(places.cached(id)?.kind, pointPlaceKind);
      expect(online.asked, isEmpty);
      expect(tripsEnded, 1);
    });

    testWidgets('a named point is the place search finds there', (
      tester,
    ) async {
      await start(tester);
      final needle = _poi('poi:7', -122.3492, 47.6204, name: 'Space Needle');
      online.results = [
        // Same name, the other side of town.
        _poi('poi:8', -122.30, 47.66, name: 'Space Needle'),
        needle,
      ];
      await requests.open(
        const DirectionsRequest(
          to: RequestedPlace.point(
            LngLat(-122.3493, 47.6205),
            name: 'Space Needle',
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(online.asked, ['Space Needle']);
      expect(location(), directionsLocation('poi:7'));
      expect(places.cached('poi:7'), needle);
    });

    testWidgets('a named point search finds nowhere near keeps its name', (
      tester,
    ) async {
      await start(tester);
      online.results = [_poi('poi:8', -122.30, 47.66, name: 'Space Needle')];
      const point = LngLat(-122.3493, 47.6205);
      await requests.open(
        const PlaceRequest(RequestedPlace.point(point, name: 'Space Needle')),
      );
      await tester.pumpAndSettle();
      expect(location(), placeLocation(pointPlaceId(point)));
      expect(places.cached(pointPlaceId(point))?.name, 'Space Needle');
    });

    testWidgets('addresses are looked up where search goes, start and end', (
      tester,
    ) async {
      await start(tester, offlineMode: true);
      offline.results = [_poi('poi:1', 0, 0)];
      await requests.open(
        const DirectionsRequest(
          from: RequestedPlace.query('Home'),
          to: RequestedPlace.query('Work'),
        ),
      );
      await tester.pumpAndSettle();
      expect(offline.asked, unorderedEquals(['Home', 'Work']));
      expect(online.asked, isEmpty);
      expect(location(), directionsLocation('poi:1', from: 'poi:1'));
    });

    testWidgets('a missing origin address leaves the active trip alone', (
      tester,
    ) async {
      await start(tester, offlineMode: true);
      await requests.open(
        MapRequest.fromMessage({
          'type': 'directions',
          'from': {'address': 'Unknown Road'},
          'to': {'lat': 1, 'lng': 2},
        }),
      );
      await tester.pump();
      expect(offline.asked, ['Unknown Road']);
      expect(online.asked, isEmpty);
      expect(location(), '/');
      expect(tripsEnded, 0);
      expect(find.textContaining('Unknown Road'), findsOneWidget);
      await tester.pump(const Duration(seconds: 10));
      await tester.pumpAndSettle();
    });

    for (final timeout in [false, true]) {
      final failure = timeout ? 'times out' : 'throws';
      testWidgets('no trip from here when an origin lookup $failure', (
        tester,
      ) async {
        final geocoder = _PendingGeocoder();
        await start(tester, geocoder: geocoder);
        final opening = requests.open(
          MapRequest.fromGeoNavigation(
            Uri.parse(
              'geo-navigation:///directions?source=Home&destination=1,2',
            ),
          ),
        );
        await tester.pump();
        expect(online.asked, ['Home']);
        if (timeout) {
          await tester.pump(const Duration(seconds: 11));
          geocoder.answer.complete([_poi('late', 2, 3)]);
        } else {
          geocoder.answer.completeError(StateError('lookup failed'));
        }
        await opening;
        await tester.pump();
        expect(location(), '/');
        expect(tripsEnded, 0);
        expect(find.textContaining('Home'), findsOneWidget);
        await tester.pump(const Duration(seconds: 10));
        await tester.pumpAndSettle();
      });
    }

    testWidgets('an unmatched origin name keeps its supplied coordinate', (
      tester,
    ) async {
      await start(tester);
      const origin = LngLat(4, 3);
      const destination = LngLat(2, 1);
      await requests.open(
        const DirectionsRequest(
          from: RequestedPlace.point(origin, name: 'Home'),
          to: RequestedPlace.point(destination),
        ),
      );
      await tester.pumpAndSettle();
      expect(online.asked, ['Home']);
      expect(
        location(),
        directionsLocation(
          pointPlaceId(destination),
          from: pointPlaceId(origin),
        ),
      );
      expect(tripsEnded, 1);
    });

    testWidgets("what can't be found changes nothing", (tester) async {
      await start(tester);
      await requests.open(
        const DirectionsRequest(to: RequestedPlace.query('Nowhere at all')),
      );
      await tester.pump();
      expect(location(), '/');
      expect(tripsEnded, 0);
      expect(find.textContaining('Nowhere at all'), findsOneWidget);
      // The toast goes by itself.
      await tester.pump(const Duration(seconds: 10));
      await tester.pumpAndSettle();
    });

    testWidgets('a later request takes the place of one still looking', (
      tester,
    ) async {
      await start(tester);
      offline.results = online.results = [_poi('poi:1', 0, 0)];
      final first = requests.open(
        const DirectionsRequest(to: RequestedPlace.query('First')),
      );
      final second = requests.open(
        const PlaceRequest(RequestedPlace.point(LngLat(5, 5))),
      );
      await (first, second).wait;
      await tester.pumpAndSettle();
      expect(location(), placeLocation(pointPlaceId(const LngLat(5, 5))));
    });
  });
}
