import 'dart:async';
import 'dart:typed_data';

import 'package:cardinal/explore/explore.dart';
import 'package:cardinal/explore/inventory.dart';
import 'package:cardinal/offline/downloads/geometry.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geocoder/geocoder.dart' as rust;
import 'package:sparkle/offline.dart' as sparkle;

sparkle.BasemapTile tile(sparkle.BasemapTileKey k) =>
    sparkle.BasemapTile(z: k.z, x: k.x, y: k.y, data: Uint8List(1));

class FakeWindow extends Fake implements rust.ExploreWindow {
  FakeWindow([this.rows = const []]);

  final ExplorePlaces rows;
  List<rust.ExploreMatch>? hits;
  List<String>? selected;

  @override
  Future<List<rust.ExploreMatch>?> search({
    required List<String> chips,
    required BigInt limit,
    Float64List? focus,
  }) async {
    selected = chips;
    return hits;
  }

  @override
  Future<ExplorePlaces> inventory() async => rows;
}

void main() {
  const GeoRect near = (west: 0.001, south: 0.001, east: 0.01, north: 0.01);

  test(
    'downloaded coverage only constrains offline Explore searches',
    () async {
      final mode = OfflineMode.fixed(false);
      addTearDown(mode.dispose);
      var reads = 0;
      final source = ExploreSource(
        offlineMode: mode,
        inventory: ExploreInventory(
          basemap: () async {
            reads++;
            return 'downloaded';
          },
          viewport: () => near,
          load: (_, keys) async => keys.map(tile).toList(),
          decode: (_, _) async => FakeWindow(),
        ),
      );
      expect((await source.context({})).viewport, isNull);
      expect(await source.results(['coffee']), isNull);
      expect(reads, 0);
      await mode.set(true);
      expect((await source.context({})).viewport, isEmpty);
      await mode.set(false);
      expect((await source.context({})).viewport, isNull);
      expect(reads, 1);
    },
  );

  test('one snapshot yields suggestions and tap-compatible places', () async {
    final window = FakeWindow([
      {'amenity': 'cafe'},
    ]);
    var reads = 0;
    final inventory = ExploreInventory(
      basemap: () async => 'download',
      viewport: () => near,
      load: (_, keys) async => keys.map(tile).toList(),
      decode: (_, _) async {
        reads++;
        return window;
      },
    );
    final mode = OfflineMode.fixed(true);
    addTearDown(mode.dispose);
    final source = ExploreSource(offlineMode: mode, inventory: inventory);
    expect((await source.context({})).viewport, window.rows);
    expect((await source.results(['coffee']))!.message, contains('Update'));
    window.hits = [];
    expect(
      (await source.results(['coffee']))!.message,
      contains('No matching'),
    );
    window.hits = [
      rust.ExploreMatch(
        id: BigInt.from(101),
        x: 8192,
        y: 8191,
        lon: .005,
        lat: .005,
        layer: 'poi',
        properties: const {
          'name': 'Coffee House',
          'cardinal:version': '4',
          'cardinal:indoor': 'no',
          'cardinal:explore': '1',
          'amenity': 'cafe',
          'addr:street': 'Pine St',
        },
      ),
    ];
    final results = (await source.results(['coffee', 'wifi']))!;
    expect(window.selected, ['coffee', 'wifi']);
    expect(results.message, isNull);
    final place = results.places.single;
    expect(place.id, 'poi:101');
    expect(place.version, 4);
    expect(place.name, 'Coffee House');
    expect(place.address?.street, 'Pine St');
    expect(place.tags['indoor'], 'no');
    expect(place.tags.containsKey('cardinal:explore'), isFalse);
    expect(reads, 1);
  });

  test(
    'only complete views are cached and a new release invalidates them',
    () async {
      var path = 'release-a';
      var reads = 0;
      var view = near;
      final inventory = ExploreInventory(
        basemap: () async => path,
        viewport: () => view,
        load: (source, keys) async {
          expect(source, path);
          expect(keys, [const sparkle.BasemapTileKey(z: 14, x: 8192, y: 8191)]);
          reads++;
          return reads == 1 ? [] : keys.map(tile).toList();
        },
        decode: (bounds, tiles) async {
          expect(bounds, view);
          expect(tiles, hasLength(1));
          return FakeWindow();
        },
      );
      expect(await inventory.read(), isNull);
      expect(await inventory.read(), isEmpty);
      expect(await inventory.read(), isEmpty);
      expect(reads, 2);
      path = 'release-b';
      expect(await inventory.read(), isEmpty);
      view = (west: 0.002, south: 0.001, east: 0.01, north: 0.01);
      expect(await inventory.read(), isEmpty);
      expect(reads, 4);
    },
  );

  test(
    'partial or repeated keys never stand in for coverage across the date line',
    () async {
      var reads = 0;
      var decodes = 0;
      final inventory = ExploreInventory(
        basemap: () async => 'map',
        viewport: () =>
            (west: 179.999, south: 0.001, east: -179.999, north: 0.01),
        load: (_, keys) async {
          expect(keys.map((k) => k.x), [16383, 0]);
          reads++;
          return switch (reads) {
            1 => [tile(keys.first)],
            2 => [tile(keys.first), tile(keys.first)],
            _ => keys.map(tile).toList(),
          };
        },
        decode: (_, _) async {
          decodes++;
          return FakeWindow([
            {'subclass': 'playground'},
            {'subclass': 'playground', 'leisure': 'park'},
          ]);
        },
      );
      expect(await inventory.read(), isNull);
      expect(await inventory.read(), isNull);
      expect(await inventory.read(), [
        {'leisure': 'playground'},
        {'leisure': 'park'},
      ]);
      expect(decodes, 1);
    },
  );

  test(
    'an unavailable basemap and a wide view do not touch tile storage',
    () async {
      String? path;
      var reads = 0;
      final inventory = ExploreInventory(
        basemap: () async => path,
        viewport: () => (west: -1.0, south: -1.0, east: 1.0, north: 1.0),
        load: (_, _) async {
          reads++;
          return [];
        },
      );
      expect(await inventory.read(), isNull);
      expect(
        (await inventory.search(['coffee'])).message,
        contains('downloaded'),
      );
      path = 'release';
      expect(await inventory.read(), isNull);
      expect(reads, 0);
    },
  );

  test('decode failure is unknown and recoverable', () async {
    var attempts = 0;
    final inventory = ExploreInventory(
      basemap: () async => 'map',
      viewport: () => near,
      load: (_, keys) async => keys.map(tile).toList(),
      decode: (_, _) async {
        attempts++;
        if (attempts == 1) throw const FormatException();
        return FakeWindow();
      },
    );
    expect(await inventory.read(), isNull);
    expect(await inventory.read(), isEmpty);
    expect(attempts, 2);
  });

  test('a stale miss cannot evict the snapshot after a pan', () async {
    var view = near;
    final started = Completer<void>();
    final stale = Completer<List<sparkle.BasemapTile>>();
    var reads = 0;
    final inventory = ExploreInventory(
      basemap: () async => 'map',
      viewport: () => view,
      load: (_, keys) async {
        if (++reads == 1) {
          started.complete();
          return stale.future;
        }
        return keys.map(tile).toList();
      },
      decode: (_, _) async => FakeWindow(),
    );
    final first = inventory.read();
    await started.future;
    view = (west: 0.002, south: 0.001, east: 0.01, north: 0.01);
    expect(await inventory.read(), isEmpty);
    stale.complete([]);
    expect(await first, isNull);
    expect(await inventory.read(), isEmpty);
    expect(reads, 2);
  });
}
