import 'dart:async';
import 'dart:convert';

import 'package:cardinal/map/map.dart';
import 'package:cardinal/map/saved_layer.dart';
import 'package:cardinal/map/shared_layer.dart';
import 'package:cardinal/place/place_hours.dart';
import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/shared_maps/map_page.dart';
import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/open_place.dart';
import 'package:cardinal/shared_maps/sheet.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart' show SparkleMap, ClickedFeature;

import '../fakes/fake_app.dart';
import '../fakes/fake_geocoder.dart';
import '../fakes/fake_map.dart';
import 'fake_maps.dart';

final parent = '5' * 32;
final child = '6' * 32;
final other = '7' * 32;
final cousin = '8' * 32;
const market = Place(
  id: 'poi:42',
  kind: 'poi',
  name: 'Saturday Market',
  center: LngLat(-123.42, 41.17),
  tags: {
    'name': 'Saturday Market',
    'opening_hours': '24/7',
    'shop': 'marketplace',
  },
  osm: OsmElement(OsmType.node, 10),
);
SharedMap _food({
  bool blocked = false,
  String role = 'admin',
  String note = 'Get the mocha',
}) => demoMap(
  role: role,
  visible: false,
  blocked: blocked,
  lists: [
    demoList(parent, 'Food'),
    demoList(child, 'Coffee', parent: parent, hidden: blocked),
    demoList(cousin, 'Picnics'),
  ],
  places: [
    demoPlace(
      list: parent,
      name: market.name!,
      note: 'Lunch',
      op: 'd' * 32,
      author: me,
    ),
    if (!blocked) demoPlace(list: child, name: 'Our usual', note: note),
  ],
);

SheetController _sheet(WidgetTester tester) =>
    SheetScaffold.controllerOf(tester.element(find.byType(PlacePage)));

Future<void> _expand(WidgetTester tester) async {
  final sheet = _sheet(tester);
  expect(sheet.isCollapsed, isFalse);
  expect(sheet.extent, sheet.anchors.last.extent);
  sheet.animateTo(PlacePage.endAnchor);
  await tester.pumpAndSettle();
}

Future<void> _open(WidgetTester tester, FakeMaps maps) async {
  final store = fakeStore();
  await store.places.put(market);
  await pumpFakeApp(
    tester,
    store: store,
    location: placeLocation(market.id),
    sharedMaps: maps,
  );
  await _expand(tester);
}

void _expectSocialBelowHours(WidgetTester tester) {
  final hours = tester.getRect(find.byType(HoursDisclosure));
  final heading = tester.getRect(find.text('Social'));
  expect(heading.top - hours.bottom, inInclusiveRange(0, 8));
}

