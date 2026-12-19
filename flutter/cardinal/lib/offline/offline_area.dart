/// The device's offline area: a routing release's street tiles and a transit release's
/// timetables, opened once and shared by street directions and transit plans.
///
/// Its releases are the ones downloads pinned (`downloads/engine.dart`), once a region
/// is ready. A dev build can point at releases put in place by hand instead, with the
/// `CARDINAL_ROUTING_RELEASE` and `CARDINAL_TRANSIT_RELEASE` defines (see `config.dart`).
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path_provider/path_provider.dart';
import 'package:routing/routing.dart';

import '../config.dart';
import '../geocoder/search_index.dart';
import '../geocoder/search_packs.dart';
import '../map/tile_cache.dart';
import 'downloads/bucket.dart';
import 'downloads/database.dart';
import 'downloads/engine.dart';
import 'downloads/transfers.dart';

/// One offline area, as the releases are laid out under the offline root, the same as
/// the bucket's `releases/`:
///
/// - `routing/<date>/tiles/`, the street tiles, loose: `{level}/nnn/nnn/nnn.gph`;
/// - `transit/<date>/`, a transit build over those tiles: `timetables/` and
///   `transfers/`, which writes its `prepared/` beside them on first open, and
///   `realtime.json`, the GTFS-RT URLs of its feeds.
///
/// Downloads tell it when files arrive or go ([offlineChanged]).
class OfflineArea implements OfflineListener {
  OfflineArea({
    required this.routing,
    this.transitBuild,
    this.valhallaBuildId,
    this.traffic,
    @visibleForTesting Future<OfflineRouter> Function()? openRouter,
    @visibleForTesting Future<OfflineTransit> Function()? openTransit,
  }) : _openRouterWith = openRouter,
       _openTransitWith = openTransit;

  /// The routing release's directory, `routing/<date>`.
  final String routing;

  /// The routing release's name, as in `routing/<name>`, for developer session logs.
  String get routingRelease => routing
      .split('/')
      .lastWhere((part) => part.isNotEmpty, orElse: () => routing);

  /// The transit release's directory, `transit/<date>`, or null if no transit release
  /// is pinned: no region took any feeds, so the area has no timetables.
  final String? transitBuild;

  /// Whether the area has transit: a transit release with timetables.
  bool get hasTransit => transitBuild != null;

  /// The routing release's Valhalla build, when known: the router then opens with no
  /// tiles yet, and refuses tiles of another build.
  final int? valhallaBuildId;

  /// The checked profile available to this router, independent of the map release.
  final ValueListenable<TrafficPriors?>? traffic;

  final Future<OfflineRouter> Function()? _openRouterWith;
  final Future<OfflineTransit> Function()? _openTransitWith;

  String get _tiles => '$routing/tiles';

  /// The street router over the area's tiles, opened on first use. Prefer [useRouter],
  /// which keeps it open while the call runs.
  Future<OfflineRouter> get router => (_router ??= _openedRouter()).value;
  _Opened<OfflineRouter>? _router;

  _Opened<OfflineRouter> _openedRouter() {
    late final OfflineRouter router;
    void update() {
      if (router.isDisposed) return;
      if (traffic?.value case final priors?) {
        router.setTraffic(priors: priors);
      } else {
        router.clearTraffic();
      }
    }

    return _Opened(
      _openRouter().then((opened) {
        router = opened;
        if (traffic?.value != null) update();
        traffic?.addListener(update);
        return opened;
      }),
      free: (r) {
        traffic?.removeListener(update);
        if (!r.isDisposed) r.dispose();
      },
    );
  }

  Future<OfflineRouter> _openRouter() =>
      _openRouterWith?.call() ??
      _timed('street router open', () async {
        await initRouting();
        return OfflineRouter.open(
          tileSets: [_tiles],
          expectedBuildId: valhallaBuildId,
        );
      });

  /// Runs [work] with the router, which stays open until it's done even if downloads
  /// delete files meanwhile (the next call then gets a router opened afresh).
  Future<R> useRouter<R>(Future<R> Function(OfflineRouter router) work) =>
      _use(_router ??= _openedRouter(), work);

  /// Transit planning over the area's timetables and tiles, opened on first use. This
  /// takes seconds, and the first open of a build takes longer, as it prepares its
  /// transfer tables. Prefer [useTransit].
  ///
  /// The build's manifest lists every feed it was built with; the area holds only some
  /// of their timetables, and those are the feeds it loads. Without [hasTransit], it
  /// throws [NoOfflineTransit].
  Future<OfflineTransit> get transit => (_transit ??= _openedTransit()).value;
  _Opened<OfflineTransit>? _transit;

