part of 'engine.dart';

enum PinStatus { current, available, updated }

const _areaReleases = {
  ReleaseKind.map,
  ReleaseKind.routing,
  ReleaseKind.transit,
};
const _areaKinds = {RegionKind.explicit, RegionKind.onDemand};

/// Published names sort by day and then by numeric revision (.10 follows .9).
final _releaseName = RegExp(r'^(\d{4}-\d{2}-\d{2})(?:\.(\d+))?$');

bool _newer(String next, String? current) {
  final n = _releaseName.firstMatch(next);
  if (n == null ||
      DateTime.tryParse(n[1]!)?.toIso8601String().split('T').first != n[1]) {
    throw const FormatException('Invalid release name');
  }
  if (current == null) return true;
  final c = _releaseName.firstMatch(current);
  if (c == null) throw const FormatException('Invalid pin');
  final day = n[1]!.compareTo(c[1]!);
  return day > 0 || day == 0 && int.parse(n[2] ?? '0') > int.parse(c[2] ?? '0');
}

/// Only map, routing and transit move together. Speech and search models
/// have their own downloads and pins.
extension PinUpdates on OfflineDownloads {
  Stream<bool> watchHasAreas() {
    final query = db.selectOnly(db.regions)
      ..addColumns([db.regions.id])
      ..where(db.regions.kind.equalsValue(RegionKind.explicit))
      ..limit(1);
    return query.watch().map((rows) => rows.isNotEmpty).distinct();
  }

