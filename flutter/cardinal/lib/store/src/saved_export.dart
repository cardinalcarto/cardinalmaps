import 'dart:convert';

import 'package:collection/collection.dart';
import 'package:drift/drift.dart';
import 'package:flutter/foundation.dart' show compute;

import 'database.dart';

/// Read one consistent snapshot, including full place records even when the
/// same place was saved in many lists. Leave unrelated cache rows and access
/// times alone. Encoding large geometries can run after the transaction ends.
Future<Uint8List> exportSavedPlaces(CardinalDatabase db) async {
  final snapshot = await db.transaction(() async {
    final ids = db.selectOnly(db.savedPlaces)
      ..addColumns([db.savedPlaces.placeId]);
    final places = db.select(db.places)..where((p) => p.id.isInQuery(ids));
    return (
      lists: await db.select(db.savedLists).get(),
      entries: await db.select(db.savedPlaces).get(),
      places: await places.get(),
    );
  });
  return compute(_encode, snapshot);
}

/// See docs/saved-places-v1.schema.json. Standard GeoJSON readers can plot
/// every center, including saved places with no known shape.
Uint8List _encode(
  ({
    List<SavedListRow> lists,
    List<SavedPlaceRow> entries,
    List<PlaceRow> places,
  })
  snapshot,
) {
  final copies = groupBy(snapshot.entries, (entry) => entry.placeId);
  if (copies.length != snapshot.places.length) {
    throw StateError('Missing place data for saved entries');
  }

  // Decode one place's stored JSON at a time. Large boundary geometries
  // need not all be materialized together.
  Object feature(Object? row) {
    final place = row as PlaceRow;
    return {
      'type': 'Feature',
      'id': place.id,
      'geometry': {
        'type': 'Point',
        'coordinates': [place.centerLon, place.centerLat],
      },
      'properties': {
        'kind': place.kind,
        'name': place.name,
        'countryCode': place.countryCode,
        'version': place.version,
        'osmType': place.osmType,
        'osmId': place.osmId?.toString(),
        'bounds': place.bboxWest == null
            ? null
            : [
                place.bboxWest,
                place.bboxSouth,
                place.bboxEast,
                place.bboxNorth,
              ],
        'shape': _decode(place.shape),
        'address': _decode(place.address),
        'admins': _decode(place.admins),
        'tags': jsonDecode(place.tags),
        'updatedAt': place.updatedAt.toUtc().toIso8601String(),
        'accessedAt': place.accessedAt.toUtc().toIso8601String(),
        'entries': [
          for (final entry in copies[place.id]!)
            {
              'id': entry.id,
              'listId': entry.listId,
              'customName': entry.name,
              'note': entry.note,
              'emoji': entry.emoji,
              'pinned': entry.pinned,
              'shownOnMap': entry.shownOnMap,
              'position': entry.position,
              'savedAt': entry.savedAt.toUtc().toIso8601String(),
            },
        ],
      },
    };
  }

  final bytes = JsonUtf8Encoder(null, feature).convert({
    'type': 'FeatureCollection',
    'cardinalSavedPlacesVersion': 1,
    'lists': [
      for (final list in snapshot.lists)
        {
          'id': list.id,
          'parentId': list.parentId,
          'name': list.name,
          'note': list.note,
          'position': list.position,
          'shownOnMap': list.shownOnMap,
        },
    ],
    'features': snapshot.places,
  });
  return bytes is Uint8List ? bytes : Uint8List.fromList(bytes);
}

Object? _decode(String? value) => value == null ? null : jsonDecode(value);
