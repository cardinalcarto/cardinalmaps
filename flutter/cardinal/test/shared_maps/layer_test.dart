import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:cardinal/map/overlays.dart';
import 'package:cardinal/map/saved_layer.dart';
import 'package:cardinal/map/shared_layer.dart';
import 'package:cardinal/shared_maps/open_place.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sparkle/sparkle.dart';

import '../fakes/fake_app.dart' show fakeStore;
import '../fakes/fake_map.dart';
import 'fake_maps.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  test(
    'any visible Saved copy displaces the shared marker for the same POI',
    () async {
      final store = fakeStore();
      final map = FakeMap();
      final maps = FakeMaps([demoMap(), demoMap(id: '7' * 32)]);
      final overlays = MapOverlays();
      SpriteImageInput image(String name) => SpriteImageInput(
        name: name,
        pixels: Uint8List(4),
        width: 1,
        height: 1,
        pixelRatio: 1,
      );
      final shared = SharedMapLayer(
        maps: maps,
        map: map,
        overlays: overlays,
        pixelRatio: 1,
        painter: (_) async => image('pin'),
      )..start();
      final saved = SavedMapLayer(
        store: store.saved,
        map: map,
        overlays: overlays,
        onShownIds: shared.preferSaved,
        painter: (emoji, {required dark}) async =>
            image(markerName(emoji, dark: dark)),
      )..start();
      addTearDown(() {
        saved.dispose();
        shared.dispose();
        maps.dispose();
        overlays.dispose();
      });
      List features(String source) =>
          (map.geoJson[source] as Map)['features'] as List;
      await store.places.put(
        const Place(
          id: 'poi:42',
          kind: 'poi',
          name: 'Redwoods',
          center: LngLat(-122, 46),
        ),
      );
      await pumpEventQueue();
      final original = BigInt.from(features(sharedSource).single['id']);
      await store.saved.savePlace('poi:42');
      final copy = (await store.saved.watch().first).allPlaces.single;
      await pumpEventQueue();
      expect(features(sharedSource), isEmpty);
      expect(shared.hit(original), isNull);
      expect(
        features(savedSource).single['properties']['icon'],
        markerName(null),
      );
      await store.saved.edit(copy, name: 'My picnic spot');
      await pumpEventQueue();
      expect(features(sharedSource), isEmpty);
      expect(shared.hit(original), isNull);
      expect(
        features(savedSource).single['properties']['name'],
        'My picnic spot',
      );
      await store.saved.edit(copy, name: '', emoji: '🌲');
      await pumpEventQueue();
      expect(features(sharedSource), isEmpty);
      expect(
        features(savedSource).single['properties']['icon'],
        markerName('🌲'),
      );
      await store.saved.setShown(copy, false);
      await pumpEventQueue();
      expect(features(sharedSource), hasLength(1));
      expect(features(savedSource), isEmpty);
      final restore = overlays.hide();
      await store.saved.setShown(copy, true);
      await pumpEventQueue();
      restore();
      await pumpEventQueue();
      expect(features(sharedSource), isEmpty);
      await store.saved.edit(copy, name: '');
      await pumpEventQueue();
      expect(features(sharedSource), isEmpty);
      expect(
        features(savedSource).single['properties']['icon'],
        markerName(null),
      );
      await store.saved.delete([copy]);
      await pumpEventQueue();
      expect(features(savedSource), isEmpty);
      expect(features(sharedSource), hasLength(1));
      expect(shared.hit(original), isNull);

      // Saving a non-public point uses this map's local place-sheet key.
      const point = 'pin-1';
      final id = sharedSheetId(mapId, point);
      maps.setMaps([
        demoMap(places: [demoPlace(id: point)]),
      ]);
      await store.places.put(
        Place(id: id, kind: pointPlaceKind, center: const LngLat(-122, 46)),
      );
      await store.saved.savePlace(id);
      await pumpEventQueue();
      expect(features(savedSource), hasLength(1));
      expect(features(sharedSource), isEmpty);
      maps.setMaps([
        demoMap(
          id: '7' * 32,
          places: [demoPlace(id: point)],
        ),
      ]);
      expect(features(sharedSource), hasLength(1));
    },
  );

  test(
    'temporary IDs resolve locally and stale hits never open a hidden place',
    () async {
      final map = FakeMap();
      final maps = FakeMaps([demoMap()]);
      final overlays = MapOverlays();
      final painting = Completer<SpriteImageInput>();
      final layer = SharedMapLayer(
        maps: maps,
        map: map,
        overlays: overlays,
        pixelRatio: 1,
        painter: (_) => painting.future,
      )..start();
      addTearDown(() {
        layer.dispose();
        maps.dispose();
        overlays.dispose();
      });
      final show = overlays.hide();
      List features() => (map.geoJson[sharedSource] as Map)['features'] as List;
      painting.complete(
        SpriteImageInput(
          name: 'pin',
          pixels: Uint8List(4),
          width: 1,
          height: 1,
          pixelRatio: 1,
        ),
      );
      await Future<void>.delayed(Duration.zero);
      expect(features(), isEmpty);
      show();
      expect(features().single['geometry']['coordinates'], [-123.42, 41.17]);
      final id = BigInt.from(features().single['id']);
      expect(id, greaterThan(BigInt.zero));
      expect(layer.hit(id), (map: mapId, list: null, place: 'poi:42'));
      final data = jsonEncode(features());
      for (final secret in [
        mapId,
        me,
        them,
        'poi:42',
        'Redwoods',
        'Secret',
        'picnic',
        'Forest',
        'friend',
      ]) {
        expect(data, isNot(contains(secret)));
      }
      maps.setMaps([demoMap(role: 'viewer')]);
      expect(layer.hit(id), (map: mapId, list: null, place: 'poi:42'));
      expect(BigInt.from(features().single['id']), id);
      maps.setMaps([demoMap(visible: false)]);
      expect(features(), isEmpty);
      expect(layer.hit(id), isNull);
      maps.setMaps([demoMap()]);
      expect(features(), hasLength(1));
      expect(layer.hit(id), isNull);
      final folder = 'd' * 32;
      final other = '7' * 32;
      final group = demoMap(
        lists: [demoList(folder, 'Cafés')],
        places: [
          demoPlace(list: folder),
          demoPlace(op: 'e' * 32),
        ],
      );
      maps.setMaps([group, demoMap(id: other)]);
      final nested = BigInt.from(features().single['id']);
      expect(layer.hit(nested), (map: mapId, list: folder, place: 'poi:42'));
      final mixed = demoMap(
        visible: null,
        lists: [demoList(folder, 'Cafés', visible: false)],
        places: [
          demoPlace(list: folder, visible: false),
          demoPlace(op: 'e' * 32, visible: true),
          demoPlace(id: 'poi:43', visible: false),
        ],
      );
      maps.setMaps([mixed, demoMap(id: other)]);
      expect(layer.hit(nested), isNull);
      final root = BigInt.from(features().single['id']);
      expect(layer.hit(root), (map: mapId, list: null, place: 'poi:42'));
      maps.setMaps([demoMap(id: other)]);
      expect(layer.hit(root), isNull);
      final replacement = BigInt.from(features().single['id']);
      expect(layer.hit(replacement), (map: other, list: null, place: 'poi:42'));
      await maps.block(them);
      expect(features(), isEmpty);
      expect(layer.hit(replacement), isNull);
      maps.setMaps([demoMap()]);
      expect(features(), hasLength(1));
      layer.dispose();
      overlays.hide();
      final reattached = SharedMapLayer(
        maps: maps,
        map: map,
        overlays: overlays,
        pixelRatio: 1,
      )..start();
      addTearDown(reattached.dispose);
      expect(features(), isEmpty);
    },
  );
}
