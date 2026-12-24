import 'dart:convert';

import 'package:cardinal/geocoder/address.dart';
import 'package:cardinal/geocoder/geocoder.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

/// A search result as the geocoder sends it (trimmed).
Map<String, Object?> spaceNeedle() => {
  'id': 'poi:97175',
  'kind': 'poi',
  'name': 'Space Needle',
  'country_code': 'US',
  'center': [-122.3493, 47.6205],
  'address': {
    'housenumber': '400',
    'street': 'Broad Street',
    'unit': null,
    'postcode': '98109',
  },
  'admins': [
    {
      'id': 'wof:101730401',
      'placetype': 'locality',
      'name': 'Seattle',
      'abbreviation': null,
    },
    {
      'id': 'wof:102086191',
      'placetype': 'county',
      'name': 'King',
      'abbreviation': 'KN',
    },
    {
      'id': 'wof:85688623',
      'placetype': 'region',
      'name': 'Washington',
      'abbreviation': 'WA',
    },
    {
      'id': 'wof:85633793',
      'placetype': 'country',
      'name': 'United States',
      'abbreviation': 'U.S.',
    },
  ],
  'importance': 0.5,
  'score': 12.0,
  'poi': {'id': 97175, 'version': 44},
  'osm': {
    'type': 'way',
    'id': 12903132,
    'version': 44,
    'tags': {'tourism': 'attraction', 'height': '184'},
  },
  'wof': null,
  'feature': {
    'type': 'Feature',
    'bbox': [-122.3495555, 47.6203364, -122.3490519, 47.620676],
    'geometry': {
      'type': 'Polygon',
      'coordinates': [
        [
          [-122.3495, 47.6203],
          [-122.3490, 47.6203],
          [-122.3490, 47.6206],
          [-122.3495, 47.6203],
        ],
      ],
    },
    'properties': null,
  },
};

const _seattle = [
  AdminRef(id: 'wof:101730401', placetype: 'locality', name: 'Seattle'),
  AdminRef(
    id: 'wof:85688623',
    placetype: 'region',
    name: 'Washington',
    abbreviation: 'WA',
  ),
  AdminRef(id: 'wof:85633793', placetype: 'country', name: 'United States'),
];

