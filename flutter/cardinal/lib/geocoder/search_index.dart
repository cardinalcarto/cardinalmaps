/// Offline search builds one Open Geocode index from the ready regions' tiles
/// and cached WOF responses. Downloadable packs are optional.
///
/// Laid out under `<offline folder>/search/`:
///
/// - `wof/<region>/<n>.json`: the WOF service's responses for the region's bounding box,
///   fetched once when the region is ready, and `wof/<region>/done` once they all are, so
///   rebuilds work offline;
/// - `packs/<hash>/`: one immutable z8 pack and its place table;
/// - `index-<n>/`: a packs.json coverage file or a local index;
/// - `current.json`: the index search uses and what it was built from. It's replaced
///   (atomically) once a new index is built, so the old one stays searchable meanwhile.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:geocoder/geocoder.dart';
import 'package:http/http.dart' as http;
import 'package:sparkle/offline.dart' as sparkle;

import '../offline/downloads/engine.dart';
import '../user_agent.dart';
import 'search_packs.dart';

/// The index search uses, and the basemap its pointers point into.
@immutable
class SearchIndexFiles {
  const SearchIndexFiles({required this.dir, required this.basemap});

  final String dir;
  final String basemap;

  @override
  bool operator ==(Object other) =>
      other is SearchIndexFiles && other.dir == dir && other.basemap == basemap;

  @override
  int get hashCode => Object.hash(dir, basemap);
}

/// What building an index takes: where, from which WOF responses, and the basemap's
/// regions to read the tiles of.
typedef IndexBuildJob = ({
  String dir,
  List<String> wofFiles,
  String basemap,
  List<int> regions,
});

/// Builds an index; returns a summary for logs.
typedef IndexBuildRunner = Future<String> Function(IndexBuildJob job);

/// The longest side, in degrees, of a box of WOF places fetched at once (the service
/// caps a box at 100 square degrees and is slow on big ones).
const wofBoxDegrees = 3.0;

/// The device's search index, kept in step with the ready regions.
class SearchIndex implements RegionIndexer {
  SearchIndex({
    required this.root,
    required this.wofUrl,
    this.packs,
    http.Client? client,
    IndexBuildRunner? build,
    IndexBuildRunner? fallback,
    FutureOr<List<WofBox>> Function(GeoRectBox box)? boxes,
  }) : _client = cardinalHttpClient(client),
       _build = build ?? buildIndex,
       _fallback = fallback ?? (build == null ? _buildLegacy : null),
       _boxes = boxes ?? _wofBoxes;

  /// `<offline folder>/search`.
  final String root;

  /// The WOF service; empty for none, and the index has no areas.
  final String wofUrl;
  final SearchPacks? packs;
  final http.Client _client;
  final IndexBuildRunner _build;
  final IndexBuildRunner? _fallback;
  static const _engine = 'open-geocode-v2';
  final FutureOr<List<WofBox>> Function(GeoRectBox box) _boxes;

  /// The index to search, or null while there's none.
  final current = ValueNotifier<SearchIndexFiles?>(null);

  /// Whether an index is being built (search uses the old one meanwhile).
  final building = ValueNotifier<bool>(false);

  /// The ready regions offline search can't find places in yet: those the index being
  /// made will have and the one in use doesn't (all of them, if it's of another map
  /// release). Empty when nothing is being made, or when only regions' Who's On First
  /// areas are being added.
  final pending = ValueNotifier<Set<int>>(const {});

  /// The ready regions offline search can't find places in because making the index
  /// failed: those [pending] named when it did. Empty again once another is begun, by
  /// [retry], a change of regions, or the app starting.
  final failed = ValueNotifier<Set<int>>(const {});

  File get _currentFile => File('$root/current.json');

  /// Reads [current] from disk; call once before searching.
  Future<void> load() async {
    final manifest = await _readManifest();
    current.value = manifest == null ? null : _files(manifest);
  }

  IndexSources? _wanted;
  IndexSources? _last;
  Future<void>? _running;

  /// Builds the index again if [sources] (or their areas) changed since the last one.
  /// Returns at once; [settled] completes when it's done.
  @override
  void regionsChanged(IndexSources sources) {
    _wanted = _last = sources;
    _running ??= _loop().whenComplete(() => _running = null);
  }

  /// Tries again to make the index of the regions last given, after it [failed].
  void retry() {
    if (_last case final sources?) regionsChanged(sources);
  }

  /// Completes once nothing is left to build.
  Future<void> get settled async {
    for (var running = _running; running != null; running = _running) {
      await running;
    }
  }

