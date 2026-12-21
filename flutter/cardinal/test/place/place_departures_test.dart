import 'dart:async';

import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_details.dart' show RouteBadge;
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/offline/offline_area.dart' show NoOfflineTransit;
import 'package:cardinal/place/place_departures.dart';
import 'package:cardinal/place/place_glance.dart';
import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/place/place_section.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/transit/nearby_page.dart' show nearbyRefresh;
import 'package:cardinal/transit/route_detail_page.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_nearby.dart';
import '../fakes/fake_transit.dart';
import 'samples.dart' as samples;

/// Where the bus stop is: a made-up corner.
const _corner = LngLat(-122.3000, 47.6000);

/// The stop across the street, about 20 m south.
const _across = LngLat(-122.3000, 47.59982);

const _feed = 'metro';

/// The bus stop sample (ref 10001), as the geocoder sends it.
Place _busStop([Map<String, String> tags = samples.busStop]) => Place(
  id: 'poi:stop',
  kind: 'poi',
  version: 1,
  name: tags['name'],
  center: _corner,
  tags: tags,
  osm: const OsmElement(OsmType.node, 1),
);

/// A stop's JSON as the router sends it.
Map<String, Object?> _stopJson(
  String id,
  LngLat at, {
  String? code,
  String name = 'Main St & 1st Ave',
  String? parent,
  String? parentName,
}) => {
  'accessibility': 'unknown',
  'feed': _feed,
  'stop_id': id,
  'name': name,
  'code': ?code,
  'parent_station': ?parent,
  'parent_station_name': ?parentName,
  'latitude': at.lat,
  'longitude': at.lon,
};

/// Route [route]'s JSON with a page for each of [pages]: its headsign, its stop, and
/// its departures, minutes after [fakeStart] (live when in [live]).
Map<String, Object?> _routeJson(
  String route,
  List<({String headsign, Map<String, Object?> stop, List<int> minutes})>
  pages, {
  int type = 3,
  Set<int> live = const {},
}) => {
  'feed': _feed,
  'route': {'route_id': 'r$route', 'short_name': route, 'route_type': type},
  'agency': {'name': 'Metro Transit'},
  'pages': [
    for (final page in pages)
      {
        'headsigns': [page.headsign],
        'stop': page.stop,
        'walk_seconds': 0,
        'soonest_departure': fakeStart + page.minutes.first * 60,
        'departures': [
          for (final m in page.minutes)
            nearbyDepartureJson(
              '$route-${page.headsign}-$m',
              m,
              headsign: page.headsign,
              status: live.contains(m) ? 'live' : 'scheduled',
            ),
        ],
      },
  ],
};

/// Route 8 at the corner toward Ballard, and across the street toward Downtown.
List<Map<String, Object?>> _bothCurbs({
  List<int> ballard = const [4, 15, 31],
}) => [
  _routeJson(
    '8',
    [
      (
        headsign: 'Ballard',
        stop: _stopJson('10001', _corner, code: '10001'),
        minutes: ballard,
      ),
      (
        headsign: 'Downtown',
        stop: _stopJson('10002', _across, code: '10002'),
        minutes: [2, 12],
      ),
    ],
    live: {4},
  ),
];

