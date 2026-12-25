import 'dart:convert';
import 'dart:io';

import 'package:cardinal/store/src/database.dart' show PlaceRow;
import 'package:cardinal/store/store.dart';
import 'package:drift/native.dart';
import 'package:flutter_test/flutter_test.dart';

typedef _Json = Map<String, dynamic>;

void main() {
  late CardinalDatabase db;
  late Store store;

  setUp(() {
    db = CardinalDatabase(NativeDatabase.memory());
    store = Store(db);
  });
  tearDown(() => store.close());

  Future<_Json> export() async =>
      jsonDecode(utf8.decode(await store.saved.exportJson())) as _Json;

  test('an empty collection still has a version and both arrays', () async {
    expect(await export(), {
      'type': 'FeatureCollection',
      'cardinalSavedPlacesVersion': 1,
      'lists': [],
      'features': [],
    });
  });

  test(
    'the v1 example restores into an empty database and round trips',
    () async {
      final file = File('../../docs/saved-places-v1.example.json');
      final example = jsonDecode(await file.readAsString()) as _Json;
      await _restoreExample(db, example);
      final tree = await store.saved.watch().first;
      expect(tree.listsIn(1).map((l) => l.name), ['Later', 'Breakfast']);
      expect(tree.shownState(4), isFalse);
      expect(tree.pinned.single.customName, 'Coffee');
      expect(tree.placesIn(null).first.place.isDroppedPin, isTrue);
      expect(tree.placesIn(3).single.note, 'Try the waffles');
      expect(tree.copiesOf('poi:123'), hasLength(2));

      final before = await db.select(db.places).get();
      final actual = await export();
      expect(
        actual.remove('features'),
        unorderedEquals(example.remove('features')),
      );
      expect(actual, example);
      expect(await db.select(db.places).get(), before);
      final poi = (await store.places.get('poi:123'))!;
      expect(poi.osm, const OsmElement(OsmType.way, 12345678901));
      expect(poi.center, const LngLat(-122.32, 47.61));
      expect(poi.shape!['type'], 'Polygon');
    },
  );

  test('reads the latest saved records and excludes unsaved history', () async {
    final recent = pointPlace(const LngLat(1, 2), name: 'Private search');
    await store.places.put(recent);
    await store.recentSearches.record(recent);
    await store.saved.savePlace(recent.id);
    await store.saved.setLocations(recent.id, {});

    const place = Place(id: 'local:1', kind: 'poi', center: LngLat(2, 3));
    await store.places.put(place);
    await store.saved.savePlace(place.id);
    await store.places.put(
      const Place(
        id: 'local:1',
        kind: 'poi',
        center: LngLat(2, 3),
        tags: {'name:ja': '公園'},
        address: Address(street: 'Park Ave'),
        matchedAddress: Address(street: 'Search only'),
      ),
    );

    final feature = ((await export())['features'] as List).single as _Json;
    expect(feature['id'], place.id);
    final properties = feature['properties'] as _Json;
    expect(properties['tags'], {'name:ja': '公園'});
    expect(properties['address']['street'], 'Park Ave');
    expect(properties.containsKey('matchedAddress'), isFalse);
  });
}

// Rebuild the documented example using only the exported fields. The example
// lists parents first. A general importer would also need to order and validate
// arbitrary input and handle conflicts with existing data.
Future<void> _restoreExample(CardinalDatabase db, _Json example) async {
  String? encode(Object? value) => value == null ? null : jsonEncode(value);
  for (final list in example['lists'] as List) {
    await db.into(db.savedLists).insert(SavedListRow.fromJson(list));
  }
  for (final feature in example['features'] as List) {
    final p = feature['properties'] as _Json;
    final center = feature['geometry']['coordinates'] as List;
    final bounds = p['bounds'] as List?;
    final place = PlaceRow(
      id: feature['id'],
      kind: p['kind'],
      name: p['name'],
      centerLon: center[0],
      centerLat: center[1],
      countryCode: p['countryCode'],
      version: p['version'],
      osmType: p['osmType'],
      osmId: p['osmId'] == null ? null : int.parse(p['osmId']),
      bboxWest: bounds?[0],
      bboxSouth: bounds?[1],
      bboxEast: bounds?[2],
      bboxNorth: bounds?[3],
      shape: encode(p['shape']),
      address: encode(p['address']),
      admins: encode(p['admins']),
      tags: jsonEncode(p['tags']),
      updatedAt: DateTime.parse(p['updatedAt']),
      accessedAt: DateTime.parse(p['accessedAt']),
    );
    await db.into(db.places).insert(place);
    for (final entry in p['entries'] as List) {
      await db
          .into(db.savedPlaces)
          .insert(
            SavedPlaceRow(
              id: entry['id'],
              placeId: place.id,
              listId: entry['listId'],
              name: entry['customName'],
              note: entry['note'],
              emoji: entry['emoji'],
              pinned: entry['pinned'],
              shownOnMap: entry['shownOnMap'],
              position: entry['position'],
              savedAt: DateTime.parse(entry['savedAt']),
            ),
          );
    }
  }
}