  Future<void> _loop() async {
    for (var sources = _wanted; sources != null; sources = _wanted) {
      _wanted = null;
      try {
        await _sync(sources);
      } on Object catch (e, stack) {
        debugPrint('search index: $e\n$stack');
        failed.value = pending.value;
      }
    }
    pending.value = const {};
  }

  String _wofDir(int region) => '$root/wof/$region';

  Future<void> _sync(IndexSources sources) async {
    failed.value = const {};
    pending.value = await _notIndexed(sources);
    await Directory(root).create(recursive: true);
    if (sources.regions.isEmpty || sources.basemap == null) {
      await _deleteQuietly(_currentFile);
      current.value = null;
      await _cleanUp(sources, keep: null);
      await SearchPacks.prune(root, const []);
      return;
    }
    final manifest = await _readManifest();
    if (packs case final provider?) {
      final prior = manifest?['sources'] as Map<String, Object?>?;
      final sameMap =
          prior?['map'] == sources.mapRelease &&
          prior?['basemap'] == sources.basemap;
      final wanted = {
        'map': sources.mapRelease,
        'basemap': sources.basemap,
        'regions': [
          for (final r in sources.regions) {'id': r.id},
        ],
      };
      if (sameMap &&
          manifest?['packs'] != null &&
          jsonEncode(prior) == jsonEncode(wanted) &&
          await SearchPacks.intact(root, manifest!)) {
        await _cleanUp(sources, keep: manifest['dir'] as String);
        await SearchPacks.prune(
          root,
          (manifest['packs'] as Map<String, Object?>).values.cast<String>(),
        );
        return;
      }
      final dir = '$root/index-${DateTime.now().microsecondsSinceEpoch}';
      building.value = true;
      try {
        final keys = await provider.prepare(
          root,
          dir,
          sources,
          sameMap ? manifest : null,
          _client,
          () => _wanted != null && _wanted != sources,
        );
        if (_wanted != null && _wanted != sources) {
          await _deleteDir(dir);
          return;
        }
        await _publish({'dir': dir, 'sources': wanted, 'packs': keys});
        await _cleanUp(sources, keep: dir);
        await SearchPacks.prune(root, keys.values);
        return;
      } on Object catch (e) {
        if (current.value?.dir == dir) rethrow;
        await _deleteDir(dir);
        if (_wanted != null && _wanted != sources) return;
        debugPrint('search index: using local index after pack failure: $e');
        // Older pins may never have packs. Keep an intact current index or
        // use the device builder for the entire new coverage.
      } finally {
        building.value = false;
      }
    }
    // Existing downloads can migrate entirely offline. Defer missing admin
    // responses for those regions until the next sync after cutover.
    final migrating = manifest != null && manifest['engine'] == null;
    // New areas still fetch WOF once, as before.
    for (final region in sources.regions) {
      if (migrating && !pending.value.contains(region.id)) continue;
      if (!await File('${_wofDir(region.id)}/done').exists()) {
        await _fetchWof(region);
      }
    }
    final wanted = <String, Object?>{
      'map': sources.mapRelease,
      'basemap': sources.basemap,
      'regions': [
        for (final r in sources.regions)
          {'id': r.id, 'wof': await File('${_wofDir(r.id)}/done').exists()},
      ],
    };
    final sameCoverage =
        manifest != null &&
        manifest['packs'] == null &&
        jsonEncode(manifest['sources']) == jsonEncode(wanted) &&
        await Directory(manifest['dir'] as String).exists();
    if (sameCoverage && manifest['engine'] == _engine) {
      await _cleanUp(sources, keep: manifest['dir'] as String);
      return;
    }
    final dir = '$root/index-${DateTime.now().microsecondsSinceEpoch}';
    final wofFiles = <String>[];
    for (final r in sources.regions) {
      final wof = Directory(_wofDir(r.id));
      if (!await File('${wof.path}/done').exists()) continue;
      await for (final f in wof.list()) {
        if (f is File && f.path.endsWith('.json')) wofFiles.add(f.path);
      }
    }
    wofFiles.sort();
    building.value = true;
    final watch = Stopwatch()..start();
    var engine = _engine;
    try {
      final job = (
        dir: dir,
        wofFiles: wofFiles,
        basemap: sources.basemap!,
        regions: [for (final r in sources.regions) r.id],
      );
      String summary;
      try {
        summary = await _build(job);
      } on Object catch (error) {
        final fallback = _fallback;
        if (sameCoverage ||
            fallback == null ||
            (_wanted != null && _wanted != sources)) {
          rethrow;
        }
        // Keep a working legacy index during migration. For new coverage,
        // try the old writer if the device cannot build a pack.
        await _deleteDir(dir);
        debugPrint('search index: retrying with Airmail after $error');
        engine = 'airmail';
        summary = await fallback(job);
      }
      debugPrint(
        'cardinal-timing: $engine search index ${watch.elapsedMilliseconds} ms: $summary',
      );
    } on Object {
      await _deleteDir(dir);
      rethrow;
    } finally {
      building.value = false;
    }
    final next = {'dir': dir, 'sources': wanted, 'engine': engine};
    if (_wanted != null && _wanted != sources) {
      await _deleteDir(dir);
      return;
    }
    await _publish(next);
    await _cleanUp(sources, keep: dir);
    await SearchPacks.prune(root, const []);
  }