  /// Read the pointer outside the download queue so a slow check doesn't
  /// delay opening the pinned map. Recheck the pins and areas in the queue.
  Future<PinStatus> refreshPins({
    required bool Function() online,
    required Future<void> Function(String? oldMap) changed,
    bool updateAreas = false,
    Future<void> Function(int bytes, int mapBytes)? checkSpace,
  }) async {
    if (!online()) return PinStatus.current;
    final pins = await pinned();
    if (!pins.keys.any(_areaReleases.contains) || !online()) {
      return PinStatus.current;
    }
    final latest = await bucket.releasePointer();
    return _serially(() async {
      final old = await pinned();
      bool newer = false;
      for (final kind in _areaReleases) {
        // Before the first area download only the map is pinned.
        if (kind != ReleaseKind.map && !old.containsKey(ReleaseKind.routing)) {
          continue;
        }
        final date = old[kind]?.date;
        final next = latest[kind.name] as String?;
        if (date == next) continue;
        if (next == null || !_newer(next, date)) {
          throw StateError('Missing or older ${kind.name} release');
        }
        newer = true;
      }
      if (!newer) return PinStatus.current;
      final areas = await (db.select(
        db.regions,
      )..where((r) => r.kind.equalsValue(RegionKind.explicit))).get();
      if (areas.isNotEmpty && (!updateAreas || !online())) {
        return PinStatus.available;
      }
      if (!online()) return PinStatus.current;
      if (areas.any(
        (r) => r.state != RegionState.ready && r.state != RegionState.failed,
      )) {
        throw StateError('An area is still downloading');
      }
      final removed = {
        for (final kind in _areaReleases)
          if (old[kind] case final pin?
              when areas.isEmpty || latest[kind.name] != pin.date)
            kind: pin.date,
      };
      final planner = Planner(bucket, native);
      final etags = await archiveEtags();
      final releases = old.containsKey(ReleaseKind.routing) || areas.isNotEmpty
          ? await planner.releases({}, latest: latest, etags: etags)
          : null;
      final plans = <({RegionRow area, OfflinePlan plan, Set<String> feeds})>[];
      var bytes = 0, mapBytes = 0;
      for (final area in areas) {
        if (!online()) return PinStatus.available;
        final polygon = GeoPolygon.fromJson(
          jsonDecode(area.polygon!) as List<Object?>,
        );
        final feeds =
            (await (db.select(
                  db.regionFeeds,
                )..where((f) => f.regionId.equals(area.id))).get())
                .map((f) => f.feedId)
                .toSet();
        final plan = await _plan(polygon, planner, releases!, etags);
        final totals = plan.totals(feeds);
        bytes += totals.downloadBytes;
        mapBytes += totals.mapBytes;
        plans.add((area: area, plan: plan, feeds: feeds));
      }
      if (plans.isNotEmpty) await checkSpace?.call(bytes, mapBytes);
      if (!online()) {
        return areas.isEmpty ? PinStatus.current : PinStatus.available;
      }

      // Commit every replacement and its queued work together. Until this
      // succeeds, the old regions and their files remain intact. After it,
      // normal download recovery can resume even if the process is killed.
      final obsolete = <FileRow>[];
      final chunks = await (db.select(
        db.chunks,
      )..where((c) => c.state.isNotInValues([ChunkState.deleted]))).get();
      await db.transaction(() async {
        await (db.delete(
          db.regions,
        )..where((r) => r.kind.isInValues(_areaKinds))).go();
        await (db.delete(
          db.releases,
        )..where((r) => r.kind.isInValues(_areaReleases))).go();
        await db.delete(db.archives).go();
        // Retain completed files on unchanged releases, including shared
        // tiles. Failed/partial transfers must get fresh download IDs.
        obsolete.addAll(
          await (db.delete(db.files)..where(
                (f) =>
                    f.kind.isInValues(_areaReleases) &
                    f.state.equalsValue(FileState.installed).not(),
              ))
              .goAndReturn(),
        );
        // Whole retired directories go below. Avoid materializing a row per
        // installed street tile in Dart just to delete their database entries.
        for (final kind in removed.keys) {
          await (db.delete(
            db.files,
          )..where((f) => f.kind.equalsValue(kind))).go();
        }
        if (releases != null) {
          await _pin(releases, includeMap: true);
        } else {
          await db
              .into(db.releases)
              .insert(
                ReleasesCompanion.insert(
                  kind: ReleaseKind.map,
                  date: latest['map']! as String,
                  pinnedAt: _clock(),
                ),
              );
        }
        for (final item in plans) {
          await _start(
            item.plan,
            feeds: item.feeds,
            name: item.area.name,
            replacing: item.area,
          );
        }
        obsolete.addAll(
          await (db.delete(db.files)..where(
                (f) =>
                    f.kind.isInValues(_areaReleases) &
                    notExistsQuery(
                      db.select(db.regionFiles)
                        ..where((ref) => ref.fileId.equalsExp(f.id)),
                    ),
              ))
              .goAndReturn(),
        );
        if (!online()) throw StateError('Offline mode was enabled');
      });

      await _notify(feedsChanged: true, filesRemoved: true);
      try {
        await changed(removed[ReleaseKind.map]);
      } on Object catch (e) {
        // The new plans are committed. A cache error mustn't strand downloads.
        debugPrint('offline: refreshing release caches: $e');
      }
      await _indexChanged();
      try {
        final cancel = [
          for (final f in obsolete)
            if (f.state == FileState.queued) 'f${f.id}',
          for (final c in chunks)
            if (c.state == ChunkState.queued) 'c${c.id}',
        ];
        if (cancel.isNotEmpty) await transfers.cancel(cancel);
      } on Object catch (e) {
        debugPrint('offline: cancelling obsolete downloads: $e');
      }
      for (final f in obsolete) {
        if (f.state == FileState.installed) {
          OfflineDownloads._deleteQuietly('$root/${f.installPath}');
        } else {
          OfflineDownloads._deleteQuietly(_incomingFile('f${f.id}'));
        }
      }
      for (final c in chunks) {
        OfflineDownloads._deleteQuietly(_incomingFile('c${c.id}'));
      }
      for (final MapEntry(key: kind, value: date) in removed.entries) {
        if (!_releaseName.hasMatch(date)) continue;
        final dir = Directory('$root/${kind.name}/$date');
        try {
          if (await dir.exists()) await dir.delete(recursive: true);
        } on FileSystemException catch (e) {
          debugPrint('offline: removing old ${kind.name} release: $e');
        }
      }
      await _pump();
      return PinStatus.updated;
    });
  }
}
