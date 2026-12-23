import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:geocoder/geocoder.dart' as rust;
import 'package:sparkle/offline.dart' as sparkle;
import 'package:sparkle/sparkle.dart' show ClickedFeature, SparkleMapController;

import '../map/map.dart';
import '../offline/downloads/geometry.dart';
import '../offline/offline_scope.dart';
import '../place/kinds.dart';
import '../sheet/sheet.dart';
import '../store/store.dart';

typedef ExplorePlaces = List<Map<String, String>>;

typedef ExploreResults = ({List<Place> places, String? message});
typedef _Snapshot = ({ExplorePlaces tags, rust.ExploreWindow window});

/// One sheet's view of the downloaded basemap. A null snapshot means unknown
/// coverage, including a partially downloaded view. Never count that as zero.
class ExploreInventory {
  ExploreInventory({
    required this.basemap,
    required this.viewport,
    this.map,
    this.load = _load,
    this.decode = _decode,
  });

  factory ExploreInventory.of(BuildContext context) {
    final downloads = context
        .getInheritedWidgetOfExactType<OfflineScope>()
        ?.downloads;
    final map = context.getInheritedWidgetOfExactType<MapScope>()?.controller;
    GeoRect? previous;
    return ExploreInventory(
      // MapScope.tilesOf can resolve an unpinned release over the network.
      // Only read the pinned release already in the downloads database.
      map: map,
      basemap: () async => (await downloads)?.basemap(),
      viewport: () {
        if (!context.mounted || map == null) return null;
        // A world view can wrap several times, aliasing the four corners to
        // what looks like a small area. It is far beyond the tile budget.
        final camera = map.camera;
        if (camera == null || camera.zoom < 9) return null;
        final sheet = SheetScaffold.maybeViewOf(context);
        if (sheet == null) return null;
        final covered =
            EdgeInsets.only(top: sheet.geometry.padding.top) + sheet.obscured;
        final area = covered.deflateRect(Offset.zero & sheet.geometry.size);
        // A search can cover the whole map. Retain the last unobscured view.
        if (area.isEmpty) return previous;
        final center = map.screenToLngLat(area.center);
        final corners = [
          area.topLeft,
          area.topRight,
          area.bottomLeft,
          area.bottomRight,
        ].map(map.screenToLngLat).nonNulls.toList();
        if (center == null || corners.length != 4) return null;
        // Same bounding rectangle as Search, including a rotated map or
        // longitudes on either side of the date line.
        double offset(double lon) => (lon - center.lng + 180) % 360;
        final lng = corners.map((p) => p.lng).toList()
          ..sort((a, b) => offset(a).compareTo(offset(b)));
        return previous = (
          west: lng.first,
          south: corners.map((p) => p.lat).reduce(math.min),
          east: lng.last,
          north: corners.map((p) => p.lat).reduce(math.max),
        );
      },
    );
  }

  final SparkleMapController? map;
  final Future<String?> Function() basemap;
  final GeoRect? Function() viewport;
  final Future<List<sparkle.BasemapTile>> Function(
    String,
    List<sparkle.BasemapTileKey>,
  )
  load;
  final Future<rust.ExploreWindow?> Function(GeoRect, List<rust.GeocoderTile>)
  decode;

  (String, GeoRect)? _key;
  Future<_Snapshot?>? _snapshot;

  Future<ExplorePlaces?> read() async => (await _current())?.tags;

  /// Reuse the same native tile snapshot as the chip suggestions. Results
  /// are ordered around the center of the unobscured map.
  Future<ExploreResults> search(List<String> chips) async {
    if (chips.length > 16) {
      return (places: const <Place>[], message: 'Choose up to 16 filters.');
    }
    final snapshot = await _current();
    if (snapshot == null) {
      return (
        places: const <Place>[],
        message: 'Zoom in on a downloaded area to see places.',
      );
    }
    final hits = await snapshot.window.search(
      chips: chips,
      limit: BigInt.from(10),
    );
    if (hits == null) {
      return (
        places: const <Place>[],
        message: 'Update your downloaded map to use Explore here.',
      );
    }
    return (
      places: await Future.wait([
        for (final hit in hits)
          placeFromMapFeature(
            ClickedFeature(
              source: 'openmaptiles',
              sourceLayer: hit.layer,
              tileZ: 14,
              tileX: hit.x,
              tileY: hit.y,
              id: hit.id,
              lng: hit.lon,
              lat: hit.lat,
              properties: hit.properties,
            ),
            map,
          ),
      ]),
      message: hits.isEmpty ? 'No matching places in this area.' : null,
    );
  }

  Future<_Snapshot?> _current() async {
    try {
      final path = await basemap();
      if (path == null) return null;
      final bounds = viewport();
      if (bounds == null) return null;
      final key = (path, bounds);
      if (key == _key) return await _snapshot;
      _key = key;
      final job = _snapshot = _read(path, bounds);
      _Snapshot? result;
      try {
        result = await job;
        return result;
      } finally {
        // Retry partial coverage after a download finishes. A slower earlier
        // read mustn't erase a snapshot from the user's new camera position.
        if (result == null && identical(job, _snapshot)) {
          _key = null;
          _snapshot = null;
        }
      }
    } catch (error) {
      debugPrint('Explore inventory unavailable (${error.runtimeType}).');
      return null;
    }
  }

  Future<_Snapshot?> _read(String path, GeoRect bounds) async {
    const z = 14;
    const side = 1 << z;
    if (bounds.north <= bounds.south || bounds.west == bounds.east) return null;
    final (west, north) = SlippyTiles.at(z, bounds.north, bounds.west);
    final (east, south) = SlippyTiles.at(z, bounds.south, bounds.east);
    final columns = east - west + 1 + (bounds.west > bounds.east ? side : 0);
    if (columns * (south - north + 1) > 25) return null;
    final missing = {
      for (var x = west; x < west + columns; x++)
        for (var y = north; y <= south; y++)
          sparkle.BasemapTileKey(z: z, x: x % side, y: y),
    };
    final tiles = <rust.GeocoderTile>[];
    var bytes = 0;
    for (final t in await load(path, missing.toList())) {
      bytes += t.data.length;
      if (bytes > 8 * 1024 * 1024 ||
          !missing.remove(sparkle.BasemapTileKey(z: t.z, x: t.x, y: t.y))) {
        return null;
      }
      tiles.add(rust.GeocoderTile(z: t.z, x: t.x, y: t.y, data: t.data));
    }
    if (missing.isNotEmpty) return null;
    final window = await decode(bounds, tiles);
    if (window == null) return null;
    final places = await window.inventory();
    // Older releases only had the style subclass for some kinds. Recover
    // unambiguous ones just as placeFromPoi does, never replacing a real tag.
    for (final tags in places) {
      final value = tags.remove('subclass');
      if (value == null || kindKeys.any(tags.containsKey)) continue;
      final tag = kindTagOfValue(value);
      if (tag != null) tags[tag.$1] = tag.$2;
    }
    return (tags: places, window: window);
  }

  static Future<List<sparkle.BasemapTile>> _load(
    String path,
    List<sparkle.BasemapTileKey> keys,
  ) async {
    await sparkle.initSparkle();
    return sparkle.basemapReadTiles(path: path, keys: keys);
  }

  static Future<rust.ExploreWindow?> _decode(
    GeoRect b,
    List<rust.GeocoderTile> tiles,
  ) async {
    await rust.initGeocoder();
    return rust.ExploreWindow.decode(
      tiles: tiles,
      west: b.west,
      south: b.south,
      east: b.east,
      north: b.north,
    );
  }
}
