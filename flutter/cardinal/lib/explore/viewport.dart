import 'dart:math' as math;

import 'package:flutter/widgets.dart' hide Viewport;

import '../geocoder/geocoder.dart';
import '../map/map.dart';
import '../sheet/sheet.dart';

/// Read the map only after the camera settles. Retain the last viewport
/// when the keyboard or expanded sheet completely covers the map.
Viewport? Function() exploreViewport(BuildContext context) {
  final map = context.getInheritedWidgetOfExactType<MapScope>()?.controller;
  Viewport? previous;
  return () {
    if (!context.mounted || map == null) return null;
    if (map.camera == null) return null;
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
  };
}
