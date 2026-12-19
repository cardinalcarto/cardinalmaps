// The device's search index: one index of the ready regions, built again into a new
// directory when they change, with each region's WOF areas fetched once and kept.
import 'dart:convert';
import 'dart:io';

import 'package:cardinal/geocoder/search_index.dart';
import 'package:cardinal/geocoder/search_packs.dart';
import 'package:crypto/crypto.dart';
import 'package:cardinal/offline/downloads/engine.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geocoder/geocoder.dart' show WofBox;
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

late Directory tmp;
late List<Uri> requests;
late List<IndexBuildJob> builds;
var wofUp = true;

const seattle = IndexRegion(
  id: 1,
  bounds: (west: -122.44, south: 47.49, east: -122.23, north: 47.74),
);
const tacoma = IndexRegion(
  id: 2,
  bounds: (west: -122.6, south: 47.1, east: -122.3, north: 47.3),
);

IndexSources sources(List<IndexRegion> regions) => IndexSources(
  mapRelease: '2026-11-09',
  basemap: '${tmp.path}/map/2026-11-09/basemap.mbtiles',
  regions: regions,
);

SearchIndex newIndex() => SearchIndex(
  root: '${tmp.path}/search',
  wofUrl: 'https://wof.example.org/base/',
  client: MockClient((request) async {
    requests.add(request.url);
    if (!wofUp) return http.Response('down', 503);
    return http.Response('{"places": []}', 200);
  }),
  // Two boxes a region, without the native library.
  boxes: (b) => [
    WofBox(west: b.west, south: b.south, east: b.east, north: b.north),
    WofBox(west: b.west, south: b.south, east: b.east, north: b.north),
  ],
  build: (job) async {
    builds.add(job);
    await Directory(job.dir).create(recursive: true);
    return 'built';
  },
);

