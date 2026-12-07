import 'package:cardinal/directions/route_tones.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/map/route_layer.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart';

import '../fakes/fake_routes.dart';
import '../fakes/fake_transit.dart';

const _low = DirectionsCongestion.low;
const _unknown = DirectionsCongestion.unknown;
const _moderate = DirectionsCongestion.moderate;
const _heavy = DirectionsCongestion.heavy;
const _severe = DirectionsCongestion.severe;

/// Six points eastward, a tenth of a degree apart: five segments.
final _points = [
  for (var i = 0; i < 6; i++) [i / 10, 0.0],
];

List<Map> _features(Map<String, Object?> json, String role) => [
  for (final f in (json['features']! as List).cast<Map>())
    if ((f['properties'] as Map)['role'] == role) f,
];

List<double> _lngs(Map feature) => [
  for (final p in (feature['geometry'] as Map)['coordinates'] as List)
    (p as List).first as double,
];

void main() {
  group('a route\'s slowdowns', () {
    final line = [
      for (final p in _points) DirectionsPoint(lat: p[1], lng: p[0]),
    ];

    test('are its runs of moderate, heavy or severe segments, end to end', () {
      final stretches = trafficStretches(line, [
        _low,
        _moderate,
        _moderate,
        _heavy,
        _unknown,
      ]);
      expect(stretches.map((s) => s.level), [_moderate, _heavy]);
      expect(stretches[0].points.map((p) => p.lng), [0.1, 0.2, 0.3]);
      expect(stretches[1].points.map((p) => p.lng), [0.3, 0.4]);
      expect(trafficStretches(line, List.filled(5, _severe)), hasLength(1));
    });

    test('are none without traffic data, or with too little to place', () {
      expect(trafficStretches(line, const []), isEmpty);
      expect(trafficStretches(line, [_heavy, _heavy]), isEmpty);
      // Light and unknown traffic draws as no traffic.
      expect(trafficStretches(line, [_low, _unknown, _low, _low, _low]), []);
    });

    test('are drawn for the selected route only', () {
      final congestion = [_low, _heavy, _heavy, _severe, _low];
      final routes = [
        fakeRoute(_points, congestion: congestion),
        fakeRoute(_points, congestion: List.filled(5, _moderate)),
      ];
      final json = routesGeoJson(
        routes,
        selected: 0,
        destination: null,
        dark: false,
      );
      final traffic = _features(json, 'traffic');
      expect(traffic.map((f) => (f['properties'] as Map)['level']), [
        'heavy',
        'severe',
      ]);
      expect(_lngs(traffic[0]), [0.1, 0.2, 0.3]);
      expect(_lngs(traffic[1]), [0.3, 0.4]);
      // The lines themselves are as they were.
      expect(_features(json, 'line'), hasLength(2));
      final other = routesGeoJson(
        routes,
        selected: 1,
        destination: null,
        dark: false,
      );
      expect(_features(other, 'traffic'), hasLength(1));
      // A route without traffic data draws none.
      expect(
        _features(
          routesGeoJson(
            [fakeRoute(_points)],
            selected: 0,
            destination: null,
            dark: false,
          ),
          'traffic',
        ),
        isEmpty,
      );
    });

    test('are drawn ahead while navigating, under the part traveled', () {
      final json = navigationGeoJson(
        line,
        line.take(3).toList(),
        congestion: [_moderate, _low, _low, _low, _low],
      );
      expect(
        (json['features']! as List).map(
          (f) => ((f as Map)['properties'] as Map)['role'],
        ),
        ['traffic', 'ahead', 'traveled'],
      );
    });
  });

  group('the layers', () {
    Map<String, Object?> style() => {
      'sources': <String, Object?>{},
      'layers': <Object?>[
        {'id': 'road', 'type': 'line'},
        {'id': 'label', 'type': 'symbol'},
        {'id': 'building_3d', 'type': 'fill-extrusion'},
      ],
    };
    List<String> ids(Map<String, Object?> style) => [
      for (final l in style['layers']! as List) (l as Map)['id'] as String,
    ];
    Map layer(Map<String, Object?> style, String id) =>
        (style['layers']! as List).cast<Map>().firstWhere((l) => l['id'] == id);

    test('draw every line over the whole base map, labels and buildings '
        'included', () {
      final drawn = style();
      addRouteLayers(drawn);
      final order = ids(drawn);
      final base = order.indexOf('building_3d');
      for (final id in [
        'route-alternate-casing',
        'route-selected',
        'transit-street',
        'transit-ride-casing',
        'transit-ride-stop-dots',
        'navigation-ahead',
      ]) {
        expect(order.indexOf(id), greaterThan(base), reason: id);
      }
    });

    test('put the slowdowns over the selected route, as wide, and the ones '
        'ahead under the part traveled', () {
      final light = style();
      addRouteLayers(light);
      final order = ids(light);
      expect(
        order.indexOf('route-selected-traffic'),
        order.indexOf('route-selected') + 1,
      );
      expect(
        order.indexOf('navigation-ahead-traffic'),
        allOf(
          greaterThan(order.indexOf('navigation-ahead')),
          lessThan(order.indexOf('navigation-traveled-casing')),
        ),
      );
      final traffic = layer(light, 'route-selected-traffic');
      expect(
        (traffic['paint'] as Map)['line-width'],
        (layer(light, 'route-selected')['paint'] as Map)['line-width'],
      );
      expect((traffic['paint'] as Map)['line-color'], [
        'match',
        ['get', 'level'],
        'moderate',
        '#f08c00',
        'heavy',
        '#e03131',
        '#a61e1e',
      ]);
    });

    test('use the dark tones in a dark style', () {
      final dark = style();
      addRouteLayers(dark, dark: true);
      final color =
          (layer(dark, 'route-selected-traffic')['paint'] as Map)['line-color']
              as List;
      String css(int argb) =>
          '#${(argb & 0xffffff).toRadixString(16).padLeft(6, '0')}';
      expect(color[3], css(TrafficTones.dark.moderate.toARGB32()));
      expect(color[5], css(TrafficTones.dark.heavy.toARGB32()));
      expect(color[6], css(TrafficTones.dark.severe.toARGB32()));
    });
  });

  group("a ride's stops between its ends", () {
    // The fake journey: a walk, the 40 (yellow, black text) from Fremont to Westlake
    // by 3rd Ave & Pike St, a walk, then the 7 (no colors).
    List<Map> beads(Map<String, Object?> geojson) => [
      for (final f in (geojson['features']! as List).cast<Map>())
        if ((f['properties'] as Map)['role'] == 'ride-stop')
          f['properties'] as Map,
    ];
    List<Object?> where(Map<String, Object?> geojson) => [
      for (final f in (geojson['features']! as List).cast<Map>())
        if ((f['properties'] as Map)['role'] == 'ride-stop')
          (f['geometry'] as Map)['coordinates'],
    ];

    test("are beads in the route's colors, with a dot in its text color, or "
        'black or white where it has none', () {
      final journey = fakePlan().journeys.single;
      final drawn = journeyGeoJson(journey);
      final forty = beads(drawn).first;
      expect(where(drawn).first, [0.8, 3]);
      expect(forty['color'], '#FDB71A');
      expect(forty['dot'], '#000000');
      expect(forty['casing'], isNot(forty['color']));
      for (final bead in beads(drawn).skip(1)) {
        expect(bead['dot'], anyOf('#000000', '#ffffff'));
      }
      // The ends stay the larger white stops, not beads.
      final ends = (drawn['features']! as List).cast<Map>().where(
        (f) => (f['properties'] as Map)['role'] == 'stop',
      );
      expect(ends, hasLength(2 * journey.rides.length));
    });

    test("ring the stops a rider gets on and off at in their ride's casing, "
        'dimmed with it', () {
      final journey = fakePlan().journeys.single;
      final first = journey.legs.indexWhere((l) => l is TransitLeg);
      for (final current in [null, first + 1]) {
        final drawn = journeyGeoJson(journey, current: current);
        final features = (drawn['features']! as List).cast<Map>();
        final casings = [
          for (final f in features)
            if ((f['properties'] as Map)['role'] == 'ride')
              (f['properties'] as Map)['casing'],
        ];
        final rings = [
          for (final f in features)
            if ((f['properties'] as Map)['role'] == 'stop')
              (f['properties'] as Map)['casing'],
        ];
        expect(rings, [
          for (final casing in casings) ...[casing, casing],
        ]);
      }
    });

    test('leave out the stops a ride skips', () {
      final json = fakePlanJson();
      final legs = ((json['journeys']! as List).single as Map)['legs'] as List;
      final ride = legs.cast<Map>().firstWhere((l) => l['type'] == 'transit');
      ((ride['stops'] as List)[1] as Map)['skipped'] = true;
      final journey = TransitPlan.fromJson(json).journeys.single;
      expect(where(journeyGeoJson(journey)), isNot(contains([0.8, 3])));
    });

    test('in go mode, are grey behind the rider on the ride, and dimmed with '
        'their leg elsewhere', () {
      final journey = fakePlan().journeys.single;
      final ride = journey.legs.indexWhere((l) => l is TransitLeg);
      final ahead = beads(journeyGeoJson(journey, current: ride)).first;
      expect(ahead['color'], '#FDB71A');
      final behind = beads(journeyGeoJson(journey, current: ride, passed: 1))
          .first;
      expect(behind['color'], '#9aa0a6');
      expect(behind['dot'], anyOf('#000000', '#ffffff'));
      final later = beads(journeyGeoJson(journey, current: 0)).first;
      expect(later['color'], isNot('#FDB71A'));
    });

    test('are drawn from the departure taken, when another is', () {
      final journey = fakePlan().journeys.single;
      final ride = journey.legs.indexWhere((l) => l is TransitLeg);
      final leg = journey.legs[ride];
      final unknown = journeyGeoJson(
        journey,
        rides: {ride: (shape: leg.shape, route: null, stops: null)},
      );
      expect(where(unknown), isNot(contains([0.8, 3])));
    });

    test(
      'draw every casing under every fill, so a bead\'s casing runs into the '
      "line's, then the dots, under the ends",
      () {
        final style = <String, Object?>{
          'sources': <String, Object?>{},
          'layers': <Object?>[
            {'id': 'label', 'type': 'symbol'},
          ],
        };
        addRouteLayers(style);
        final order = [
          for (final l in (style['layers']! as List).cast<Map>()) l['id'],
        ];
        int at(String id) => order.indexOf(id);
        expect(
          [
            at('transit-ride-casing'),
            at('transit-ride-stop-casings'),
            at('transit-ride'),
            at('transit-ride-stops'),
            at('transit-ride-stop-dots'),
            at('transit-stops'),
          ],
          [for (var k = 0; k < 6; k++) at('transit-ride-casing') + k],
        );
      },
    );

    /// The fake journey with its first ride along [line], `[lng, lat]` points, and
    /// its stops at [stops], each `[lng, lat]`, the first and last its ends.
    Journey along(List<List<double>> line, List<List<double>> stops) {
      final json = fakePlanJson();
      final legs = ((json['journeys']! as List).single as Map)['legs'] as List;
      final ride = legs.cast<Map>().firstWhere((l) => l['type'] == 'transit');
      final template = (ride['stops'] as List)
          .cast<Map<String, Object?>>()
          .last;
      ride['shape'] = polyline6(line);
      // One trip, so its stops are those below.
      ride.remove('segments');
      ride['stops'] = [
        for (final (k, p) in stops.indexed)
          <String, Object?>{
            ...template,
            'stop_id': 'stop $k',
            'name': 'Stop $k',
            'longitude': p[0],
            'latitude': p[1],
          },
      ];
      return TransitPlan.fromJson(json).journeys.single;
    }

    void expectAt(Object? bead, List<double> at) {
      final p = (bead! as List).cast<num>();
      expect(p[0], closeTo(at[0], 1e-6));
      expect(p[1], closeTo(at[1], 1e-6));
    }

    test('are on the line, where a stop off it is nearest it', () {
      // North along 0.801; the stop a hundred meters west of it.
      final journey = along(
        [
          [0.801, 3.0],
          [0.801, 3.02],
        ],
        [
          [0.801, 3.0],
          [0.8, 3.01],
          [0.801, 3.02],
        ],
      );
      final drawn = where(journeyGeoJson(journey));
      expectAt(drawn.first, [0.801, 3.01]);
    });

    test("in a nearby route's view too, are on the line, in the route's colors "
        'with a dot in its text color', () {
      final journey = along(
        [
          [0.801, 3.0],
          [0.801, 3.02],
        ],
        [
          [0.801, 3.0],
          [0.8, 3.01],
          [0.801, 3.02],
        ],
      );
      final ride = journey.legs.whereType<TransitLeg>().first;
      final drawn = nearbyRouteGeoJson(
        route: ride.route,
        ride: ride,
        boarding: null,
        vehicles: const [],
        vehicleIcon: 'vehicle',
        headingIcon: 'heading',
      );
      final stops = [
        for (final f in (drawn['features']! as List).cast<Map>())
          if ((f['properties'] as Map)['role'] == 'stop') f,
      ];
      expectAt((stops.first['geometry'] as Map)['coordinates'], [0.801, 3.01]);
      final bead = stops.first['properties'] as Map;
      expect(bead['color'], '#FDB71A');
      expect(bead['dot'], '#000000');
      expect(bead['casing'], isNot(bead['color']));
    });

    test("in a nearby route's view, draw their casings with the line's, then "
        'the line, then them and their dots', () {
      final style = <String, Object?>{
        'sources': <String, Object?>{},
        'layers': <Object?>[],
      };
      addRouteLayers(style);
      final order = [
        for (final l in (style['layers']! as List).cast<Map>()) l['id'],
      ];
      int at(String id) => order.indexOf(id);
      expect(
        [
          at('nearby-route-casing'),
          at('nearby-route-stop-casings'),
          at('nearby-route-line'),
          at('nearby-route-stops'),
          at('nearby-route-stop-dots'),
        ],
        [for (var k = 0; k < 5; k++) at('nearby-route-casing') + k],
      );
    });

    test(
      'on a line that comes back on itself, are on the pass the ride is on at '
      'the stop, though the other is nearer',
      () {
        // North along 0.8, then back south along 0.802. The second stop between the
        // ends, on the way back, is nearer the way out.
        final journey = along(
          [
            [0.8, 3.0],
            [0.8, 3.02],
            [0.802, 3.02],
            [0.802, 3.0],
          ],
          [
            [0.8, 3.0],
            [0.8, 3.01],
            [0.8009, 3.005],
            [0.802, 3.0],
          ],
        );
        final drawn = where(journeyGeoJson(journey));
        expect(drawn, hasLength(2));
        expectAt(drawn[0], [0.8, 3.01]);
        expectAt(drawn[1], [0.802, 3.005]);
      },
    );
  });
}