  _Opened<OfflineTransit> _openedTransit() =>
      _Opened(_openTransit(), free: (t) => t.isDisposed ? null : t.dispose());

  Future<OfflineTransit> _openTransit() async {
    final build = transitBuild;
    if (build == null) throw const NoOfflineTransit();
    return _openTransitWith?.call() ??
        _timed('transit open', () async {
          await initRouting();
          final feeds = await _feeds();
          debugPrint('offline: transit feeds ${feeds.join(', ')}');
          return OfflineTransit.open(
            build: build,
            feeds: feeds,
            tileSets: [_tiles],
            expectedBuildId: valhallaBuildId,
          );
        });
  }

  /// Runs [work] with the transit planner, as [useRouter] does with the router.
  Future<R> useTransit<R>(Future<R> Function(OfflineTransit transit) work) =>
      _use(_transit ??= _openedTransit(), work);

  static Future<R> _use<T extends Object, R>(
    _Opened<T> opened,
    Future<R> Function(T value) work,
  ) async {
    opened.users++;
    try {
      return await work(await opened.value);
    } finally {
      opened.users--;
      if (opened.retired && opened.users == 0) await opened.dispose();
    }
  }

  /// The feeds the manifest lists whose timetables are in the area, by ID. (A build put
  /// in place by hand lists every feed it was built with; downloads list only theirs.)
  Future<List<String>> _feeds() async {
    final transitBuild = this.transitBuild;
    if (transitBuild == null) return const [];
    final manifest = File('$transitBuild/transfers/manifest.json');
    final listed =
        jsonDecode(await manifest.readAsString()) as Map<String, Object?>;
    final ids = <String>[
      for (final feed in listed['feeds'] as List<Object?>? ?? const [])
        if (feed case {'id': final String id}) id,
    ];
    return [
      for (final id in ids)
        if (await File('$transitBuild/timetables/$id.timetable').exists()) id,
    ]..sort();
  }

  /// Makes files that arrived usable: the router and transit planner find new street
  /// tiles, and when the feeds changed, transit opens again on next use (its feeds are
  /// fixed when it opens). One that failed to open tries again on next use.
  ///
  /// When files were removed, both open again on next use: an open router keeps a
  /// deleted file mapped, and its space taken, until it is dropped. Each old one is
  /// dropped once the calls running on it finish.
  @override
  Future<void> offlineChanged({
    required bool feedsChanged,
    bool filesRemoved = false,
  }) async {
    if (feedsChanged || filesRemoved) _realtime = null;
    if (_router case final opened?) {
      final router = await _settled(opened.value);
      if (router == null || filesRemoved) {
        _router = null;
        await opened.retire();
      } else {
        await router.refreshTiles();
      }
    }
    if (_transit case final opened?) {
      final transit = await _settled(opened.value);
      if (transit == null || feedsChanged || filesRemoved) {
        _transit = null;
        await opened.retire();
      } else {
        await transit.refreshTiles();
      }
    }
  }

  static Future<T?> _settled<T extends Object>(Future<T> opening) async {
    try {
      return await opening;
    } on Object {
      return null;
    }
  }

  /// The GTFS-RT messages of the area's feeds, as `realtime.json` lists them. It lists
  /// every feed of the release; the area's are those whose timetables it holds.
  Future<List<RealtimeSource>> get realtimeSources => _realtime ??= () async {
    final transitBuild = this.transitBuild;
    if (transitBuild == null) return const <RealtimeSource>[];
    final file = File('$transitBuild/realtime.json');
    if (!await file.exists()) return const <RealtimeSource>[];
    final json = jsonDecode(await file.readAsString()) as Map<String, Object?>;
    final feeds = (await _feeds()).toSet();
    return [
      for (final feed in json['feeds'] as List<Object?>? ?? const [])
        if (feed case {'id': final String id, 'url': final String url}
            when feeds.contains(id))
          RealtimeSource(feed: id, url: Uri.parse(url), upstreamUrl: url),
    ];
  }();
  Future<List<RealtimeSource>>? _realtime;

  /// Whether the area's streets reach [lat], [lng]: whether the tiles hold the
  /// quarter-degree square it's in.
  Future<bool> covers(double lat, double lng) =>
      File('$_tiles/${_levelTwoTile(lat, lng)}').exists();