void main() {
  test('a result becomes a place', () {
    final place = placeFromResult(spaceNeedle());
    expect(place.id, 'poi:97175');
    expect(place.version, 44);
    expect(place.countryCode, 'US');
    expect(place.center, const LngLat(-122.3493, 47.6205));
    expect(place.bbox?.north, 47.620676);
    expect(place.shape?['type'], 'Polygon');
    expect(place.address?.street, 'Broad Street');
    expect(place.admins?.first.name, 'Seattle');
    expect(place.tags, {'tourism': 'attraction', 'height': '184'});
    expect(place.osm, const OsmElement(OsmType.way, 12903132));
  });

  test('a result without its OSM element has none', () {
    final result = spaceNeedle()
      ..['osm'] = <String, Object?>{
        'type': null,
        'id': null,
        'version': null,
        'tags': <String, Object?>{},
      };
    expect(placeFromResult(result).osm, isNull);
  });

  test('a point geometry is no shape', () {
    final result = spaceNeedle();
    (result['feature'] as Map)['geometry'] = {
      'type': 'Point',
      'coordinates': [-122.3493, 47.6205],
    };
    expect(placeFromResult(result).shape, isNull);
  });

  group('address lines', () {
    test('a POI with an address: its street address by US convention', () {
      final place = placeFromResult(spaceNeedle());
      expect(placeTitle(place), 'Space Needle');
      expect(placeSubtitle(place), '400 Broad Street, Seattle, WA 98109');
      expect(searchResultText(place), (
        title: placeTitle(place),
        subtitle: placeSubtitle(place),
      ));
    });

    test(
      'a matched address uses local order without replacing the POI address',
      () {
        final place = placeFromResult({
          ...spaceNeedle(),
          'country_code': 'CH',
          'admins': <Object?>[],
          'matched_address': {'street': 'Bahnhofstrasse', 'housenumber': '4'},
        });
        expect(searchResultText(place), (
          title: 'Bahnhofstrasse 4',
          subtitle: 'Space Needle',
        ));
        expect(placeTitle(place), 'Space Needle');
        expect(place.address?.street, 'Broad Street');
      },
    );

    test('a Swiss address: street, then postcode before the town', () {
      const place = Place(
        id: 'osm:node/1',
        kind: 'address',
        countryCode: 'CH',
        center: LngLat(8.54, 47.37),
        address: Address(
          housenumber: '4',
          street: 'Bahnhofstrasse',
          postcode: '8001',
        ),
        admins: [
          AdminRef(id: 'wof:1', placetype: 'locality', name: 'Zürich'),
          AdminRef(id: 'wof:2', placetype: 'region', name: 'Zürich'),
          AdminRef(id: 'wof:3', placetype: 'country', name: 'Switzerland'),
        ],
      );
      expect(placeTitle(place), 'Bahnhofstrasse 4');
      expect(placeSubtitle(place), '8001 Zürich');
    });

    test('a POI without an address: its city and region', () {
      const place = Place(
        id: 'poi:1',
        kind: 'poi',
        name: 'Kerry Park',
        countryCode: 'US',
        center: LngLat(-122.36, 47.63),
        admins: _seattle,
      );
      expect(placeSubtitle(place), 'Seattle, WA');
    });

    test('an administrative area: the areas containing it', () {
      const place = Place(
        id: 'wof:101730401',
        kind: 'admin',
        name: 'Seattle',
        countryCode: 'US',
        center: LngLat(-122.33, 47.67),
        admins: [
          AdminRef(id: 'wof:102086191', placetype: 'county', name: 'King'),
          AdminRef(id: 'wof:85688623', placetype: 'region', name: 'Washington'),
          AdminRef(
            id: 'wof:85633793',
            placetype: 'country',
            name: 'United States',
          ),
        ],
      );
      expect(placeSubtitle(place), 'King, Washington, United States');
    });

    test('an unnamed POI: its kind, then all its address', () {
      const place = Place(
        id: 'poi:3',
        kind: 'poi',
        countryCode: 'US',
        center: LngLat(-122.32, 47.61),
        address: Address(housenumber: '1520', street: 'Bellevue Avenue'),
        admins: _seattle,
        tags: {'amenity': 'toilets', 'access': 'customers'},
      );
      expect(placeTitle(place), 'Public toilets');
      expect(placeSubtitle(place), '1520 Bellevue Avenue, Seattle, WA');
    });

    test('an unnamed POI without a kind or address: "Unnamed place", not its '
        'ID', () {
      const place = Place(
        id: 'poi:4',
        kind: 'poi',
        center: LngLat(0, 0),
        tags: {'building': 'yes'},
      );
      expect(placeTitle(place), 'Unnamed place');
    });

    test('an address keeps its street address as its title, whatever its '
        'tags', () {
      const place = Place(
        id: 'osm:node/5',
        kind: 'address',
        countryCode: 'US',
        center: LngLat(-122.32, 47.61),
        address: Address(housenumber: '1520', street: 'Bellevue Avenue'),
        tags: {'amenity': 'toilets'},
      );
      expect(placeTitle(place), '1520 Bellevue Avenue');
    });

    test('nothing known: no subtitle', () {
      const place = Place(
        id: 'poi:2',
        kind: 'poi',
        name: 'Somewhere',
        center: LngLat(0, 0),
      );
      expect(placeSubtitle(place), isNull);
    });
  });

  group('Geocoder', () {
    test('searches with the given options', () async {
      late Uri asked;
      final geocoder = OnlineGeocoder(
        Uri.parse('https://example.org/geocoder/'),
        client: MockClient((request) async {
          asked = request.url;
          return http.Response(
            jsonEncode({
              'query': {},
              'results': [spaceNeedle()],
            }),
            200,
          );
        }),
      );
      final results = await geocoder.search(
        'space ne',
        focus: const LngLat(-122.33, 47.6),
        lang: 'en',
        prefix: true,
        typos: true,
      );
      expect(results.single.id, 'poi:97175');
      expect(asked.path, '/geocoder/v1/search');
      expect(asked.queryParameters, {
        'q': 'space ne',
        'lang': 'en',
        'prefix': 'true',
        'typos': 'true',
        'focus': '-122.325,47.625',
      });
    });

    Future<void> area(
      String? expectedViewport, {
      Viewport? view,
      LngLat? focus,
      String? expectedFocus,
    }) async {
      late Uri url;
      final geocoder = OnlineGeocoder(
        Uri.parse('https://example.org'),
        client: MockClient((request) async {
          url = request.url;
          return http.Response('{"results":[]}', 200);
        }),
      );
      await geocoder.search('coffee', viewport: view, focus: focus, limit: 5);
      expect(url.queryParameters, {
        'q': 'coffee',
        'limit': '5',
        'viewport': ?expectedViewport,
        'focus': ?expectedFocus,
      });
    }

    test('rounds the viewport outwards independently of focus', () async {
      await area(
        '-122.4,47.55,-122.25,47.7',
        view: (
          west: -122.35432,
          south: 47.59432,
          east: -122.26543,
          north: 47.6789,
        ),
        focus: const LngLat(1.234, 5.678),
        expectedFocus: '1.225,5.675',
      );
      await area(
        '151.15,-33.95,151.25,-33.85',
        view: (west: 151.15, south: -33.95, east: 151.25, north: -33.85),
      );
    });

    test(
      'a tiny view straddling grid lines uses the cell of its center',
      () async {
        await area(
          '-0.05,0.0,0.0,0.05',
          view: (west: -0.002, south: -0.001, east: 0.001, north: 0.002),
        );
        await area(
          null,
          expectedFocus: '-0.025,0.025',
          focus: const LngLat(-0.0005, 0.0005),
        );
        await area(
          null,
          expectedFocus: '-0.025,0.025',
          focus: const LngLat(-0.0499, 0.0499),
        );
      },
    );

    test('a wrapped view stays near the date line', () async {
      await area(
        '179.95,-1.05,-179.9,-0.95',
        view: (west: 179.9721, south: -1.0412, east: -179.911, north: -0.993),
      );
      await area(
        '-180.0,1.0,-179.95,1.05',
        view: (west: 179.999, south: 1.002, east: -179.998, north: 1.003),
      );
    });

    test('extreme coordinates get a whole cell within the world', () async {
      await area(
        null,
        expectedFocus: '179.975,89.975',
        focus: const LngLat(180, 90),
      );
      await area(
        null,
        expectedFocus: '-179.975,-89.975',
        focus: const LngLat(-180, -90),
      );
      await area(
        '-123.0,89.95,-122.0,90.0',
        view: (west: -123, south: 90, east: -122, north: 90),
      );
    });

    test(
      'omits invalid or world views without dropping a valid focus',
      () async {
        await area(null);
        await area(null, focus: const LngLat(double.nan, 1));
        await area(null, focus: const LngLat(-1, 90.5));
        await area(null, view: (west: -181, south: 0, east: 1, north: 1));
        await area(null, view: (west: 0, south: 1, east: 1, north: 0));
        await area(
          null,
          view: (west: -179.99, south: -82, east: 179.99, north: 82),
          focus: const LngLat(0.123, 1.234),
          expectedFocus: '0.125,1.225',
        );
      },
    );

    test('looks up a place by ID, or finds none', () async {
      final geocoder = OnlineGeocoder(
        Uri.parse('http://localhost:3000'),
        client: MockClient((request) async {
          expect(request.url.path, '/v1/place');
          return switch (request.url.queryParameters['id']) {
            'poi:97175' => http.Response(
              jsonEncode({'result': spaceNeedle()}),
              200,
            ),
            _ => http.Response('{"title": "Not Found"}', 404),
          };
        }),
      );
      expect((await geocoder.place('poi:97175'))?.name, 'Space Needle');
      expect(await geocoder.place('poi:1'), isNull);
    });

    test("doesn't ask the server for the device's own IDs", () async {
      final geocoder = OnlineGeocoder(
        Uri.parse('http://localhost:3000'),
        client: MockClient((request) async => fail('asked $request')),
      );
      expect(await geocoder.place('local:123'), isNull);
      expect(isLocalPlaceId('local:123'), isTrue);
      expect(isLocalPlaceId('osm:way/12'), isFalse);
    });

    test('reports problems', () {
      final geocoder = OnlineGeocoder(
        Uri.parse('http://localhost:3000'),
        client: MockClient(
          (_) async => http.Response('{"detail": "q is empty"}', 400),
        ),
      );
      expect(
        geocoder.search('x'),
        throwsA(
          isA<GeocoderException>().having(
            (e) => e.message,
            'message',
            contains('q is empty'),
          ),
        ),
      );
    });
  });
}