void main() {
  setUp(() async {
    tmp = await Directory.systemTemp.createTemp('search_index_test');
    requests = [];
    builds = [];
    wofUp = true;
  });

  tearDown(() => tmp.delete(recursive: true));

  test('a ready region gets its areas once, and an index; nothing changed, nothing built', () async {
    final index = newIndex();
    await index.load();
    expect(index.current.value, isNull);
    index.regionsChanged(sources([seattle]));
    await index.settled;
    expect(requests, hasLength(2));
    expect(requests.first.path, '/base/v1/places');
    expect(
      requests.first.queryParameters['bbox'],
      '-122.44,47.49,-122.23,47.74',
    );
    expect(builds, hasLength(1));
    expect(builds.single.regions, [1]);
    expect(builds.single.wofFiles, [
      '${tmp.path}/search/wof/1/0.json',
      '${tmp.path}/search/wof/1/1.json',
    ]);
    expect(index.current.value!.dir, builds.single.dir);
    expect(index.current.value!.basemap, endsWith('basemap.mbtiles'));

    index.regionsChanged(sources([seattle]));
    await index.settled;
    expect(requests, hasLength(2));
    expect(builds, hasLength(1));

    // After a restart, the same index, and no work.
    final again = newIndex();
    await again.load();
    expect(again.current.value, index.current.value);
    again.regionsChanged(sources([seattle]));
    await again.settled;
    expect(builds, hasLength(1));
  });

  test(
    'adding and deleting regions rebuilds from all of them; the old index goes',
    () async {
      final index = newIndex();
      await index.load();
      index.regionsChanged(sources([seattle]));
      await index.settled;
      final first = index.current.value!.dir;
      index.regionsChanged(sources([seattle, tacoma]));
      await index.settled;
      expect(builds.last.regions, [1, 2]);
      // Only the new region's areas were fetched.
      expect(requests, hasLength(4));
      final second = index.current.value!.dir;
      expect(second, isNot(first));
      expect(Directory(first).existsSync(), isFalse);

      index.regionsChanged(sources([tacoma]));
      await index.settled;
      expect(builds.last.regions, [2]);
      expect(Directory('${tmp.path}/search/wof/1').existsSync(), isFalse);
      expect(Directory(second).existsSync(), isFalse);

      index.regionsChanged(IndexSources.none);
      await index.settled;
      expect(index.current.value, isNull);
      expect(File('${tmp.path}/search/current.json').existsSync(), isFalse);
      expect(
        Directory('${tmp.path}/search')
            .listSync()
            .whereType<Directory>()
            .map((d) => d.uri.pathSegments.where((s) => s.isNotEmpty).last),
        ['wof'],
      );
    },
  );

  test(
    'without the WOF service it indexes without areas, and fetches them later',
    () async {
      wofUp = false;
      final index = newIndex();
      await index.load();
      index.regionsChanged(sources([seattle]));
      await index.settled;
      expect(builds.single.wofFiles, isEmpty);
      expect(Directory('${tmp.path}/search/wof/1').existsSync(), isFalse);

      wofUp = true;
      index.regionsChanged(sources([seattle]));
      await index.settled;
      expect(builds, hasLength(2));
      expect(builds.last.wofFiles, hasLength(2));
    },
  );

  test('the old index stays searchable while a new one builds', () async {
    final index = newIndex();
    await index.load();
    index.regionsChanged(sources([seattle]));
    await index.settled;
    final old = index.current.value;
    final building = <bool>[];
    index.building.addListener(() => building.add(index.building.value));
    final seen = <SearchIndexFiles?>[];
    late final SearchIndex slow;
    slow = SearchIndex(
      root: '${tmp.path}/search',
      wofUrl: '',
      build: (job) async {
        seen.add(slow.current.value);
        await Directory(job.dir).create(recursive: true);
        return 'built';
      },
    );
    await slow.load();
    expect(slow.current.value, old);
    slow.building.addListener(() => building.add(slow.building.value));
    slow.regionsChanged(sources([seattle, tacoma]));
    await slow.settled;
    expect(seen, [old]);
    expect(building, [true, false]);
    expect(slow.current.value, isNot(old));
    final manifest = jsonDecode(
      File('${tmp.path}/search/current.json').readAsStringSync(),
    ) as Map<String, Object?>;
    expect(manifest['dir'], slow.current.value!.dir);
  });

  test(
    'pending names the regions the index in use lacks, until it is made',
    () async {
      final index = newIndex();
      await index.load();
      index.regionsChanged(sources([seattle]));
      await index.settled;
      final during = <Set<int>>[];
      final slow = SearchIndex(
        root: '${tmp.path}/search',
        wofUrl: '',
        build: (job) async {
          await Directory(job.dir).create(recursive: true);
          return 'built';
        },
      );
      await slow.load();
      slow.pending.addListener(() => during.add(slow.pending.value));
      slow.regionsChanged(sources([seattle, tacoma]));
      await slow.settled;
      // Seattle is searchable meanwhile; only Tacoma waits.
      expect(during, [
        {2},
        <int>{},
      ]);

      // Another map release: none of the index in use is of it.
      during.clear();
      slow.regionsChanged(
        IndexSources(
          mapRelease: '2026-12-01',
          basemap: '${tmp.path}/map/2026-12-01/basemap.mbtiles',
          regions: const [seattle, tacoma],
        ),
      );
      await slow.settled;
      expect(during, [
        {1, 2},
        <int>{},
      ]);
    },
  );

  test('a failed build names the regions it left out, until retried', () async {
    final index = newIndex();
    await index.load();
    index.regionsChanged(sources([seattle]));
    await index.settled;
    var fail = true;
    final flaky = SearchIndex(
      root: '${tmp.path}/search',
      wofUrl: '',
      build: (job) async {
        await Directory(job.dir).create(recursive: true);
        if (fail) throw StateError('no space');
        return 'built';
      },
    );
    await flaky.load();
    flaky.regionsChanged(sources([seattle, tacoma]));
    await flaky.settled;
    // Seattle is still in the index there was.
    expect(flaky.failed.value, {2});
    expect(flaky.pending.value, isEmpty);

    fail = false;
    final during = <Set<int>>[];
    flaky.failed.addListener(() => during.add(flaky.failed.value));
    flaky.retry();
    await flaky.settled;
    expect(during, [<int>{}]);
    expect(flaky.failed.value, isEmpty);
  });

  test('a failed build keeps the index there was', () async {
    final index = newIndex();
    await index.load();
    index.regionsChanged(sources([seattle]));
    await index.settled;
    final old = index.current.value;
    final failing = SearchIndex(
      root: '${tmp.path}/search',
      wofUrl: '',
      build: (job) async {
        await Directory(job.dir).create(recursive: true);
        throw StateError('no space');
      },
    );
    await failing.load();
    failing.regionsChanged(sources([seattle, tacoma]));
    await failing.settled;
    expect(failing.current.value, old);
    expect(Directory(old!.dir).existsSync(), isTrue);
    expect(
      Directory('${tmp.path}/search')
          .listSync()
          .where((e) => e.path.contains('index-')),
      hasLength(1),
    );
  });

  test(
    "regions' tiles come as one sequence in column, then row order",
    () async {
      // Two overlapping regions, read three tiles a page.
      List<(int, int)> region(List<(int, int)> tiles) => tiles;
      final a = region([
        (1, 1),
        (1, 5),
        (2, 2),
        (3, 1),
        (3, 2),
        (7, 0),
        (8, 8),
      ]);
      final b = region([(0, 9), (2, 2), (2, 3), (9, 0)]);
      final asked = <(int, int)?>[];
      Future<List<(int, int)>> Function((int, int)? after) reader(
        List<(int, int)> tiles,
      ) => (after) async {
        asked.add(after);
        final from = after == null ? 0 : tiles.indexOf(after) + 1;
        return tiles.skip(from).take(3).toList();
      };
      final pages = await tilesInOrder<(int, int)>(
        [reader(a), reader(b)],
        x: (t) => t.$1,
        y: (t) => t.$2,
        page: 4,
      ).toList();
      expect(pages.map((p) => p.length), [4, 4, 3]);
      expect(pages.expand((p) => p), [
        (0, 9),
        (1, 1),
        (1, 5),
        (2, 2),
        (2, 2),
        (2, 3),
        (3, 1),
        (3, 2),
        (7, 0),
        (8, 8),
        (9, 0),
      ]);
      // Each region page by page, from where its last page ended.
      expect(asked, [null, null, (2, 2), (2, 3), (7, 0), (8, 8), (9, 0)]);
      expect(
        await tilesInOrder<(int, int)>(
          [],
          x: (t) => t.$1,
          y: (t) => t.$2,
          page: 4,
        ).toList(),
        isEmpty,
      );
    },
  );

  Future<SearchIndexFiles> existingArea({required bool cachedWof}) async {
    wofUp = cachedWof;
    final prior = newIndex()..regionsChanged(sources([seattle]));
    await prior.settled;
    final old = prior.current.value!;
    prior.close();
    final file = File('${tmp.path}/search/current.json');
    final legacy =
        jsonDecode(await file.readAsString()) as Map<String, Object?>;
    legacy.remove('engine');
    await file.writeAsString(jsonEncode(legacy));
    requests.clear();
    builds.clear();
    wofUp = true;
    return old;
  }

  for (final cached in [true, false]) {
    test(
      'offline migration reuses tiles without requests (cached WOF $cached)',
      () async {
        final old = await existingArea(cachedWof: cached);
        final index = newIndex();
        await index.load();
        index.regionsChanged(sources([seattle]));
        expect(index.current.value, old);
        await index.settled;
        expect(requests, isEmpty);
        expect(builds.single.basemap, old.basemap);
        expect(builds.single.regions, [seattle.id]);
        expect(builds.single.wofFiles, hasLength(cached ? 2 : 0));
        expect(index.current.value!.dir, isNot(old.dir));
        expect(await Directory(old.dir).exists(), isFalse);
        index.close();
        final again = newIndex();
        await again.load();
        again.regionsChanged(sources([seattle]));
        await again.settled;
        expect(requests, hasLength(cached ? 0 : 2));
        expect(builds, hasLength(cached ? 1 : 2));
        expect(builds.last.wofFiles, hasLength(2));
        again.close();
      },
    );
  }

  test(
    'failed cutover keeps legacy search live, cleans staging and retries',
    () async {
      final old = await existingArea(cachedWof: true);
      var fallbacks = 0;
      final index = SearchIndex(
        root: '${tmp.path}/search',
        wofUrl: '',
        build: (job) async {
          builds.add(job);
          await Directory(job.dir).create(recursive: true);
          if (builds.length == 1) throw StateError('failed validation');
          return 'built';
        },
        fallback: (job) async {
          fallbacks++;
          return 'unexpected';
        },
      );
      await index.load();
      index.regionsChanged(sources([seattle]));
      await index.settled;
      expect(index.current.value, old);
      expect(await Directory(old.dir).exists(), isTrue);
      expect(await Directory(builds.single.dir).exists(), isFalse);
      expect(fallbacks, 0);
      index.retry();
      await index.settled;
      expect(index.current.value, isNot(old));
      expect(await Directory(old.dir).exists(), isFalse);
      index.close();
    },
  );

  test('new coverage can use Airmail until a successful retry', () async {
    final index = SearchIndex(
      root: '${tmp.path}/search',
      wofUrl: '',
      build: (job) async {
        builds.add(job);
        await Directory(job.dir).create(recursive: true);
        if (builds.length == 1) throw StateError('no records');
        return 'built';
      },
      fallback: (job) async {
        expect(await Directory(job.dir).exists(), isFalse);
        await Directory(job.dir).create();
        return 'fallback';
      },
    );
    await index.load();
    index.regionsChanged(sources([seattle]));
    await index.settled;
    final old = index.current.value!;
    expect(index.failed.value, isEmpty);
    index.retry();
    await index.settled;
    expect(index.current.value!.dir, isNot(old.dir));
    expect(builds, hasLength(2));
    index.close();
  });

  SearchIndex packed({String? fault}) {
    const data = 'index bytes';
    final asset = {
      'sha256': sha256.convert(utf8.encode(data)).toString(),
      'bytes': data.length,
    };
    return SearchIndex(
      root: '${tmp.path}/search',
      wofUrl: '',
      packs: SearchPacks(
        'https://api.example/geocoder',
        keys: (path, region) async => [(2560 + region, 5696)],
        check: (dir) async {
          expect(await File('$dir/packs.json').exists(), isTrue);
          if (fault == 'open') throw const FormatException('bad index');
        },
      ),
      client: MockClient((req) async {
        requests.add(req.url);
        if (fault == 'offline') return http.Response('no', 404);
        if (req.url.path.endsWith('.json')) {
          return http.Response(
            jsonEncode({
              'format': 2,
              'release': fault == 'pin' ? 'old' : '2026-11-09',
              'cell': '8/40/89',
              'pack': asset,
              'places': asset,
            }),
            200,
          );
        }
        return http.Response(fault == 'hash' ? 'wrong bytes' : data, 200);
      }),
      build: (job) async {
        builds.add(job);
        await Directory(job.dir).create(recursive: true);
        return 'local';
      },
    );
  }

  test(
    'a legacy area migrates in place, shares cells and shrinks offline',
    () async {
      final legacy = packed(fault: 'offline')
        ..regionsChanged(sources([seattle]));
      await legacy.settled;
      final old = legacy.current.value!;
      legacy.close();
      requests.clear();
      final next = packed();
      await next.load();
      next.regionsChanged(sources([seattle]));
      expect(next.current.value, old);
      await next.settled;
      expect(requests.map((u) => u.path), [
        for (final suffix in ['.json', '.ogp', '.ogp.places'])
          '/geocoder/v1/packs/2026-11-09/8/40/89$suffix',
      ]);
      expect(await Directory(old.dir).exists(), isFalse);
      expect(next.current.value!.basemap, old.basemap);
      final migrated = next.current.value!;
      next.close();
      final again = packed(fault: 'offline');
      await again.load();
      for (final areas in [
        [seattle],
        [seattle, tacoma],
        [tacoma],
      ]) {
        again.regionsChanged(sources(areas));
        await again.settled;
        if (areas.length == 1 && areas.first == seattle) {
          expect(again.current.value, migrated);
        }
        final installed = jsonDecode(
          await File('${again.current.value!.dir}/packs.json').readAsString(),
        ) as Map<String, Object?>;
        final cell =
            (installed['cells'] as List<Object?>).single
                as Map<String, Object?>;
        expect(cell['tiles'], [for (final r in areas) r.id * 64]);
      }
      expect(builds, hasLength(1));
      expect(requests, hasLength(3));
      again.regionsChanged(IndexSources.none);
      await again.settled;
      expect(again.current.value, isNull);
      expect(await Directory('${again.root}/packs').list().toList(), isEmpty);
      again.close();
    },
  );
  for (final fault in ['hash', 'pin', 'open']) {
    test('failed $fault check keeps the old index searchable', () async {
      final legacy = packed(fault: 'offline')
        ..regionsChanged(sources([seattle]));
      await legacy.settled;
      final next = packed(fault: fault);
      await next.load();
      next.regionsChanged(sources([seattle]));
      await next.settled;
      expect(next.current.value, legacy.current.value);
      expect(await Directory(next.current.value!.dir).exists(), isTrue);
      expect(builds, hasLength(1));
      legacy.close();
      next.close();
    });
  }
}
