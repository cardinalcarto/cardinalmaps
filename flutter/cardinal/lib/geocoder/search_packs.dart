/// A release-pinned collection of z8 search packs. Each pair is immutable
/// and shared by every region using any of its 4096 z14 tiles.
library;

import 'dart:convert';
import 'dart:io';
import 'dart:isolate';

import 'package:crypto/crypto.dart';
import 'package:geocoder/geocoder.dart';
import 'package:http/http.dart' as http;
import 'package:sparkle/offline.dart' as sparkle;

import '../offline/downloads/engine.dart';

typedef TileKeys = Future<List<(int, int)>> Function(String path, int region);
typedef CheckIndex = Future<void> Function(String dir);

const _format = 2;
const _timeout = Duration(seconds: 30);
final _digest = RegExp(r'^[0-9a-f]{64}$');

Future<List<(int, int)>> _keys(String path, int region) async {
  await sparkle.initSparkle();
  return [
    for (final key in await sparkle.basemapRegionKeys(
      path: path,
      region: region,
      zoom: 14,
    ))
      (key.x, key.y),
  ];
}

Future<void> _check(String dir) async {
  await initGeocoder();
  final index = await OfflineIndex.open(dir: dir);
  index.dispose();
}

class SearchPacks {
  SearchPacks(this.url, {TileKeys? keys, CheckIndex? check})
    : keys = keys ?? _keys,
      check = check ?? _check;

  final String url;
  final TileKeys keys;
  final CheckIndex check;

  /// Load a previously verified pair without any network operation, including
  /// when a region is being removed offline.
  static Future<bool> _present(String cache, String key) async =>
      _digest.hasMatch(key) &&
      await File('$cache/$key/cell.ogp').exists() &&
      await File('$cache/$key/cell.ogp.places').exists();

  static Future<bool> intact(String root, Map<String, Object?> manifest) async {
    if (!await File("${manifest['dir']}/packs.json").exists()) return false;
    for (final key
        in (manifest['packs'] as Map<String, Object?>).values.cast<String>()) {
      if (!await _present('$root/packs', key)) return false;
    }
    return true;
  }

  Future<Map<String, String>> prepare(
    String root,
    String dir,
    IndexSources sources,
    Map<String, Object?>? previous,
    http.Client client,
    bool Function() cancelled,
  ) async {
    final map = sources.mapRelease!;
    final cache = '$root/packs';
    final coverage = <(int, int), Set<int>>{};
    for (final region in sources.regions) {
      final tiles = await keys(sources.basemap!, region.id);
      if (tiles.isEmpty) throw const FormatException('No z14 coverage');
      for (final (x, y) in tiles) {
        (coverage[(x >> 6, y >> 6)] ??= <int>{}).add((x % 64) * 64 + y % 64);
      }
    }
    final known = previous?['packs'] as Map<String, Object?>? ?? const {};
    final next = <String, String>{};
    final cells = <Map<String, Object>>[];
    for (final entry in coverage.entries) {
      if (cancelled()) throw const HttpException('Regions changed');
      final (x, y) = entry.key;
      final name = '8/$x/$y';
      final base = Uri.parse(url).replace(
        pathSegments: [
          ...Uri.parse(url).pathSegments.where((s) => s.isNotEmpty),
          'v1',
          'packs',
          map,
          '8',
          '$x',
          '$y',
        ],
      );
      var key = known[name] as String?;
      if (key == null || !await _present(cache, key)) {
        final response = await client
            .get(Uri.parse('$base.json'))
            .timeout(_timeout);
        if (response.statusCode != 200) {
          throw HttpException(
            'Search pack $name returned ${response.statusCode}',
          );
        }
        final meta =
            jsonDecode(utf8.decode(response.bodyBytes)) as Map<String, Object?>;
        if (meta['format'] != _format ||
            meta['release'] != map ||
            meta['cell'] != name) {
          throw const FormatException('Mismatched search pack');
        }
        final pack = _Asset(meta['pack']);
        final places = _Asset(meta['places']);
        key = sha256
            .convert(utf8.encode(pack.digest + places.digest))
            .toString();
        if (!await _present(cache, key)) {
          await Directory('$cache/$key').create(recursive: true);
          for (final (suffix, asset) in [
            ('.ogp', pack),
            ('.ogp.places', places),
          ]) {
            await asset.install(
              client,
              Uri.parse('$base$suffix'),
              File('$cache/$key/cell$suffix'),
              cancelled,
            );
          }
        }
      }
      next[name] = key;
      cells.add({
        'x': x,
        'y': y,
        'key': key,
        'tiles': entry.value.toList()..sort(),
      });
    }
    await Directory(dir).create(recursive: true);
    await File('$dir/packs.json').writeAsString(
      jsonEncode({'format': _format, 'release': map, 'cells': cells}),
      flush: true,
    );
    await check(dir);
    return next;
  }

  static Future<void> prune(String root, Iterable<String> keep) async {
    final cache = Directory('$root/packs');
    if (!await cache.exists()) return;
    final wanted = keep.toSet();
    await for (final d in cache.list(followLinks: false)) {
      if (d is Directory &&
          !wanted.contains(d.path.split(Platform.pathSeparator).last)) {
        await d.delete(recursive: true);
      }
    }
  }
}

class _Asset {
  _Asset(Object? asset) {
    if (asset case {'sha256': final String hash, 'bytes': final int size}
        when _digest.hasMatch(hash) && size > 0) {
      digest = hash;
      bytes = size;
    } else {
      throw const FormatException('Invalid search asset');
    }
  }
  late final String digest;
  late final int bytes;

  Future<void> install(
    http.Client client,
    Uri uri,
    File file,
    bool Function() cancelled,
  ) async {
    if (await file.exists() && await file.length() == bytes) return;
    final part = File('${file.path}.part');
    final response = await client
        .send(http.Request('GET', uri))
        .timeout(_timeout);
    if (response.statusCode != 200) {
      await response.stream.listen(null).cancel();
      throw HttpException('Search download returned ${response.statusCode}');
    }
    var count = 0;
    final output = await part.open(mode: FileMode.write);
    try {
      await for (final chunk in response.stream.timeout(_timeout)) {
        count += chunk.length;
        if (cancelled() || count > bytes) {
          throw const HttpException('Search download interrupted');
        }
        await output.writeFrom(chunk);
      }
      await output.flush();
    } finally {
      await output.close();
    }
    if (count != bytes || await _sha(part.path) != digest) {
      throw const FormatException('Search download failed verification');
    }
    await part.rename(file.path);
  }
}

Future<String> _sha(String path) => Isolate.run(
  () async => (await sha256.bind(File(path).openRead()).first).toString(),
);