void main() {
  late DateTime now;
  late FakeNearbySource source;

  setUp(() {
    now = DateTime.fromMillisecondsSinceEpoch(fakeStart * 1000);
    source = FakeNearbySource();
  });

  SheetController sheet(WidgetTester tester) =>
      SheetScaffold.controllerOf(tester.element(find.byType(PlacePage).last));

  Future<GoRouter> open(WidgetTester tester, Place place) async {
    final store = fakeStore();
    await store.places.put(place);
    final router = await pumpFakeApp(
      tester,
      store: store,
      nearby: source,
      clock: () => now,
      location: placeLocation(place.id),
    );
    sheet(tester).animateTo(PlacePage.endAnchor);
    await tester.pumpAndSettle();
    return router;
  }

  Future<void> answer(
    WidgetTester tester,
    List<Map<String, Object?>> routes,
  ) async {
    source.asked.last.answer.complete(fakeNearby(routes));
    await tester.pumpAndSettle();
  }

  Finder departures() => find.byKey(const ValueKey('departures'));

  testWidgets('asks from the stop itself, on foot, as the card opens', (
    tester,
  ) async {
    await open(tester, _busStop());
    final question = source.asked.single;
    expect(question.location, _corner);
    expect(question.access, TransitAccess.walking);
    // The skeleton until the answer, its rows as tall as departures'.
    expect(find.text('Next departures'), findsOneWidget);
    expect(find.byKey(const ValueKey('departures skeleton')), findsOneWidget);
  });

  testWidgets("a matched stop shows its departures, not the other curb's", (
    tester,
  ) async {
    await open(tester, _busStop());
    await answer(tester, _bothCurbs());
    expect(find.byKey(const ValueKey('departures skeleton')), findsNothing);
    final rows = find.descendant(
      of: departures(),
      matching: find.text('Ballard'),
    );
    expect(rows, findsNWidgets(3));
    // The other direction's stop, though its bus is sooner, is another stop.
    expect(find.text('Downtown'), findsNothing);
    expect(
      find.descendant(of: departures(), matching: find.text('4')),
      findsOneWidget,
    );
    expect(
      find.descendant(of: departures(), matching: find.text('15')),
      findsOneWidget,
    );
    // Only the first is live.
    expect(
      find.descendant(
        of: departures(),
        matching: find.byKey(const ValueKey('live')),
      ),
      findsOneWidget,
    );
    // Its route, from GTFS, as a badge.
    final routes = find.byKey(const ValueKey('routes here'));
    expect(
      find.descendant(of: routes, matching: find.byType(RouteBadge)),
      findsOneWidget,
    );
    expect(
      find.descendant(of: routes, matching: find.text('8')),
      findsOneWidget,
    );
  });

  testWidgets('departures lead the details when hours are in the glance', (
    tester,
  ) async {
    await open(tester, _busStop({...samples.busStop, 'opening_hours': '24/7'}));
    await answer(tester, _bothCurbs());
    final sections = tester
        .widgetList<PlaceSection>(find.byType(PlaceSection))
        .map((s) => (s.key as ValueKey<String>?)?.value)
        .toList();
    expect(sections.indexOf('departures'), 0);
    expect(sections.indexOf('routes here'), 1);
    expect(find.text('Open 24 hours', findRichText: true), findsOneWidget);
    expect(sections, isNot(contains('hours')));
  });

  testWidgets('a stop matching no GTFS stop shows no departures', (
    tester,
  ) async {
    await open(tester, _busStop());
    // Only the stop across the street, whose number isn't this one's.
    await answer(tester, [
      _routeJson('8', [
        (
          headsign: 'Downtown',
          stop: _stopJson('10002', _across, code: '10002'),
          minutes: [2],
        ),
      ]),
    ]);
    expect(find.text('Next departures'), findsNothing);
    expect(find.text('Downtown'), findsNothing);
    // OSM's own routes stay.
    final routes = find.byKey(const ValueKey('routes here'));
    expect(
      find.descendant(of: routes, matching: find.byType(PlacePill)),
      findsOneWidget,
    );
    // And nothing more is asked.
    now = now.add(nearbyRefresh);
    await tester.pump(nearbyRefresh);
    expect(source.asked, hasLength(1));
  });

  testWidgets('a stop that could be either of two shows no departures', (
    tester,
  ) async {
    // No numbers, standing in the middle of the street between two stops.
    final tags = {
      'highway': 'bus_stop',
      'name': 'Main Street & 1st Avenue',
      'route_ref': '8',
    };
    await open(tester, _busStop(tags));
    await answer(tester, [
      _routeJson('8', [
        (
          headsign: 'Ballard',
          stop: _stopJson('10001', const LngLat(-122.3000, 47.60005)),
          minutes: [4],
        ),
        (
          headsign: 'Downtown',
          stop: _stopJson('10002', const LngLat(-122.3000, 47.59994)),
          minutes: [2],
        ),
      ]),
    ]);
    expect(find.text('Next departures'), findsNothing);
    expect(find.text('Ballard'), findsNothing);
  });

  for (final error in <Object>[
    const NoOfflineArea(),
    const OutsideOfflineArea(),
    const NoOfflineTransit(),
  ]) {
    testWidgets('without transit data ($error), nothing shows', (tester) async {
      await open(tester, _busStop());
      source.asked.single.answer.completeError(error);
      await tester.pumpAndSettle();
      expect(find.text('Next departures'), findsNothing);
      expect(find.byKey(const ValueKey('departures skeleton')), findsNothing);
      now = now.add(nearbyRefresh);
      await tester.pump(nearbyRefresh);
      expect(source.asked, hasLength(1));
    });
  }

  testWidgets('without an answer in time, the section goes', (tester) async {
    await open(tester, _busStop());
    await tester.pump(placeDeparturesPatience);
    await tester.pumpAndSettle();
    expect(find.text('Next departures'), findsNothing);
  });

  testWidgets("departures arriving don't move the glance", (tester) async {
    final store = fakeStore();
    await store.places.put(_busStop());
    await pumpFakeApp(
      tester,
      store: store,
      nearby: source,
      clock: () => now,
      location: placeLocation('poi:stop'),
    );
    final controller = sheet(tester);
    final glance = [
      find.text('Main Street & 1st Avenue'),
      find.byType(PlaceActionRow),
    ];
    final before = [for (final f in glance) tester.getRect(f)];
    final extent = controller.extent;
    await answer(tester, _bothCurbs());
    expect([for (final f in glance) tester.getRect(f)], before);
    expect(controller.extent, extent);
    expect(controller.anchors.last.extent, extent);
  });

  testWidgets('departures arriving keep the height the skeleton had', (
    tester,
  ) async {
    await open(tester, _busStop());
    final skeleton = tester.getSize(departures()).height;
    await answer(tester, _bothCurbs());
    expect(tester.getSize(departures()).height, skeleton);
  });

  testWidgets('asks again while open, and stops once closed', (tester) async {
    final router = await open(tester, _busStop());
    await answer(tester, _bothCurbs());
    expect(
      find.descendant(of: departures(), matching: find.text('4')),
      findsOneWidget,
    );

    now = now.add(nearbyRefresh);
    await tester.pump(nearbyRefresh);
    expect(source.asked, hasLength(2));
    expect(source.asked.last.location, _corner);
    // The 4-minute bus has come and gone in the next answer; a later one is listed,
    // half a minute on.
    await answer(tester, _bothCurbs(ballard: [15, 31, 45]));
    expect(
      find.descendant(of: departures(), matching: find.text('44')),
      findsOneWidget,
    );
    expect(find.byKey(const ValueKey('live')), findsNothing);

    // A failed refresh leaves the departures there were.
    now = now.add(nearbyRefresh);
    await tester.pump(nearbyRefresh);
    source.asked.last.answer.completeError(const NoOfflineArea());
    await tester.pumpAndSettle();
    expect(
      find.descendant(of: departures(), matching: find.text('44')),
      findsOneWidget,
    );

    router.go('/');
    await tester.pumpAndSettle();
    final asked = source.asked.length;
    now = now.add(nearbyRefresh * 3);
    await tester.pump(nearbyRefresh * 3);
    expect(source.asked, hasLength(asked));
  });

  testWidgets('asks again once live times it went without arrive', (
    tester,
  ) async {
    source.realtimeLanding = Completer<bool>();
    final landing = source.realtimeLanding!;
    await open(tester, _busStop());
    await answer(tester, _bothCurbs());
    landing.complete(true);
    await tester.pump();
    expect(source.asked, hasLength(2));
  });

  testWidgets('a departure opens its route from the stop; All departures too', (
    tester,
  ) async {
    await open(tester, _busStop());
    await answer(tester, _bothCurbs());
    await tester.tap(find.text('All departures'));
    // (It's there to tap: a stop with one route's page.)
    await tester.pumpAndSettle();
    final detail = tester.widget<RouteDetailPage>(find.byType(RouteDetailPage));
    expect(detail.feed, _feed);
    expect(detail.routeId, 'r8');
    expect(detail.stopId, '10001');
    expect(detail.headsigns, ['Ballard']);
    // Nothing is asked for the card while the route covers it.
    final asked = source.asked.length;
    now = now.add(nearbyRefresh);
    await tester.pump(nearbyRefresh);
    expect(source.asked, hasLength(asked));

    Navigator.of(tester.element(find.byType(RouteDetailPage))).pop();
    await tester.pumpAndSettle();
    expect(source.asked, hasLength(asked + 1));
    await answer(tester, _bothCurbs());
    await tester.tap(
      find.descendant(of: departures(), matching: find.text('Ballard')).first,
    );
    await tester.pumpAndSettle();
    expect(find.byType(RouteDetailPage), findsOneWidget);
  });

  testWidgets(
    'a station lists both directions from its platforms, without All departures',
    (tester) async {
      final station = Place(
        id: 'poi:station',
        kind: 'poi',
        version: 1,
        name: 'Beacon Hill',
        center: _corner,
        tags: samples.beaconHill,
        osm: const OsmElement(OsmType.node, 2),
      );
      await open(tester, station);
      Map<String, Object?> platform(String id, double north) => _stopJson(
        id,
        LngLat(_corner.lon - 0.001, _corner.lat + north),
        name: 'Beacon Hill Station',
        parent: 'BH',
        parentName: 'Beacon Hill Station',
      );
      await answer(tester, [
        _routeJson('1 Line', type: 0, [
          (
            headsign: 'Lynnwood City Center',
            stop: platform('BH-N', 0.0008),
            minutes: [4, 14],
          ),
          (
            headsign: 'Federal Way Downtown',
            stop: platform('BH-S', 0.0006),
            minutes: [7],
          ),
        ]),
        // A bus by the station, named for it: not the station's.
        _routeJson('36', [
          (
            headsign: 'Othello',
            stop: _stopJson('30001', _corner, name: 'Beacon Hill Station'),
            minutes: [1],
          ),
        ]),
      ]);
      expect(
        find.descendant(
          of: departures(),
          matching: find.text('Lynnwood City Center'),
        ),
        findsNWidgets(2),
      );
      expect(
        find.descendant(
          of: departures(),
          matching: find.text('Federal Way Downtown'),
        ),
        findsOneWidget,
      );
      expect(find.text('Othello'), findsNothing);
      // Two pages: no one route's page is all of them. Its room is kept, unseen.
      expect(
        tester
            .widget<Visibility>(
              find.ancestor(
                of: find.text('All departures'),
                matching: find.byType(Visibility),
              ),
            )
            .visible,
        isFalse,
      );
    },
  );

  testWidgets('a place that is not a stop asks nothing', (tester) async {
    final cafe = Place(
      id: 'poi:cafe',
      kind: 'poi',
      version: 1,
      name: 'The Wayward Cafe',
      center: _corner,
      tags: samples.wayward,
      osm: const OsmElement(OsmType.node, 3),
    );
    await open(tester, cafe);
    expect(source.asked, isEmpty);
    expect(find.text('Next departures'), findsNothing);
  });
}