  Future<void> _publish(Map<String, Object?> next) async {
    final part = File('${_currentFile.path}.part');
    await part.writeAsString(jsonEncode(next), flush: true);
    await part.rename(_currentFile.path);
    current.value = _files(next);
  }

  /// The regions of [sources] the index in use doesn't have.
  Future<Set<int>> _notIndexed(IndexSources sources) async {
    final indexed = await _readManifest();
    final from = indexed?['sources'] as Map<String, Object?>?;
    final have = from?['map'] == sources.mapRelease
        ? {
            for (final r in from?['regions'] as List<Object?>? ?? const [])
              (r as Map<String, Object?>)['id'],
          }
        : const <Object?>{};
    return {
      for (final r in sources.regions)
        if (!have.contains(r.id)) r.id,
    };
  }

  /// Fetches the WOF places of [region]'s bounding box, in boxes, into its folder.
  Future<void> _fetchWof(IndexRegion region) async {
    if (wofUrl.isEmpty) return;
    final dir = Directory(_wofDir(region.id));
    await _deleteDir(dir.path);
    await dir.create(recursive: true);
    final b = region.bounds;
    final boxes = await _boxes((
      west: b.west,
      south: b.south,
      east: b.east,
      north: b.north,
    ));
    final base = Uri.parse(wofUrl);
    final path = base.path.endsWith('/')
        ? base.path.substring(0, base.path.length - 1)
        : base.path;
    try {
      for (final (i, box) in boxes.indexed) {
        final uri = base.replace(
          path: '$path/v1/places',
          queryParameters: {
            'bbox': '${box.west},${box.south},${box.east},${box.north}',
          },
        );
        final response = await _client.get(uri);
        if (response.statusCode != 200) {
          throw HttpException('${response.statusCode} from $uri');
        }
        await File('${dir.path}/$i.json').writeAsBytes(response.bodyBytes);
      }
      await File('${dir.path}/done').writeAsString('${boxes.length}');
      debugPrint(
        'search index: areas of region ${region.id} in ${boxes.length} boxes',
      );
    } on Object catch (e) {
      // Indexed without areas for now; tried again when the regions next change or the
      // app starts.
      debugPrint('search index: no areas for region ${region.id} yet: $e');
      await _deleteDir(dir.path);
    }
  }

  /// Deletes indexes other than [keep] and the areas of regions that are gone.
  Future<void> _cleanUp(IndexSources sources, {required String? keep}) async {
    final regions = {for (final r in sources.regions) '${r.id}'};
    final rootDir = Directory(root);
    if (!await rootDir.exists()) return;
    await for (final entry in rootDir.list()) {
      final name = entry.uri.pathSegments.where((s) => s.isNotEmpty).last;
      if (entry is Directory &&
          name.startsWith('index-') &&
          entry.path != keep) {
        await _deleteDir(entry.path);
      }
    }
    final wof = Directory('$root/wof');
    if (await wof.exists()) {
      await for (final entry in wof.list()) {
        final name = entry.uri.pathSegments.where((s) => s.isNotEmpty).last;
        if (entry is Directory && !regions.contains(name)) {
          await _deleteDir(entry.path);
        }
      }
    }
  }

  Future<Map<String, Object?>?> _readManifest() async {
    try {
      return jsonDecode(await _currentFile.readAsString())
          as Map<String, Object?>;
    } on Object {
      return null;
    }
  }

  static SearchIndexFiles? _files(Map<String, Object?> manifest) {
    final sources = manifest['sources'] as Map<String, Object?>?;
    final basemap = sources?['basemap'] as String?;
    final dir = manifest['dir'] as String?;
    if (dir == null || basemap == null) return null;
    return SearchIndexFiles(dir: dir, basemap: basemap);
  }

  static Future<void> _deleteDir(String path) async {
    try {
      await Directory(path).delete(recursive: true);
    } on FileSystemException {
      // Not there.
    }
  }

  static Future<void> _deleteQuietly(File file) async {
    try {
      await file.delete();
    } on FileSystemException {
      // Not there.
    }
  }

