import 'dart:math' as math;

import 'package:flutter/widgets.dart' hide Viewport;

import '../geocoder/geocoder.dart';
import '../map/map.dart';
import '../sheet/sheet.dart';

/// The map draws under system bars. Use the same sheet inset as the camera.
Rect exploreMapArea(SheetView sheet) =>
    sheet.mapInsets.deflateRect(Offset.zero & sheet.geometry.size);

/// Read the map when Explore requests a refresh.
Viewport? Function() exploreViewport(BuildContext context) {
  final map = context.getInheritedWidgetOfExactType<MapScope>()?.controller;
  return () {
    if (!context.mounted || map == null) return null;
    if (map.camera == null) return null;
    final sheet = SheetScaffold.maybeViewOf(context);
    if (sheet == null) return null;
    final area = exploreMapArea(sheet);
    if (area.isEmpty) return null;
    final center = map.screenToLngLat(area.center);
    final corners = [
      area.topLeft,
      area.topRight,
      area.bottomLeft,
      area.bottomRight,
    ].map(map.screenToLngLat).nonNulls.toList();
    if (center == null || corners.length != 4) return null;
    // Sort around the center so a rotated view can cross the date line.
    double offset(double lon) => (lon - center.lng + 180) % 360;
    final lng = corners.map((p) => p.lng).toList()
      ..sort((a, b) => offset(a).compareTo(offset(b)));
    return (
      west: lng.first,
      south: corners.map((p) => p.lat).reduce(math.min),
      east: lng.last,
      north: corners.map((p) => p.lat).reduce(math.max),
    );
  };
}