  /// The path of the level 2 tile holding [lat], [lng], under the tiles. Level 2 tiles are
  /// a quarter of a degree on a side, numbered by row from the south pole and column from
  /// the antimeridian, and tile 789349 is `2/000/789/349.gph`.
  static String _levelTwoTile(double lat, double lng) {
    final row = ((lat + 90) * 4).floor().clamp(0, 719);
    final column = ((lng + 180) * 4).floor().clamp(0, 1439);
    final id = (row * 1440 + column).toString().padLeft(9, '0');
    return '2/${id.substring(0, 3)}/${id.substring(3, 6)}/${id.substring(6)}.gph';
  }
}

/// A router or transit planner being opened or open, and how many calls use it.
/// The offline area has no transit: no region took any feeds.
class NoOfflineTransit implements Exception {
  const NoOfflineTransit();

  @override
  String toString() => 'NoOfflineTransit';
}

class _Opened<T extends Object> {
  _Opened(this.value, {required this.free});

  final Future<T> value;

  /// Frees the native object.
  final void Function(T value) free;
  var users = 0;

  /// Replaced: dropped once no call uses it.
  var retired = false;

  Future<void> retire() async {
    retired = true;
    if (users == 0) await dispose();
  }

  /// Frees it now (its mapped files with it) rather than when it's collected.
  Future<void> dispose() async {
    try {
      free(await value);
    } on Object {
      // It never opened.
    }
  }
}

/// One GTFS-RT message an area's feed publishes.
@immutable
class RealtimeSource {
  const RealtimeSource({
    required this.feed,
    required this.url,
    this.upstreamUrl,
  });

  /// The feed's ID in the transit build.
  final String feed;
  final Uri url;

  /// The exact URL spelling in the release manifest, for the cache key.
  final String? upstreamUrl;

  /// What the message carries. `realtime.json` doesn't say, so it's read from the URL's
  /// file name or its `feed_type`, never the rest of the URL: King County's trip updates
  /// are in a bucket named `kcm-alerts-realtime-prod`. A message that's none of these, or
  /// several, is combined.
  TransitFeedKind get kind {
    final name = [
      url.pathSegments.lastOrNull ?? '',
      url.queryParameters['feed_type'] ?? '',
    ].join(' ').toLowerCase().replaceAll(RegExp('[^a-z ]'), '');
    final kinds = {
      if (name.contains('alert')) TransitFeedKind.alerts,
      if (name.contains('vehicle')) TransitFeedKind.vehiclePositions,
      if (name.contains('trip')) TransitFeedKind.tripUpdates,
    };
    return kinds.length == 1 ? kinds.single : TransitFeedKind.combined;
  }
}

/// The app's offline downloads and the offline area they make, for directions and the
/// map. The area appears once a region is ready, so it is looked for on each use until
/// then.
class OfflineAreas {
  OfflineAreas(this.downloads, {Future<SearchIndex?>? search, this.traffic})
    : search = search ?? Future.value();

  /// Downloads, opened (null if this build has no [releasesUrl]).
  final Future<OfflineDownloads?> downloads;
  final ValueListenable<TrafficPriors?>? traffic;

  /// Offline search's index, kept in step with the ready regions by [downloads]. Null
  /// if the offline folder can't be found.
  final Future<SearchIndex?> search;

  /// Starts downloads on the app's database and folder: handling downloads that ended
  /// while the app was away, and finishing deletions; and offline search's index.
  factory OfflineAreas.open({ValueListenable<TrafficPriors?>? traffic}) {
    final search = () async {
      try {
        final index = SearchIndex(
          root: '${await offlineFolder()}/search',
          wofUrl: wofUrl,
          packs: searchPacksUrl.isEmpty ? null : SearchPacks(searchPacksUrl),
        );
        await index.load();
        return index;
      } on Object catch (e) {
        debugPrint('offline: search index did not open: $e');
        return null;
      }
    }();
    return OfflineAreas(
      () async {
        if (releasesUrl.isEmpty) return null;
        final downloads = OfflineDownloads(
          db: OfflineDatabase.open(),
          root: await offlineFolder(),
          bucket: Bucket(Uri.parse(releasesUrl)),
          transfers: BackgroundTransfers(),
          indexer: await search,
        );
        try {
          await downloads.open();
        } on Object catch (e) {
          debugPrint('offline: downloads did not open: $e');
        }
        return downloads;
      }(),
      search: search,
      traffic: traffic,
    );
  }

