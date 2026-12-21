// Screenshots of a place's card, for review: see `render.dart`. For each platform and
// theme, a well-mapped café at its glance and at full height, scrolled through; and
// a sparse restaurant, a viewpoint, a charger, a gas station and All tags.
import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/place/place_hours.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../place/samples.dart' as samples;
import 'render.dart';

/// The mock's clock: Thursday 3 December 2026, 2:10 PM.
DateTime _clock() => DateTime(2026, 12, 3, 14, 10);

Place _place(String id, Map<String, String> tags) => Place(
  id: id,
  kind: 'poi',
  version: 3,
  name: tags['name'],
  center: const LngLat(-122.3, 47.6),
  address: tags['addr:street'] == null
      ? null
      : Address(
          housenumber: tags['addr:housenumber'],
          street: tags['addr:street'],
          postcode: tags['addr:postcode'],
        ),
  admins: const [
    AdminRef(id: 'wof:1', placetype: 'locality', name: 'Seattle'),
    AdminRef(
      id: 'wof:2',
      placetype: 'region',
      name: 'Washington',
      abbreviation: 'WA',
    ),
  ],
  tags: tags,
  osm: const OsmElement(OsmType.node, 1695212221),
);

SheetController _sheet(WidgetTester tester) =>
    SheetScaffold.controllerOf(tester.element(find.byType(PlacePage).last));

void main() {
  setUpAll(loadRenderFonts);

  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    for (final brightness in Brightness.values) {
      final os = platform == TargetPlatform.iOS ? 'ios' : 'android';
      final name = '$os-${brightness.name}';

      testWidgets('$name café', (tester) async {
        final store = fakeStore();
        await store.places.put(_place('poi:1', samples.wayward));
        await pumpFakeApp(
          tester,
          store: store,
          platform: platform,
          brightness: brightness,
          clock: _clock,
          size: const Size(400, 860),
          location: placeLocation('poi:1'),
        );
        await screenshot(tester, 'place-$name-1-glance');
        _sheet(tester).animateTo(PlacePage.endAnchor);
        await screenshot(tester, 'place-$name-2-full');
        await tester.tap(find.byType(HoursDisclosure));
        await screenshot(tester, 'place-$name-hours');
        await tester.drag(find.byType(HoursWeek), const Offset(0, -500));
        await screenshot(tester, 'place-$name-3-scrolled');
        await tester.drag(find.text('Contact'), const Offset(0, -700));
        await screenshot(tester, 'place-$name-4-end');
      });
    }
  }

  for (final (os, platform, brightness) in [
    ('android', TargetPlatform.android, Brightness.light),
    ('ios', TargetPlatform.iOS, Brightness.dark),
  ]) {
    for (final (slug, tags) in [
      ('sparse', samples.elSombrero),
      ('viewpoint', samples.viewpoint),
      ('charger', samples.supercharger),
      ('fuel', samples.chevron),
      ('tower', samples.waterTower),
    ]) {
      testWidgets('$os $slug', (tester) async {
        final store = fakeStore();
        await store.places.put(_place('poi:1', tags));
        await pumpFakeApp(
          tester,
          store: store,
          platform: platform,
          brightness: brightness,
          clock: _clock,
          size: const Size(400, 860),
          location: placeLocation('poi:1'),
        );
        _sheet(tester).animateTo(PlacePage.endAnchor);
        await screenshot(tester, 'place-$os-$slug');
      });
    }

    testWidgets('$os all tags', (tester) async {
      final store = fakeStore();
      await store.places.put(_place('poi:1', samples.wayward));
      await pumpFakeApp(
        tester,
        store: store,
        platform: platform,
        brightness: brightness,
        clock: _clock,
        size: const Size(400, 860),
        location: placeTagsLocation('poi:1'),
      );
      await screenshot(tester, 'place-$os-tags');
    });
  }
}
