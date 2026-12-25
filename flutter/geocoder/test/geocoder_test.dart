// Extracts two real tiles (north Seattle, from the Washington release) with the host build of
// `geocoder_flutter`.
//
// Build the library first, from `crates/`:
//
//   cargo build --release -p geocoder_flutter
//
// then run `timeout 45 flutter test --timeout 10s` here (with GEOCODER_LIBRARY set to the
// library's path if it was built elsewhere, as with CARGO_TARGET_DIR).

import 'dart:convert';
import 'dart:io';

import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geocoder/geocoder.dart';
import 'package:geocoder/src/rust/frb_generated.dart';

const fixtures = '../../crates/geocoder_flutter/fixtures';

String library() {
  if (Platform.environment['GEOCODER_LIBRARY'] case final path?) return path;
  final name = Platform.isMacOS
      ? 'libgeocoder_flutter.dylib'
      : Platform.isWindows
      ? 'geocoder_flutter.dll'
      : 'libgeocoder_flutter.so';
  return '../../crates/target/release/$name';
}

GeocoderTile tile(int y) => GeocoderTile(
  z: 14,
  x: 2629,
  y: y,
  data: File('$fixtures/14-2629-$y.mlt.gz').readAsBytesSync(),
);

void main() {
  setUpAll(() async {
    await RustLib.init(externalLibrary: ExternalLibrary.open(library()));
  });

  test(
    'Explore searches the same offline index as text and returns tile pointers',
    () async {
      final dir = await Directory.systemTemp.createTemp('explore');
      addTearDown(() => dir.delete(recursive: true));
      final builder = await IndexBuilder.create(
        dir: dir.path,
        wofFiles: [],
        heapMb: 30,
        threads: 1,
      );
      final source = GeocoderTile(
        z: 14,
        x: 2624,
        y: 5721,
        data: File('$fixtures/explore-v1.mlt.gz').readAsBytesSync(),
      );
      await builder.addTiles(tiles: [source]);
      await builder.finish();
      final index = await OfflineIndex.open(dir: dir.path);
      addTearDown(index.dispose);
      Future<OfflineExplore> page(List<String> chips) => index.explore(
        chips: chips,
        context: const ExploreContext(
          hour: 12,
          saved: [],
          recent: [],
          selections: [],
        ),
        bbox: [-122.33, 47.61, -122.322, 47.619],
      );
      final start = await page([]);
      expect(start.plan!.choices, isNotEmpty);
      expect(jsonDecode(start.results), isEmpty);
      Future<Iterable<String>> ids(List<String> chips) async {
        final response = await page(chips);
        expect(response.status, ExploreStatus.ready);
        return (jsonDecode(response.results) as List).map(
          (r) => r['id'] as String,
        );
      }

      expect(
        await ids(['fast_food', 'restroom']),
        unorderedEquals(['poi:101', 'poi:102', 'poi:105']),
      );
      expect(await ids(['fast_food', 'restroom', 'wheelchair']), ['poi:105']);
      expect(
        await ids(['restaurant', 'fast_food', 'pizza', 'thai', 'open_now']),
        ['poi:101'],
      );
      expect(await ids(['restaurant', 'pizza', 'thai']), isEmpty);
      expect(await ids(['fast_food', 'pizza', 'thai', 'takeout']), isEmpty);
      final matches = await page(['thai | coffee', 'open_now']);
      expect(matches.status, ExploreStatus.ready);
      final pointer = (jsonDecode(matches.results) as List).single['pointer'];
      expect(pointer['poi_id'], 101);
      final hit = await poiFeature(
        tile: source,
        poiId: BigInt.from(pointer['poi_id'] as int),
      );
      expect(hit!.properties['name'], 'One');
      expect(hit.properties['cardinal:indoor'], 'no');
      final batch = await poiFeatures(
        tile: source,
        poiIds: Uint64List.fromList([103, 105, 101, 999]),
      );
      expect(batch.keys, unorderedEquals([103, 105, 101].map(BigInt.from)));
      expect(batch[BigInt.from(103)]!.layer, 'geocoder');
      expect(batch[BigInt.from(103)]!.properties['cardinal:version'], '3');
      expect(batch[BigInt.from(105)]!.properties['amenity'], 'toilets');
      expect(batch[BigInt.from(101)]!.properties['contact:phone'], '123');
      final tower = await page(['lit']);
      expect((jsonDecode(tower.results) as List).single['id'], 'poi:103');
    },
  );

  test(
    'Explore translates independent chips without opening an index',
    () async {
      final vocabulary = await exploreVocabulary();
      final keys = await exploreHistoryKeys();
      expect(keys, containsAll(['amenity', 'shop', 'cuisine', 'sport']));
      for (final key in [
        'name',
        'addr:street',
        'phone',
        'religion',
        'diet:vegan',
      ]) {
        expect(keys, isNot(contains(key)));
      }
      expect(vocabulary, contains('sports_center'));
      expect(vocabulary, contains('catholic'));
      expect(vocabulary, contains('open_now open_24_hours'));
      expect(vocabulary, isNot(contains('denomination=')));
      expect(exploreQuery(chips: ['coffee', 'bad_filter']), isNull);
      final query = exploreQuery(chips: ['museum | cinema', 'wheelchair'])!;
      expect(
        query.canonical,
        '(museum | movie_theater) & wheelchair_accessible',
      );
      final json = jsonDecode(query.raw);
      expect(json['all'][0]['any'][0]['term']['value'], 'museum');
      expect(json['all'][1]['any'][0]['term']['key'], 'wheelchair');
      for (final filter in ['open_now', 'open_24_hours']) {
        final hours = exploreQuery(chips: ['coffee', filter])!;
        expect(jsonDecode(hours.raw)['all'][1]['term'], {
          'opening_hours': filter,
        });
      }
    },
  );

  test('Explore preserves active expressions without a local index', () async {
    Future<ExplorePlan?> plan({
      List<String> chips = const [],
      String? search,
      List<List<String>> prior = const [],
    }) => explorePlan(
      chips: chips,
      search: search,
      context: ExploreContext(
        hour: 12,
        saved: const [],
        recent: const [],
        selections: prior,
      ),
    );
    final grouped = await plan(
      chips: ['restaurant', 'thai', 'takeout', 'coffee', 'pizza', 'open_now'],
    );
    expect(grouped!.requestChips, [
      'restaurant | coffee',
      'thai | pizza',
      'takeout',
      'open_now',
    ]);
    const outdoors = ['lake', 'park', 'wheelchair'];
    expect((await plan(chips: outdoors))!.requestChips, [
      'lake | park',
      'wheelchair_accessible',
    ]);
    expect(
      exploreQuery(chips: outdoors)!.canonical,
      '(lake | park) & wheelchair_accessible',
    );
    const sports = ['court', 'pickleball', 'lit', 'tennis'];
    expect((await plan(chips: sports))!.requestChips, [
      'sports_field',
      'pickleball | tennis',
      'lit',
    ]);
    expect(
      exploreQuery(chips: sports)!.canonical,
      'sports_field & (pickleball | tennis) & lit',
    );
    final start = (await plan())!;
    // The host library ranks canonical chips. Typed search is compiled into
    // mobile builds and exercised by the native classifier and bridge tests.
    const chips = ['wheelchair_accessible', 'vegan_options & (pizza | pasta)'];
    final refined = await plan(chips: chips);
    expect(refined!.selection, isNull);
    expect(
      refined.choices.map((item) => item.expression),
      containsAll(['pizza', 'pasta']),
    );
    expect(
      exploreQuery(chips: chips)!.canonical,
      'wheelchair_accessible & (vegan_options & (pizza | pasta))',
    );
    expect(await plan(search: 'pizza'), isNull);
    final dinner = await plan(chips: ['restaurant']);
    expect(dinner!.choices.map((c) => c.expression), isNot(contains('indoor')));
    final favorites = await plan(
      prior: [
        ['coffee', 'vegan_options'],
        ['vegan_options & coffee'],
      ],
    );
    expect(
      favorites!.choices.map((c) => c.expression),
      contains('coffee & vegan_options'),
    );
    for (final result in [start, dinner, refined, favorites]) {
      for (final item in result.choices) {
        expect(exploreQuery(chips: [item.expression]), isNotNull);
        expect(item.label, isNotEmpty);
      }
    }
  });

  test('extracts a page of tiles, then joins streets', () async {
    final extraction = RegionExtraction();
    final read = await extraction.addTiles(tiles: [tile(5697), tile(5698)]);
    expect(read.tiles, 2);
    final poi = read.layers.firstWhere((l) => l.layer == 'poi');
    expect(poi.points, greaterThan(10));
    expect(poi.bufferPoints, greaterThan(0));
    expect(read.joined, 0);
    final done = await extraction.finish();
    expect(done.joined, greaterThan(0));
    expect(done.features, greaterThan(read.features));
    await expectLater(
      extraction.finish(),
      throwsA(
        isA<ExtractError>().having(
          (e) => e.kind,
          'kind',
          ExtractErrorKind.finished,
        ),
      ),
    );
  });

  test('a bad tile says which', () async {
    final extraction = RegionExtraction();
    await expectLater(
      extraction.addTiles(
        tiles: [GeocoderTile(z: 14, x: 1, y: 2, data: Uint8List(8))],
      ),
      throwsA(
        isA<ExtractError>()
            .having((e) => e.kind, 'kind', ExtractErrorKind.badTile)
            .having((e) => e.message, 'message', contains('14/1/2')),
      ),
    );
  });

  test(
    'builds an index of the tiles, searches it, and reads a result\'s feature',
    () async {
      final dir = await Directory.systemTemp.createTemp('geocoder_index_test');
      addTearDown(() => dir.delete(recursive: true));
      final wof = File('${dir.path}/wof.json')
        ..writeAsStringSync(
          '{"places": [{"id": 101730401, "placetype": "locality", '
          '"names": [["und", "default", false, "Seattle"]], "ancestors": [], '
          '"country": "US", "label": [-122.33, 47.61], "geometry": null}]}',
        );
      final builder = await IndexBuilder.create(
        dir: '${dir.path}/index',
        wofFiles: [wof.path],
        heapMb: 30,
        threads: 1,
      );
      await builder.addTiles(tiles: [tile(5697), tile(5698)]);
      final stats = await builder.finish();
      expect(stats.tiles, 2);
      expect(stats.admins, 1);
      expect(stats.pointers, greaterThan(10));

      final index = await OfflineIndex.open(dir: '${dir.path}/index');
      final seattle = await index.search(
        query: OfflineQuery(
          text: 'seattle',
          prefix: false,
          typos: false,
          limit: 5,
        ),
      );
      expect(seattle, contains('"wof:101730401"'));
      final results =
          jsonDecode(
                await index.search(
                  query: OfflineQuery(
                    text: 'park',
                    prefix: true,
                    typos: false,
                    limit: 20,
                  ),
                ),
              )['results']
              as List<Object?>;
      final pointer =
          results.cast<Map<String, Object?>>().firstWhere(
                (r) => r['pointer'] != null,
              )['pointer']
              as Map<String, Object?>;
      final at = pointer['tile'] as List<Object?>;
      final feature = await poiFeature(
        tile: tile(at[2] as int),
        poiId: BigInt.from(pointer['poi_id'] as int),
      );
      expect(feature!.properties['name'], isNotNull);
      index.dispose();
    },
  );

  test('a region splits into boxes the WOF service answers', () {
    final boxes = wofBoxes(
      west: -124.85,
      south: 45.54,
      east: -116.91,
      north: 49.01,
      side: 3,
    );
    expect(boxes, hasLength(6));
    expect(boxes.last.north, 49.01);
  });
}