  OfflineArea? _area;
  final tileChanges = ValueNotifier<int>(0);

  /// Called after the pins change and the old native readers retire. Future
  /// calls must open the new paths, even when a previous open was in flight.
  Future<void> releasesChanged(String? oldMap) async {
    final engine = await downloads;
    final previous = await _opening ?? _area;
    _area = null;
    if (previous != null) {
      engine?.removeListener(previous);
      await previous.offlineChanged(feedsChanged: true, filesRemoved: true);
    }
    if (oldMap == null) return;
    try {
      await purgeTileCaches(await getApplicationCacheDirectory(), oldMap);
    } on Object catch (e) {
      debugPrint('offline: opening tile cache: $e');
    }
    tileChanges.value++;
  }

  /// The area being opened, while it is: callers that ask meanwhile get the same one.
  Future<OfflineArea?>? _opening;

  /// The offline area, or null if there's none yet.
  ///
  /// Opened once: two callers asking before the first has its answer would otherwise
  /// each open an area, and each area listens to the downloads for as long as they last.
  /// Having none isn't kept, so the next call looks again.
  Future<OfflineArea?> area() async {
    if (_area case final area?) return area;
    return _opening ??= () async {
      try {
        return _area = await configuredOfflineArea(
          await downloads,
          traffic: traffic,
        );
      } finally {
        _opening = null;
      }
    }();
  }

  /// Where the map's tiles come from. With [releasesUrl], the accelerator at [tilesUrl]
  /// serves the pinned map release (`<url>/<release>/planet.json`), read after the
  /// downloaded tiles of that release; without, [tilesUrl] is a TileJSON URL as is.
  Future<({String tileJson, String? basemap})> tiles({
    Future<bool> Function()? offline,
  }) async {
    final downloads = await this.downloads;
    if (downloads == null) return (tileJson: tilesUrl, basemap: null);
    final release = await downloads.mapRelease(offline: offline);
    if (release == null) {
      throw StateError(
        'no map release: none pinned, and latest.json unreadable',
      );
    }
    return (
      tileJson: '$tilesUrl/$release/planet.json',
      basemap: downloads.basemapPath(release),
    );
  }
}

/// The offline area, or null if there's none yet: the releases [routingRelease] and
/// [transitRelease] if this build was pointed at some, or else those [downloads] pinned,
/// once a region is ready. It is under [offlineFolder].
Future<OfflineArea?> configuredOfflineArea(
  OfflineDownloads? downloads, {
  ValueListenable<TrafficPriors?>? traffic,
}) async {
  final root = downloads?.root ?? await offlineFolder();
  if (routingRelease.isNotEmpty && transitRelease.isNotEmpty) {
    return OfflineArea(
      traffic: traffic,
      routing: '$root/routing/$routingRelease',
      transitBuild: '$root/transit/$transitRelease',
    );
  }
  final releases = await downloads?.readyReleases();
  if (releases == null) return null;
  final area = OfflineArea(
    traffic: traffic,
    routing: '$root/routing/${releases.routing}',
    transitBuild: switch (releases.transit) {
      final transit? => '$root/transit/$transit',
      null => null,
    },
    valhallaBuildId: releases.valhallaBuildId,
  );
  downloads!.addListener(area);
  return area;
}

/// The offline folder: [offlineRoot] if set, or else the app's `offline/` folder in its
/// external files on Android (its support folder elsewhere).
Future<String> offlineFolder() async =>
    offlineRoot.isNotEmpty ? offlineRoot : await _appOfflineFolder();

Future<String> _appOfflineFolder() async {
  Directory? base;
  try {
    base = await getExternalStorageDirectory();
  } on Object {
    base = null;
  }
  base ??= await getApplicationSupportDirectory();
  return '${base.path}/offline';
}

/// Runs [open], logging how long it took, for measuring on a device.
Future<T> _timed<T>(String what, Future<T> Function() open) async {
  final watch = Stopwatch()..start();
  try {
    return await open();
  } on TransitOpenError catch (e) {
    debugPrint('offline: $what failed: ${e.message}');
    rethrow;
  } on OpenError catch (e) {
    debugPrint('offline: $what failed: ${e.kind.name}: ${e.message}');
    rethrow;
  } finally {
    debugPrint('cardinal-timing: $what ${watch.elapsedMilliseconds} ms');
  }
}