void main() {
  testWidgets(
    'Saved wins overlaps and a shared marker alone opens every review',
    (tester) async {
      final map = _MarkerMap();
      final maps = FakeMaps([_food()]);
      addTearDown(maps.dispose);
      final store = fakeStore();
      await store.places.put(market);
      late SparkleMap surface;
      final router = await pumpFakeApp(
        tester,
        store: store,
        map: map,
        sharedMaps: maps,
        mapBody: CardinalMap(
          controller: map,
          prepare: (_, _, _) async => [],
          render: (widget) {
            surface = widget;
            return const SizedBox.expand();
          },
        ),
      );
      // Painting the marker goes through ui.Picture.toImage.
      await tester.runAsync(() async {
        map.ready = Completer<void>();
        maps.setMaps([_food(), demoMap(id: other, title: 'Road trip')]);
        await map.ready.future.timeout(const Duration(seconds: 5));
      });
      await tester.pumpAndSettle();
      final marker =
          ((map.geoJson[sharedSource] as Map)['features'] as List).single;
      final shared = ClickedFeature(
        source: sharedSource,
        tileZ: 14,
        tileX: 0,
        tileY: 0,
        id: BigInt.from(marker['id']),
        lng: market.center.lon,
        lat: market.center.lat,
        properties: const {},
      );
      // A Saved place can overlap a shared POI without sharing its ID.
      const pin = Place(
        id: 'poi:43',
        kind: 'poi',
        name: 'My stop',
        center: LngLat(-123.42, 41.17),
      );
      await store.places.put(pin);
      final saved = ClickedFeature(
        source: savedSource,
        tileZ: 14,
        tileX: 0,
        tileY: 0,
        id: BigInt.one,
        lng: pin.center.lon,
        lat: pin.center.lat,
        properties: {savedPlaceProperty: pin.id},
      );
      // True overlaps come back in layer order. Nearby labels inside
      // the hit radius come after the marker directly under the finger.
      surface.onFeaturesClicked!([saved, shared]);
      await tester.pumpAndSettle();
      expect(router.state.uri.toString(), placeLocation(pin.id));

      surface.onFeaturesClicked!([shared, saved]);
      await tester.pumpAndSettle();
      expect(router.state.uri.toString(), placeLocation(market.id));
      await _expand(tester);
      expect(find.text('Secret picnic spot'), findsOneWidget);
      expect(find.text('Get the mocha'), findsOneWidget);
      expect(find.text('Lunch'), findsOneWidget);
    },
  );
  testWidgets('a slow catalog lookup never holds up a shared review', (
    tester,
  ) async {
    final maps = FakeMaps([demoMap()]);
    addTearDown(maps.dispose);
    final store = fakeStore();
    final geocoder = _AwaitMarket();
    await pumpFakeApp(
      tester,
      store: store,
      sharedMaps: maps,
      location: '/saved',
      offline: geocoder,
    );
    await tap(tester, find.text('Shared maps'));
    await tap(tester, find.text('Forest walk'));
    await tap(tester, find.text('Redwoods'));
    await _expand(tester);
    expect(find.text('Redwoods'), findsOneWidget);
    expect(find.text('Secret picnic spot'), findsOneWidget);
    expect(geocoder.looked, [market.id]);
    expect((await store.places.get(market.id))!.name, isNull);
    geocoder.result.complete(market);
    await tester.pumpAndSettle();
    expect(find.text('Saturday Market'), findsOneWidget);
    expect(find.text('Redwoods'), findsOneWidget); // Alias, next to the note.
    expect(find.text('Open 24 hours'), findsOneWidget);
    expect((await store.places.get(market.id))!.name, market.name);
    expect(geocoder.looked, [market.id]);
    maps.setMaps([]);
    await tester.pumpAndSettle();
    expect(find.text('Redwoods'), findsNothing);
    expect(find.text('Saturday Market'), findsOneWidget);
  });
  testWidgets(
    'an offline selection uses the tapped copy and refreshes a bare pin',
    (tester) async {
      SharedMap selected(double lat) {
        final place = demoPlace(name: 'Trailhead', note: 'Start here');
        place['value']['lat'] = lat;
        return demoMap(id: other, title: 'Hike', places: [place]);
      }

      final hidden = demoMap(visible: false);
      final maps = FakeMaps([hidden, selected(44)]);
      addTearDown(maps.dispose);
      final map = FakeMap();
      final store = fakeStore();
      await store.places.put(
        const Place(id: 'poi:42', kind: 'poi', center: LngLat(-123.42, 40)),
      );
      final router = await pumpFakeApp(
        tester,
        location: sharedMapLocation(other),
        sharedMaps: maps,
        map: map,
        store: store,
        offline: _TrackingGeocoder(),
      );
      await tap(tester, find.text('Trailhead'));
      expect(router.state.uri.toString(), placeLocation(market.id));
      expect(map.subjectBounds?.north, 44);
      expect(store.places.cached(market.id)!.center.lat, 44);
      final info = router.routeInformationParser.restoreRouteInformation(
        router.routerDelegate.currentConfiguration,
      )!;
      expect(jsonEncode(router.state.extra), 'null');
      expect(jsonEncode(info.state), isNot(contains('Trailhead')));
      await _expand(tester);
      expect(find.text('Start here'), findsOneWidget);
      expect(find.text('Secret picnic spot'), findsOneWidget);
      expect(
        tester.getTopLeft(find.text('Trailhead')).dy,
        lessThan(tester.getTopLeft(find.text('Social')).dy),
      );
      maps.setMaps([hidden, selected(45)]);
      await tester.pumpAndSettle();
      expect(store.places.cached(market.id)!.center.lat, 45);
      expect(map.subjectBounds?.north, 45);
      map.clearSubject();
      maps.setMaps([hidden, selected(45.5)]);
      await tester.pumpAndSettle();
      expect(store.places.cached(market.id)!.center.lat, 45.5);
      expect(map.hasSubject, isFalse);
      await store.places.put(market);
      maps.setMaps([hidden, selected(46)]);
      await tester.pumpAndSettle();
      expect(store.places.cached(market.id), market);
      expect(find.text('Saturday Market'), findsOneWidget);
    },
  );

  testWidgets('reselecting a POI on another map keeps its new selection', (
    tester,
  ) async {
    final newPoint = demoPlace(name: 'North trailhead');
    newPoint['value']['lat'] = 45.0;
    final maps = FakeMaps([
      demoMap(visible: false),
      demoMap(id: other, title: 'Hike', places: [newPoint]),
    ]);
    addTearDown(maps.dispose);
    final map = FakeMap();
    await pumpFakeApp(
      tester,
      location: placeLocation(market.id),
      sharedMaps: maps,
      map: map,
      offline: _TrackingGeocoder(),
    );
    expect(map.subjectBounds?.north, market.center.lat);
    openSharedPlace(tester.element(find.byType(PlacePage)), other, market.id);
    await tester.pumpAndSettle();
    expect(map.subjectBounds?.north, 45);
    expect(map.hasSubject, isTrue);
    await _expand(tester);
    expect(
      tester.getTopLeft(find.text('North trailhead')).dy,
      lessThan(tester.getTopLeft(find.text('Social')).dy),
    );
  });
  testWidgets('a restored place recovers when the local maps finish loading', (
    tester,
  ) async {
    final maps = FakeMaps([]);
    addTearDown(maps.dispose);
    final store = fakeStore();
    final geocoder = _TrackingGeocoder();
    await pumpFakeApp(
      tester,
      location: placeLocation(market.id),
      sharedMaps: maps,
      store: store,
      offline: geocoder,
    );
    expect(geocoder.looked, [market.id]);
    expect(store.places.cached(market.id), isNull);
    maps.setMaps([demoMap()]);
    await tester.pumpAndSettle();
    expect(store.places.cached(market.id)?.center, market.center);
    await _expand(tester);
    expect(find.text('Secret picnic spot'), findsOneWidget);
    expect(geocoder.looked, [market.id]);
  });

  testWidgets('hours filled in after opening a pin sit right above Social', (
    tester,
  ) async {
    final maps = FakeMaps([_food()]);
    addTearDown(maps.dispose);
    final store = fakeStore();
    await store.places.put(
      Place(
        id: market.id,
        kind: market.kind,
        name: market.name,
        center: market.center,
      ),
    );
    final geocoder = _AwaitMarket();
    await pumpFakeApp(
      tester,
      store: store,
      sharedMaps: maps,
      location: placeLocation(market.id),
      offline: geocoder,
    );
    expect(find.byType(HoursDisclosure), findsNothing);
    geocoder.result.complete(market);
    await tester.pumpAndSettle();
    _expectSocialBelowHours(tester);
    await _expand(tester);
    _expectSocialBelowHours(tester);
  });
  testWidgets(
    'a public POI collects reviews across maps and lists, even with hidden layers or no note',
    (tester) async {
      final maps = FakeMaps([
        _food(),
        demoMap(
          id: other,
          title: 'Road trip',
          role: 'viewer',
          places: [demoPlace(name: market.name!, note: '', op: '9' * 32)],
        ),
      ]);
      addTearDown(maps.dispose);
      await _open(tester, maps);
      expect(find.text(market.name!), findsOneWidget);
      expect(find.text('Open 24 hours'), findsOneWidget);
      expect(find.text('Social'), findsOneWidget);
      _expectSocialBelowHours(tester);
      expect(find.text('Misty Otter (you)'), findsOneWidget);
      expect(find.text('Sunny Turtle'), findsNWidgets(2));
      expect(find.text('🐢'), findsNWidgets(2));
      expect(find.text('Lunch'), findsOneWidget);
      expect(find.text('Our usual'), findsOneWidget);
      expect(find.text('Get the mocha'), findsOneWidget);
      expect(find.text('Forest walk › Food'), findsOneWidget);
      expect(find.text('Forest walk › Food › Coffee'), findsOneWidget);
      expect(find.text('Road trip'), findsOneWidget);
      expect(find.byTooltip('Shared place options'), findsNWidgets(3));

      maps.setMaps([_food(note: 'Try the matcha')]);
      await tester.pumpAndSettle();
      expect(find.text('Road trip'), findsNothing);
      expect(find.text('Get the mocha'), findsNothing);
      expect(find.text('Try the matcha'), findsOneWidget);
      maps.setMaps([_food(blocked: true)]);
      await tester.pumpAndSettle();
      expect(find.text('Sunny Turtle'), findsNothing);
      expect(find.text('Try the matcha'), findsNothing);
      expect(find.text('Our usual'), findsNothing);
      expect(find.text('Lunch'), findsOneWidget);
      maps.setMaps([]);
      await tester.pumpAndSettle();
      expect(find.text('Social'), findsNothing);
      expect(find.text('Add to shared map'), findsNothing);
      expect(find.text(market.name!), findsOneWidget);
    },
  );

  testWidgets(
    'an empty review links to the exact nested list and reopens at minimum',
    (tester) async {
      final maps = FakeMaps([_food(note: '', role: 'viewer')]);
      addTearDown(maps.dispose);
      await _open(tester, maps);
      expect(find.text('Add to shared map'), findsNothing);
      await tap(tester, find.text('Forest walk › Food › Coffee'));
      expect(
        tester.widget<SharedMapPage>(find.byType(SharedMapPage)).listId,
        child,
      );
      expect(find.byTooltip('Add to list'), findsNothing);
      expect(find.text('Our usual'), findsOneWidget);
      expect(find.text('Lunch'), findsNothing);
      expect(find.byTooltip('Share map'), findsNothing);
      expect(find.byTooltip('List options'), findsOneWidget);
      await tap(tester, find.byTooltip('List options'));
      expect(find.textContaining('Report'), findsOneWidget);
      await tap(tester, find.text('Report list'));
      await tap(tester, find.text('Impersonation'));
      expect(maps.actions.single, {
        'action': 'report',
        'op': child,
        'reason': 'impersonation',
      });
      expect(find.text('Report queued for delivery.'), findsOneWidget);
      await tester.pump(const Duration(seconds: 5));
      await tester.pumpAndSettle();
      await tap(tester, find.text('Our usual'));
      await _expand(tester);
      await tap(tester, find.byTooltip('Shared place options').last);
      expect(find.text('Edit place'), findsNothing);
      expect(find.text('Report'), findsOneWidget);
      expect(find.textContaining('Report list'), findsNothing);
      expect(find.text('Report member'), findsNothing);
      expect(find.text('Report place'), findsNothing);
      await tap(tester, find.text('Report'));
      expect(find.text('Report map'), findsOneWidget);
      await tap(tester, find.text('Cancel'));
      expect(find.text('Report map'), findsNothing);
      expect(maps.actions, hasLength(1));
    },
  );

  testWidgets(
    'save feedback clears the restored place sheet after both pickers close',
    (tester) async {
      final maps = FakeMaps([demoMap(hasPlace: false)]);
      addTearDown(maps.dispose);
      await _open(tester, maps);
      final sheet = _sheet(tester);
      sheet.animateWithin(sheet.ranges.single.range, .6);
      await tester.pumpAndSettle();
      final height = sheet.extent;
      expect(height, inExclusiveRange(appScreen.height / 2, appScreen.height));
      await tap(tester, find.text('Add to shared map'));
      await tap(tester, find.text('Forest walk'));
      sheet.animateTo(const SheetAnchor.full());
      await tester.pumpAndSettle();
      expect(sheet.extent, greaterThan(height));
      await tester.tap(find.text('Add'));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      expect(sheet.isTransitioning, isTrue);
      expect(find.text('Added to shared map.'), findsNothing);
      await tester.pumpAndSettle();
      expect(sheet.extent, closeTo(height, 1));
      expect(find.text('Added to shared map.'), findsOneWidget);
      expect(
        snackBarRect(tester).bottom,
        closeTo(appScreen.height - height - 8, 1),
      );
    },
  );

  testWidgets(
    'an editor changes one review, then adds the POI to another list',
    (tester) async {
      final maps = FakeMaps([_food()]);
      addTearDown(maps.dispose);
      await _open(tester, maps);
      await tap(tester, find.byTooltip('Shared place options').last);
      await tap(tester, find.text('Edit place'));
      expect(
        tester.widget<TextField>(find.byType(TextField).last).controller!.text,
        'Get the mocha',
      );
      await tester.enterText(find.byType(TextField).last, 'My favorite');
      await tap(tester, find.text('Save').last);
      final edit = maps.actions.single;
      expect(edit['action'], 'update');
      expect(edit['list'], child);
      expect(edit['place']['id'], market.id);
      expect(edit['place']['note'], 'My favorite');
      await tap(tester, find.text('Add to shared map'));
      await tap(tester, find.text('Forest walk'));
      expect(find.text('Choose a list'), findsOneWidget);
      expect(find.textContaining('Already in this list'), findsNWidgets(2));
      expect(
        tester
            .widget<ListTile>(find.widgetWithText(ListTile, 'Coffee'))
            .enabled,
        isFalse,
      );
      await tap(tester, find.text('Picnics'));
      expect(find.textContaining('41.17'), findsNothing);
      expect(
        tester.widget<TextField>(find.byType(TextField).last).controller!.text,
        isEmpty,
      );
      await tester.enterText(find.byType(TextField).last, 'Grab a sandwich');
      await tap(tester, find.text('Add'));
      expect(find.text('Added to shared map.'), findsOneWidget);
      expect(
        snackBarRect(tester).bottom,
        closeTo(appScreen.height - appNavigationBar - 8, 1),
      );
      final add = maps.actions.last;
      expect(add['action'], 'add');
      expect(add['list'], cousin);
      expect(add['place']['id'], market.id);
      expect(add['place']['name'], market.name);
      expect(add['place']['note'], 'Grab a sandwich');
    },
  );

  testWidgets(
    'a list freed by another editor can be picked without reopening the form',
    (tester) async {
      final maps = FakeMaps([_food()]);
      addTearDown(maps.dispose);
      await _open(tester, maps);
      await tap(tester, find.text('Add to shared map'));
      await tap(tester, find.text('Forest walk'));
      final coffee = find.widgetWithText(ListTile, 'Coffee');
      expect(tester.widget<ListTile>(coffee).enabled, isFalse);
      maps.setMaps([
        demoMap(
          lists: [
            demoList(parent, 'Food'),
            demoList(child, 'Coffee', parent: parent),
          ],
          places: [demoPlace(list: parent)],
        ),
      ]);
      await tester.pumpAndSettle();
      expect(tester.widget<ListTile>(coffee).enabled, isTrue);
      await tap(tester, coffee);
      await tap(tester, find.text('Add'));
      expect(maps.actions.single['list'], child);
      expect(maps.actions.single['action'], 'add');
    },
  );
  testWidgets(
    'the list manager creates children and prevents moving a list inside itself or a descendant',
    (tester) async {
      final maps = FakeMaps([_food()]);
      addTearDown(maps.dispose);
      await pumpFakeApp(tester, location: '/saved', sharedMaps: maps);
      await tap(tester, find.text('Shared maps'));
      await tap(tester, find.text('Forest walk'));
      await tap(tester, find.text('Food'));
      expect(find.text('Coffee'), findsOneWidget);
      await tap(tester, find.byTooltip('Add to list'));
      await tap(tester, find.text('New list'));
      await tester.enterText(find.byType(TextField), 'Dinner');
      await tap(tester, find.text('Create'));
      expect(maps.actions.single, {
        'action': 'create_list',
        'parent': parent,
        'name': 'Dinner',
      });
      expect(find.byTooltip('Share map'), findsOneWidget);
      expect(find.byTooltip('List options'), findsOneWidget);
      await tap(tester, find.byTooltip('List options'));
      await tap(tester, find.text('Move list'));
      for (final name in ['Forest walk', 'Food', 'Coffee']) {
        expect(
          tester
              .widget<ListTile>(find.widgetWithText(ListTile, name).first)
              .enabled,
          isFalse,
        );
      }
      await tap(tester, find.text('Picnics'));
      expect(maps.actions.last, {
        'action': 'move_list',
        'id': parent,
        'parent': cousin,
      });
    },
  );

  test('only canonical public IDs resolve across maps', () {
    for (final id in ['poi:42', 'wof:123', 'poi:18446744073709551615']) {
      expect(sharedSheetId(mapId, id), id);
    }
    for (final id in [
      'poi:0',
      'poi:00',
      'poi:18446744073709551616',
      'wof:-1',
      'poi:1?foo',
      'local:home',
      'pin-123',
    ]) {
      final key = sharedSheetId(mapId, id);
      expect(isSharedPoint(key), isTrue);
      expect(key, isNot(contains(id)));
      expect(key, isNot(sharedSheetId(other, id)));
    }
  });

  testWidgets(
    'a shared pin cannot select a private local place or query the geocoder',
    (tester) async {
      const id = 'local:home';
      final store = fakeStore();
      await store.places.put(
        const Place(
          id: id,
          kind: 'poi',
          center: LngLat(-81, 34),
          name: 'Private home',
        ),
      );
      final maps = FakeMaps([
        demoMap(places: [demoPlace(id: id)]),
      ]);
      addTearDown(maps.dispose);
      final geocoder = _TrackingGeocoder();
      await pumpFakeApp(
        tester,
        store: store,
        sharedMaps: maps,
        location: '/saved',
        offline: geocoder,
        online: geocoder,
      );
      await tap(tester, find.text('Shared maps'));
      await tap(tester, find.text('Forest walk'));
      await tap(tester, find.text('Redwoods'));
      await _expand(tester);
      expect(find.text('Private home'), findsNothing);
      expect(find.text('Redwoods'), findsOneWidget);
      expect(find.text('Secret picnic spot'), findsOneWidget);
      expect(geocoder.looked, isEmpty);
      maps.setMaps([
        demoMap(
          places: [demoPlace(id: id, name: 'Old growth')],
        ),
      ]);
      await tester.pumpAndSettle();
      expect(find.text('Old growth'), findsOneWidget);
      expect(find.text('Redwoods'), findsNothing);
      maps.setMaps([]);
      await tester.pumpAndSettle();
      expect(find.text('Old growth'), findsNothing);
      expect(find.text('Secret picnic spot'), findsNothing);
    },
  );
}

class _MarkerMap extends FakeMap {
  // Construct in the real async zone that receives the painter callback.
  late final Completer<void> ready;
  @override
  void setGeoJson(String source, Object geojson) {
    super.setGeoJson(source, geojson);
    if (source == sharedSource &&
        ((geojson as Map)['features'] as List).isNotEmpty &&
        !ready.isCompleted) {
      ready.complete();
    }
  }
}

class _AwaitMarket extends _TrackingGeocoder {
  final result = Completer<Place?>();
  @override
  Future<Place?> place(String id, {String? lang, Future<void>? abort}) {
    looked.add(id);
    return result.future;
  }
}

class _TrackingGeocoder extends FakeGeocoder {
  final looked = <String>[];
  @override
  Future<Place?> place(String id, {String? lang, Future<void>? abort}) async {
    looked.add(id);
    return null;
  }
}