  void close() => _client.close();
}

/// A bounding box, in degrees.
typedef GeoRectBox = ({double west, double south, double east, double north});

/// Splits in Rust, so the bridge must be up first: areas are fetched before any build
/// or search has initialized it.
Future<List<WofBox>> _wofBoxes(GeoRectBox b) async {
  await initGeocoder();
  return wofBoxes(
    west: b.west,
    south: b.south,
    east: b.east,
    north: b.north,
    side: wofBoxDegrees,
  );
}

/// Tantivy's indexing memory for a build, in MB, and its threads.
const _heapMb = 64;
const _threads = 2;

/// Tiles read from the basemap at once.
const _page = 256;

/// Builds an index, on this isolate: the work is in Rust, on the bridges' own threads,
/// so the UI isolate only passes pages of tiles from sparkle to the geocoder.
///
/// Not in a second isolate: flutter_rust_bridge (2.13) counts isolates per Rust library
/// but watches for their shutdown once per isolate, through whichever library that
/// isolate initialized first. When a second isolate that initialized a library exits,
/// that library can count its last isolate gone and drop every later reply to the UI
/// isolate: on the phone, offline search hung after each index build until a restart.
Future<String> buildIndex(IndexBuildJob job) => _buildTiles(job, legacy: false);

Future<String> _buildLegacy(IndexBuildJob job) =>
    _buildTiles(job, legacy: true);

Future<String> _buildTiles(IndexBuildJob job, {required bool legacy}) async {
  await sparkle.initSparkle();
  await initGeocoder();
  final builder = legacy
      ? await IndexBuilder.create(
          dir: job.dir,
          wofFiles: job.wofFiles,
          heapMb: _heapMb,
          threads: _threads,
        )
      : await IndexBuilder.createPack(dir: job.dir, wofFiles: job.wofFiles);
  try {
    final pages = tilesInOrder<sparkle.BasemapTile>(
      [
        for (final region in job.regions)
          (sparkle.BasemapTile? after) => sparkle.basemapReadRegionTiles(
            path: job.basemap,
            region: region,
            zoom: 14,
            after: after == null
                ? null
                : sparkle.BasemapTileAfter(x: after.x, y: after.y),
            limit: _page,
          ),
      ],
      x: (t) => t.x,
      y: (t) => t.y,
      page: _page,
    );
    await for (final page in pages) {
      await builder.addTiles(
        tiles: [
          for (final t in page)
            GeocoderTile(z: t.z, x: t.x, y: t.y, data: t.data),
        ],
      );
    }
    final s = await builder.finish();
    return '${s.tiles} tiles (${s.repeatedTiles} repeated), ${s.features} features, '
        '${s.pois} POIs (${s.pointers} pointers), ${s.addresses} addresses, '
        '${s.streets} streets, ${s.admins} areas, ${s.postcodes} postcodes; '
        '${s.wofPlaces} WOF places';
  } finally {
    builder.dispose();
  }
}

/// The tiles of several regions, each read page by page in order of column then row
/// ([read] gives the page after a tile, or the first after null), as one sequence in
/// that order, in pages of at most [page]. The index build needs that order to finish
/// each street once the tiles have passed it, rather than hold them all. A tile two
/// regions share comes from each, one after the other (the build skips the second).
Stream<List<T>> tilesInOrder<T>(
  List<Future<List<T>> Function(T? after)> read, {
  required int Function(T) x,
  required int Function(T) y,
  required int page,
}) async* {
  final buffers = [for (final _ in read) <T>[]];
  final next = [for (final _ in read) 0];
  final done = [for (final _ in read) false];
  // Whether region [i] has a tile to give, reading its next page if it needs to.
  Future<bool> ready(int i) async {
    if (next[i] < buffers[i].length) return true;
    if (done[i]) return false;
    final more = await read[i](buffers[i].lastOrNull);
    if (more.isEmpty) {
      done[i] = true;
      return false;
    }
    buffers[i] = more;
    next[i] = 0;
    return true;
  }

  bool before(T a, T b) => x(a) < x(b) || (x(a) == x(b) && y(a) < y(b));
  var out = <T>[];
  while (true) {
    int? best;
    for (var i = 0; i < read.length; i++) {
      if (!await ready(i)) continue;
      if (best == null ||
          before(buffers[i][next[i]], buffers[best][next[best]])) {
        best = i;
      }
    }
    if (best == null) break;
    out.add(buffers[best][next[best]++]);
    if (out.length >= page) {
      yield out;
      out = <T>[];
    }
  }
  if (out.isNotEmpty) yield out;
}
