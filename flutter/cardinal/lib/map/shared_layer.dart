import 'dart:async';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart' show listEquals, setEquals;
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';

import '../shared_maps/controller.dart';
import '../shared_maps/model.dart';
import '../shared_maps/open_place.dart';
import '../store/store.dart' show isPublicPlaceId;
import 'overlays.dart';

const sharedSource = 'shared-places';
const _icon = 'shared-group';
const _empty = {'type': 'FeatureCollection', 'features': <Object>[]};

void addSharedLayers(Map<String, Object?> style) {
  (style['sources'] as Map<String, Object?>)[sharedSource] = {
    'type': 'geojson',
    'data': _empty,
  };
  (style['layers'] as List<Object?>).add({
    'id': 'shared-markers',
    'type': 'symbol',
    'source': sharedSource,
    'layout': {'icon-image': _icon, 'icon-allow-overlap': true},
  });
}

/// Only coordinates and ephemeral hit-test IDs go to Sparkle. Shared names,
/// notes and member IDs stay in the UI with attribution and report controls.
typedef SharedHit = ({String map, String? list, String place});
typedef SharedMarker = ({SharedHit hit, double lon, double lat});

/// Choose the first selected copy, keeping non-public IDs local to their
/// map. Saved markers can take precedence without changing layer selection.
Iterable<SharedMarker> shownSharedMarkers(Iterable<SharedMap> maps) sync* {
  final seen = <(String?, String)>{};
  for (final map in maps) {
    if (!map.joined || map.visible == false) continue;
    for (final place in map.places) {
      if (!place.visible) continue;
      final key = (isPublicPlaceId(place.id) ? null : map.id, place.id);
      if (!seen.add(key)) continue;
      yield (
        hit: (map: map.id, list: place.list, place: place.id),
        lon: place.lon,
        lat: place.lat,
      );
    }
  }
}

class SharedMapLayer {
  SharedMapLayer({
    required this.maps,
    required this.map,
    required this.overlays,
    required this.pixelRatio,
    this.painter = sharedMarker,
  });

  final SharedMaps maps;
  final SparkleMapController map;
  final MapOverlays overlays;
  final double pixelRatio;
  final Future<SpriteImageInput> Function(double ratio) painter;

  final _hits = <int, SharedHit>{};
  int _next = 1;
  bool _disposed = false;
  bool _painted = false;
  bool _painting = false;
  List<SharedMap>? _shown;
  List<SharedMarker>? _markers;
  Set<String> _savedIds = const {};

  /// Prefer every visible Saved marker, including the default star, even
  /// when the shared copy has older coordinates. Reviews stay in the sheet.
  void preferSaved(Set<String> ids) {
    if (setEquals(_savedIds, ids)) return;
    _savedIds = ids;
    _shown = null;
    _update();
  }

  void start() {
    maps.addListener(_update);
    overlays.addListener(_update);
    _update();
  }

  void dispose() {
    _disposed = true;
    maps.removeListener(_update);
    overlays.removeListener(_update);
    _hits.clear();
    _shown = null;
    _markers = null;
  }

  SharedHit? hit(BigInt id) => _hits[id.toInt()];

  void _update() {
    final current = overlays.shown ? maps.maps : null;
    // A reattached controller can replay the previous layer's GeoJSON,
    // including when we start with overlays already hidden.
    if (_disposed || (_markers != null && identical(current, _shown))) return;
    _shown = current;
    final markers = current == null
        ? const <SharedMarker>[]
        : shownSharedMarkers(current)
              .where(
                (marker) =>
                    _savedIds.isEmpty ||
                    !_savedIds.contains(
                      sharedSheetId(marker.hit.map, marker.hit.place),
                    ),
              )
              .toList();
    // A new profile, note or sync indicator doesn't change the marker
    // geometry. Preserve the active hit IDs during those changes.
    if (listEquals(markers, _markers)) return;
    if (markers.isNotEmpty && !_painted) {
      if (!_painting) unawaited(_paint());
      return;
    }
    _markers = markers;
    _hits.clear();
    if (markers.isEmpty) {
      map.setGeoJson(sharedSource, _empty);
      return;
    }
    final features = <Object>[];
    for (final p in markers) {
      final id = _next++;
      _hits[id] = p.hit;
      features.add({
        'type': 'Feature',
        'id': id,
        'properties': const <String, Object?>{},
        'geometry': {
          'type': 'Point',
          'coordinates': [p.lon, p.lat],
        },
      });
    }
    map.setGeoJson(sharedSource, {
      'type': 'FeatureCollection',
      'features': features,
    });
  }

  Future<void> _paint() async {
    _painting = true;
    try {
      final sprite = await painter(pixelRatio);
      if (_disposed) return;
      map.addImages([sprite]);
      _painted = true;
      _shown = null;
      _update();
    } finally {
      _painting = false;
    }
  }
}

/// A two-person marker with a white rim, independent of the map's theme.
Future<SpriteImageInput> sharedMarker(double ratio) async {
  final size = (34 * ratio).ceil();
  final recorder = ui.PictureRecorder();
  final c = Canvas(recorder)..scale(ratio);
  final white = Paint()..color = Colors.white;
  final teal = Paint()..color = const Color(0xff006e70);
  c
    ..drawCircle(
      const Offset(17, 18),
      15,
      Paint()..color = const Color(0x40000000),
    )
    ..drawCircle(const Offset(17, 17), 15, white)
    ..drawCircle(const Offset(17, 17), 13, teal);
  for (final x in [21.5, 13.0]) {
    c
      ..drawCircle(Offset(x, 13), 3.1, white)
      ..drawOval(
        Rect.fromCenter(center: Offset(x, 21), width: 11, height: 6.8),
        white,
      );
  }
  final picture = recorder.endRecording();
  final image = await picture.toImage(size, size);
  picture.dispose();
  final bytes = await image.toByteData();
  image.dispose();
  return SpriteImageInput(
    name: _icon,
    pixels: bytes!.buffer.asUint8List(bytes.offsetInBytes, bytes.lengthInBytes),
    width: size,
    height: size,
    pixelRatio: ratio,
  );
}
