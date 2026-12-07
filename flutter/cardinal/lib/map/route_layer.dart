/// Routes on the map: their lines, the start's marker, the destination's pin, and a
/// callout with each route's travel time.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart' show Color;
import 'package:routing/routing.dart';

import '../directions/callouts.dart';
import '../directions/format.dart';
import '../directions/route_tones.dart';
import '../directions/transit_plan.dart';
import '../store/store.dart';

/// The style's GeoJSON source for the routes' lines, the start, and the destination.
const routeSource = 'route';

/// The style's GeoJSON source for the callouts, which change as the map moves.
const routeCalloutSource = 'route-callouts';

/// The style's GeoJSON source for a transit journey's legs and the stops it boards and
/// leaves vehicles at.
const transitSource = 'transit';

/// The style's GeoJSON source for the route being navigated: the whole line ahead, and
/// the part traveled drawn over it.
const navigationSource = 'navigation';

/// The style's GeoJSON source for a nearby route's detail: its trip's line and stops,
/// the stop the rider gets on at, and its vehicles.
const nearbyRouteSource = 'nearby-route';

/// The style's GeoJSON source for the marker that shows where along the selected route
/// its graph is being scrubbed.
const scrubSource = 'route-scrub';

/// The property of a callout saying which route it's for.
const routeIndexProperty = 'route';

/// The route whose callout was tapped, by index. The map hears the tap, and the
/// directions page, if one's showing, knows what to do with it.
final routeTaps = StreamController<int>.broadcast();

const empty = {'type': 'FeatureCollection', 'features': <Object>[]};

const _selectedColor = '#3b81de';
const _selectedCasing = '#1a4c90';
const _alternateColor = '#7f8a99';
const _alternateCasing = '#4a525c';

Map<String, Object?> _line(
  String id,
  String color,
  double width, {
  required bool selected,
}) => {
  'id': id,
  'type': 'line',
  'source': routeSource,
  'filter': [
    'all',
    [
      '==',
      ['get', 'role'],
      'line',
    ],
    [
      '==',
      ['get', 'selected'],
      selected,
    ],
  ],
  'layout': {'line-cap': 'round', 'line-join': 'round'},
  'paint': {'line-color': color, 'line-width': width},
};

/// `#rrggbb` for [color], whose alpha is left out.
String _css(Color color) {
  final rgb = color.toARGB32() & 0xffffff;
  return '#${rgb.toRadixString(16).padLeft(6, '0')}';
}

/// What the `level` property of a slowdown's line is, and the tone it's drawn in.
List<Object?> _trafficColor(TrafficTones tones) => [
  'match',
  ['get', 'level'],
  'moderate',
  _css(tones.moderate),
  'heavy',
  _css(tones.heavy),
  _css(tones.severe),
];

/// The slowdowns along a route's line: drawn over its fill, as wide, from [source]'s
/// features of [role], in [tones]. Butt-ended, so each begins and ends where the
/// traffic changes, the fill's own round ends and joins showing at the route's.
Map<String, Object?> _trafficLine(
  String id,
  String source,
  String role,
  TrafficTones tones,
) => {
  'id': id,
  'type': 'line',
  'source': source,
  'filter': _roleFilter(role),
  'layout': {'line-cap': 'butt', 'line-join': 'round'},
  'paint': {'line-color': _trafficColor(tones), 'line-width': 6},
};

/// Adds the sources for routes and the layers that draw them to [style], a MapLibre
/// style: the lines under the first symbol layer, so labels stay on top, with the selected
/// route over the others and its slowdowns over it; and the pin and callouts above
/// everything. [dark] is whether the style is dark, for the slowdowns' tones.
void addRouteLayers(Map<String, Object?> style, {bool dark = false}) {
  final traffic = dark ? TrafficTones.dark : TrafficTones.light;
  final sources = style['sources'] as Map<String, Object?>;
  sources[routeSource] = {'type': 'geojson', 'data': empty};
  sources[routeCalloutSource] = {'type': 'geojson', 'data': empty};
  sources[transitSource] = {'type': 'geojson', 'data': empty};
  sources[navigationSource] = {'type': 'geojson', 'data': empty};
  sources[nearbyRouteSource] = {'type': 'geojson', 'data': empty};
  sources[scrubSource] = {'type': 'geojson', 'data': empty};
  final layers = style['layers'] as List<Object?>;
  final firstSymbol = layers.indexWhere((l) => (l as Map)['type'] == 'symbol');
  layers.insertAll(firstSymbol < 0 ? layers.length : firstSymbol, [
    _line('route-alternate-casing', _alternateCasing, 11, selected: false),
    _line('route-alternate', _alternateColor, 8, selected: false),
    _line('route-selected-casing', _selectedCasing, 9, selected: true),
    _line('route-selected', _selectedColor, 6, selected: true),
    _trafficLine('route-selected-traffic', routeSource, 'traffic', traffic),
    ..._transitLayers,
    ..._nearbyRouteLines,
    ..._navigationLayers(traffic),
  ]);
  layers.addAll([
    ..._nearbyRouteMarkers,
    {
      'id': 'route-start',
      'type': 'circle',
      'source': routeSource,
      'filter': [
        '==',
        ['get', 'role'],
        'start',
      ],
      'paint': {
        'circle-radius': 6,
        'circle-color': '#ffffff',
        'circle-stroke-color': '#333333',
        'circle-stroke-width': 3,
      },
    },
    {
      'id': 'route-destination',
      'type': 'symbol',
      'source': routeSource,
      'filter': [
        '==',
        ['get', 'role'],
        'pin',
      ],
      'layout': {
        'icon-image': [
          'case',
          ['get', 'dark'],
          'selection_pin_dark',
          'selection_pin',
        ],
        'icon-anchor': 'bottom',
        'icon-allow-overlap': true,
        'icon-ignore-placement': true,
      },
    },
    // Over the lines and the pins, under the callouts, which name the routes.
    {
      'id': 'route-scrub',
      'type': 'circle',
      'source': scrubSource,
      'paint': {
        'circle-radius': 7,
        'circle-color': _selectedCasing,
        'circle-stroke-color': '#ffffff',
        'circle-stroke-width': 3,
        'circle-opacity': ['get', 'opacity'],
        'circle-stroke-opacity': ['get', 'opacity'],
      },
    },
    {
      'id': 'route-callouts',
      'type': 'symbol',
      'source': routeCalloutSource,
      // A bubble drawn by `tool/callout_sprite.py`, stretched to fit the text, with its
      // arrow's tip on the route: the text sits above the point by the arrow and the body
      // under the text. Callouts never give way to labels or hide them.
      'layout': {
        'icon-image': 'route_callout',
        'icon-text-fit': 'both',
        'icon-text-fit-padding': [1, 2, 1, 2],
        'icon-allow-overlap': true,
        'icon-ignore-placement': true,
        'text-field': ['get', 'duration'],
        'text-font': ['Roboto Medium'],
        'text-size': 12,
        'text-anchor': 'bottom',
        'text-offset': [0, -1.1],
        'text-allow-overlap': true,
        'text-ignore-placement': true,
      },
      'paint': {'text-color': '#ffffff'},
    },
  ]);
}

/// The stretches of [line] that traffic slows down, by [congestion], one for each
/// segment of it ([DirectionsRoute.congestion]): each a run of segments of one level,
/// moderate, heavy or severe, with its points from the first segment's start to the
/// last's end. None if [congestion] doesn't have one for each segment, which is none
/// without traffic data.
List<({DirectionsCongestion level, List<DirectionsPoint> points})>
trafficStretches(
  List<DirectionsPoint> line,
  List<DirectionsCongestion> congestion,
) {
  if (congestion.isEmpty || congestion.length + 1 != line.length) {
    return const [];
  }
  final stretches =
      <({DirectionsCongestion level, List<DirectionsPoint> points})>[];
  var k = 0;
  while (k < congestion.length) {
    final level = congestion[k];
    var end = k + 1;
    while (end < congestion.length && congestion[end] == level) {
      end++;
    }
    if (isSlowdown(level)) {
      stretches.add((level: level, points: line.sublist(k, end + 1)));
    }
    k = end;
  }
  return stretches;
}

/// [line]'s slowdowns ([trafficStretches]) as GeoJSON features of [role].
List<Map<String, Object?>> _trafficFeatures(
  String role,
  List<DirectionsPoint> line,
  List<DirectionsCongestion> congestion,
) => [
  for (final stretch in trafficStretches(line, congestion))
    {
      'type': 'Feature',
      'properties': {'role': role, 'level': stretch.level.name},
      'geometry': {
        'type': 'LineString',
        'coordinates': [
          for (final p in stretch.points) [p.lng, p.lat],
        ],
      },
    },
];

/// [routes]' lines, the selected one's slowdowns, a marker at [start], and the pin at
/// [destination], as GeoJSON.
///
/// [start] is null when the trip starts where you are, which the map already marks.
/// Only the selected route shows its traffic: the others are grey, quieter than it, and
/// their rows' graphs show theirs.
Map<String, Object?> routesGeoJson(
  List<DirectionsRoute> routes, {
  required int selected,
  required LngLat? destination,
  required bool dark,
  LngLat? start,
}) => {
  'type': 'FeatureCollection',
  'features': [
    for (final (index, route) in routes.indexed)
      {
        'type': 'Feature',
        'properties': {'role': 'line', 'selected': index == selected},
        'geometry': {
          'type': 'LineString',
          'coordinates': [
            for (final p in route.geometry) [p.lng, p.lat],
          ],
        },
      },
    if (selected >= 0 && selected < routes.length)
      ..._trafficFeatures(
        'traffic',
        routes[selected].geometry,
        routes[selected].congestion,
      ),
    if (start != null)
      {
        'type': 'Feature',
        'properties': {'role': 'start'},
        'geometry': {
          'type': 'Point',
          'coordinates': [start.lon, start.lat],
        },
      },
    if (destination != null)
      {
        'type': 'Feature',
        'properties': {'role': 'pin', 'dark': dark},
        'geometry': {
          'type': 'Point',
          'coordinates': [destination.lon, destination.lat],
        },
      },
  ],
};

/// The scrub marker at [point], [opacity] opaque, as GeoJSON: nothing without a point.
Map<String, Object?> scrubGeoJson(
  DirectionsPoint? point, {
  double opacity = 1,
}) => {
  'type': 'FeatureCollection',
  'features': [
    if (point != null)
      {
        'type': 'Feature',
        'properties': {'opacity': opacity},
        'geometry': {
          'type': 'Point',
          'coordinates': [point.lng, point.lat],
        },
      },
  ],
};

/// [callouts], each showing its route's travel time, as GeoJSON.
Map<String, Object?> calloutsGeoJson(
  List<Callout> callouts,
  List<DirectionsRoute> routes,
) => {
  'type': 'FeatureCollection',
  'features': [
    for (final callout in callouts)
      {
        'type': 'Feature',
        // The map only reports taps on features with IDs, and zero means none.
        'id': callout.route + 1,
        'properties': {
          routeIndexProperty: callout.route.toString(),
          'duration': formatDuration(routes[callout.route].duration),
        },
        'geometry': {
          'type': 'Point',
          'coordinates': [callout.lng, callout.lat],
        },
      },
  ],
};

/// The route being navigated: the line ahead in the selected route's colors with its
/// slowdowns in [traffic]'s tones, and the part traveled over them in the alternate
/// routes' grayer ones. Placeholders, until the navigation screen's colors are designed.
List<Map<String, Object?>> _navigationLayers(TrafficTones traffic) => [
  for (final (role, casing, color) in [
    ('ahead', _selectedCasing, _selectedColor),
    ('traveled', _alternateCasing, _alternateColor),
  ]) ...[
    {
      'id': 'navigation-$role-casing',
      'type': 'line',
      'source': navigationSource,
      'filter': _roleFilter(role),
      'layout': {'line-cap': 'round', 'line-join': 'round'},
      'paint': {'line-color': casing, 'line-width': 9},
    },
    {
      'id': 'navigation-$role',
      'type': 'line',
      'source': navigationSource,
      'filter': _roleFilter(role),
      'layout': {'line-cap': 'round', 'line-join': 'round'},
      'paint': {'line-color': color, 'line-width': 6},
    },
    if (role == 'ahead')
      _trafficLine(
        'navigation-ahead-traffic',
        navigationSource,
        'traffic',
        traffic,
      ),
  ],
];

/// The part of [line] traveled so far: its points up to [geometryIndex], the point at or
/// before where you are, then [at], where you are on it.
///
/// The navigation session gives [geometryIndex] and [at] with each fix. The traveled
/// line ends at [at] rather than at the chevron, which glides a fix behind; the
/// chevron's disk covers the gap.
List<DirectionsPoint> traveledLine(
  List<DirectionsPoint> line,
  int geometryIndex,
  DirectionsPoint at,
) {
  if (line.isEmpty) return const [];
  final last = geometryIndex.clamp(0, line.length - 1);
  return [...line.take(last + 1), at];
}

/// [line], the route being navigated, ahead, with its slowdowns by [congestion] (one
/// for each of its segments, or none), and [traveled] over them, as GeoJSON.
Map<String, Object?> navigationGeoJson(
  List<DirectionsPoint> line,
  List<DirectionsPoint> traveled, {
  List<DirectionsCongestion> congestion = const [],
}) => {
  'type': 'FeatureCollection',
  'features': [
    ..._trafficFeatures('traffic', line, congestion),
    for (final (role, points) in [('ahead', line), ('traveled', traveled)])
      if (points.length >= 2)
        {
          'type': 'Feature',
          'properties': {'role': role},
          'geometry': {
            'type': 'LineString',
            'coordinates': [
              for (final p in points) [p.lng, p.lat],
            ],
          },
        },
  ],
};

List<Object?> _roleFilter(String role) => [
  '==',
  ['get', 'role'],
  role,
];

/// A journey's walks dashed in the selected route's color, and its rides in their routes'
/// colors over a darker casing, with a dot where the rider gets on or off.
final _transitLayers = <Map<String, Object?>>[
  {
    'id': 'transit-street',
    'type': 'line',
    'source': transitSource,
    'filter': _roleFilter('street'),
    'layout': {'line-cap': 'butt', 'line-join': 'round'},
    'paint': {
      'line-color': [
        'to-color',
        ['get', 'color'],
      ],
      'line-width': 4,
      'line-dasharray': [1.2, 1],
    },
  },
  {
    'id': 'transit-ride-casing',
    'type': 'line',
    'source': transitSource,
    'filter': _roleFilter('ride'),
    'layout': {'line-cap': 'round', 'line-join': 'round'},
    'paint': {
      'line-color': [
        'to-color',
        ['get', 'casing'],
      ],
      'line-width': _rideWidth + 2 * _rideCasing,
    },
  },
  {
    'id': 'transit-ride',
    'type': 'line',
    'source': transitSource,
    'filter': _roleFilter('ride'),
    'layout': {'line-cap': 'round', 'line-join': 'round'},
    'paint': {
      'line-color': [
        'to-color',
        ['get', 'color'],
      ],
      'line-width': _rideWidth,
    },
  },
  // The stops a ride stops at between its two ends: beads on its line, twice as wide as
  // it ([_rideWidth]), in its color with its casing, and a dot in its text color 0.7
  // times as wide at the center; from zoom 13, below which they'd run together.
  {
    'id': 'transit-ride-stops',
    'type': 'circle',
    'source': transitSource,
    'minzoom': 13,
    'filter': _roleFilter('ride-stop'),
    'paint': {
      'circle-radius': _rideWidth,
      'circle-color': [
        'to-color',
        ['get', 'color'],
      ],
      'circle-stroke-color': [
        'to-color',
        ['get', 'casing'],
      ],
      'circle-stroke-width': _rideCasing,
    },
  },
  {
    'id': 'transit-ride-stop-dots',
    'type': 'circle',
    'source': transitSource,
    'minzoom': 13,
    'filter': _roleFilter('ride-stop'),
    'paint': {
      'circle-radius': _rideWidth * 0.7 / 2,
      'circle-color': [
        'to-color',
        ['get', 'dot'],
      ],
    },
  },
  // Where the rider gets on and off, larger, over the beads.
  {
    'id': 'transit-stops',
    'type': 'circle',
    'source': transitSource,
    'filter': _roleFilter('stop'),
    'paint': {
      'circle-radius': 4,
      'circle-color': '#ffffff',
      'circle-stroke-color': '#333333',
      'circle-stroke-width': 2,
    },
  },
];

/// How wide a ride's line is drawn, and its casing on either side, in logical pixels.
const _rideWidth = 6.0;
const _rideCasing = 1.5;

/// The color a ride is drawn in when its route has none.
const _defaultRideColor = '#3b81de';

/// How the map draws a ride: along [shape], in [route]'s colors, with its [stops]
/// (its ends included) where they're known.
typedef DrawnRide = ({
  List<DirectionsPoint> shape,
  TransitRoute? route,
  List<StopVisit>? stops,
});

/// [journey]'s legs and the stops it boards and leaves vehicles at, as GeoJSON, with
/// each ride in [rides], by its index in [Journey.legs], drawn as it says rather than
/// as the plan has it: another departure between the same two stops.
///
/// Each ride's stops between its ends, those it stops at, are beads on its line
/// ('ride-stop'), in its colors, dimmed as it is, with a dot in a color that stands out
/// on them: the route's text color, or else black or white.
///
/// With [current], as go mode draws the journey it follows, that leg is drawn as ever
/// and every other is dimmed: grey for the legs done, toward grey for those to come.
/// While it's a ride, the first [passed] of its beads, those behind the rider, are
/// grey as a leg done is.
Map<String, Object?> journeyGeoJson(
  Journey? journey, {
  Map<int, DrawnRide> rides = const {},
  int? current,
  int passed = 0,
}) => {
  'type': 'FeatureCollection',
  'features': [
    if (journey != null)
      for (final (i, leg) in journey.legs.indexed)
        if (_drawn(leg, rides[i]) case (:final shape, :final route, stops: _)
            when shape.length >= 2)
          {
            'type': 'Feature',
            'properties': switch (leg) {
              TransitLeg() => () {
                final color = _dim(
                  _hex(route?.color) ?? _defaultRideColor,
                  current,
                  i,
                );
                return {
                  'role': 'ride',
                  'color': color,
                  'casing': _darker(color),
                };
              }(),
              StreetLeg() => {
                'role': 'street',
                'color': _dim(_selectedColor, current, i),
              },
            },
            'geometry': {
              'type': 'LineString',
              'coordinates': [
                for (final p in shape) [p.lng, p.lat],
              ],
            },
          },
    if (journey != null)
      for (final (i, leg) in journey.legs.indexed)
        if (leg is TransitLeg)
          if (_drawn(leg, rides[i]) case (
            shape: _,
            :final route,
            stops: final stops?,
          ))
            ..._beads(
              stops,
              route ?? leg.route,
              current: current,
              leg: i,
              passed: i == current ? passed : 0,
            ),
    if (journey != null)
      for (final ride in journey.rides)
        for (final visit in [ride.boarding, ride.alighting])
          if (visit.stop.point case final p?)
            {
              'type': 'Feature',
              'properties': {'role': 'stop'},
              'geometry': {
                'type': 'Point',
                'coordinates': [p.lng, p.lat],
              },
            },
  ],
};

/// The grey of a leg done.
const _doneColor = '#9aa0a6';

/// [hex] for leg [leg] while [current] is the leg the rider is on: as it is for that
/// one, or with no [current]; grey for one before it; toward grey for one after.
String _dim(String hex, int? current, int leg) {
  if (current == null || leg == current) return hex;
  if (leg < current) return _doneColor;
  final value = int.parse(hex.substring(1), radix: 16);
  const grey = 0xc4;
  int mix(int c) => (c * 0.45 + grey * 0.55).round();
  final r = mix(value >> 16 & 0xff);
  final g = mix(value >> 8 & 0xff);
  final b = mix(value & 0xff);
  return '#${[r, g, b].map((c) => c.toRadixString(16).padLeft(2, '0')).join()}';
}

/// How [leg] is drawn: as [ride] says, or as the plan has it.
DrawnRide _drawn(JourneyLeg leg, DrawnRide? ride) =>
    ride ??
    switch (leg) {
      TransitLeg() => (shape: leg.shape, route: leg.route, stops: leg.stops),
      StreetLeg() => (shape: leg.shape, route: null, stops: null),
    };

/// The beads of a ride along [stops] on [route], the [leg]th of its journey: one for
/// each stop it stops at between its ends, the first [passed] of them grey.
Iterable<Map<String, Object?>> _beads(
  List<StopVisit> stops,
  TransitRoute? route, {
  required int? current,
  required int leg,
  required int passed,
}) sync* {
  final own = _hex(route?.color) ?? _defaultRideColor;
  final text = _hex(route?.textColor);
  var n = 0;
  for (final visit in stops.skip(1).take(math.max(0, stops.length - 2))) {
    if (visit.skipped) continue;
    final behind = n++ < passed;
    final p = visit.stop.point;
    if (p == null) continue;
    final color = behind ? _doneColor : _dim(own, current, leg);
    yield {
      'type': 'Feature',
      'properties': {
        'role': 'ride-stop',
        'color': color,
        'casing': _darker(color),
        'dot': color == own && text != null ? text : _contrast(color),
      },
      'geometry': {
        'type': 'Point',
        'coordinates': [p.lng, p.lat],
      },
    };
  }
}

/// Black or white, whichever stands out more on [hex].
String _contrast(String hex) {
  final value = int.parse(hex.substring(1), radix: 16);
  double channel(int c) {
    final v = c / 255;
    return v <= 0.03928
        ? v / 12.92
        : math.pow((v + 0.055) / 1.055, 2.4).toDouble();
  }

  final luminance =
      0.2126 * channel(value >> 16 & 0xff) +
      0.7152 * channel(value >> 8 & 0xff) +
      0.0722 * channel(value & 0xff);
  // Where black's contrast ratio on it beats white's.
  return (luminance + 0.05) / 0.05 > 1.05 / (luminance + 0.05)
      ? '#000000'
      : '#ffffff';
}

/// `#RRGGBB` for a GTFS color, or null if it isn't one.
String? _hex(String? color) =>
    color != null && RegExp(r'^[0-9a-fA-F]{6}$').hasMatch(color)
    ? '#$color'
    : null;

/// [hex] at half its brightness, for a casing.
String _darker(String hex) {
  final value = int.parse(hex.substring(1), radix: 16);
  final r = (value >> 16 & 0xff) ~/ 2;
  final g = (value >> 8 & 0xff) ~/ 2;
  final b = (value & 0xff) ~/ 2;
  return '#${[r, g, b].map((c) => c.toRadixString(16).padLeft(2, '0')).join()}';
}

List<Object?> _nearbyRole(String role) => [
  '==',
  ['get', 'role'],
  role,
];

/// A nearby route's trip in its color over a darker casing, with its stops as small
/// dots, under the map's labels; and under it, the trip before the rider's stop, at half
/// the width, with a casing scaled down alike and no stops.
final _nearbyRouteLines = <Map<String, Object?>>[
  {
    'id': 'nearby-route-before-casing',
    'type': 'line',
    'source': nearbyRouteSource,
    'filter': _nearbyRole('before'),
    'layout': {'line-cap': 'round', 'line-join': 'round'},
    'paint': {
      'line-color': [
        'to-color',
        ['get', 'casing'],
      ],
      'line-width': 4.5,
    },
  },
  {
    'id': 'nearby-route-before',
    'type': 'line',
    'source': nearbyRouteSource,
    'filter': _nearbyRole('before'),
    'layout': {'line-cap': 'round', 'line-join': 'round'},
    'paint': {
      'line-color': [
        'to-color',
        ['get', 'color'],
      ],
      'line-width': 3,
    },
  },
  {
    'id': 'nearby-route-casing',
    'type': 'line',
    'source': nearbyRouteSource,
    'filter': _nearbyRole('line'),
    'layout': {'line-cap': 'round', 'line-join': 'round'},
    'paint': {
      'line-color': [
        'to-color',
        ['get', 'casing'],
      ],
      'line-width': 9,
    },
  },
  {
    'id': 'nearby-route-line',
    'type': 'line',
    'source': nearbyRouteSource,
    'filter': _nearbyRole('line'),
    'layout': {'line-cap': 'round', 'line-join': 'round'},
    'paint': {
      'line-color': [
        'to-color',
        ['get', 'color'],
      ],
      'line-width': 6,
    },
  },
  {
    'id': 'nearby-route-stops',
    'type': 'circle',
    'source': nearbyRouteSource,
    'filter': _nearbyRole('stop'),
    'paint': {
      'circle-radius': 3.5,
      'circle-color': '#ffffff',
      'circle-stroke-color': [
        'to-color',
        ['get', 'casing'],
      ],
      'circle-stroke-width': 2,
    },
  },
];

/// The stop the rider gets on at, larger, and the route's vehicles, each with a pointer
/// the way it's heading when that's known, above everything.
final _nearbyRouteMarkers = <Map<String, Object?>>[
  {
    'id': 'nearby-route-boarding',
    'type': 'circle',
    'source': nearbyRouteSource,
    'filter': _nearbyRole('boarding'),
    'paint': {
      'circle-radius': 7,
      'circle-color': '#ffffff',
      'circle-stroke-color': [
        'to-color',
        ['get', 'casing'],
      ],
      'circle-stroke-width': 4,
    },
  },
  {
    'id': 'nearby-route-headings',
    'type': 'symbol',
    'source': nearbyRouteSource,
    'filter': _nearbyRole('heading'),
    'layout': {
      'icon-image': ['get', 'icon'],
      'icon-rotate': ['get', 'bearing'],
      'icon-rotation-alignment': 'map',
      'icon-allow-overlap': true,
      'icon-ignore-placement': true,
    },
  },
  {
    'id': 'nearby-route-vehicles',
    'type': 'symbol',
    'source': nearbyRouteSource,
    'filter': _nearbyRole('vehicle'),
    'layout': {
      'icon-image': ['get', 'icon'],
      'icon-allow-overlap': true,
      'icon-ignore-placement': true,
    },
  },
];

/// A nearby route's detail as GeoJSON: [ride]'s line and its stops, from [boarding],
/// emphasized, to its end, in [route]'s color, and the trip before it, [shapeToStop],
/// without stops; and [vehicles], drawn with [vehicleIcon] and turned to their bearing
/// by [headingIcon] when they have one.
///
/// A stay-seated ride is drawn trip by trip ([nearbyRideLines]), each later trip's line
/// and stops in its own route's color (or [route]'s, when it has none).
Map<String, Object?> nearbyRouteGeoJson({
  required TransitRoute? route,
  required TransitLeg? ride,
  List<DirectionsPoint> shapeToStop = const [],
  required StopRef? boarding,
  required List<TransitVehicle> vehicles,
  required String vehicleIcon,
  required String headingIcon,
}) {
  final color = _hex(route?.color) ?? _defaultRideColor;
  final casing = _darker(color);
  Map<String, Object?> point(DirectionsPoint p, Map<String, Object?> props) => {
    'type': 'Feature',
    'properties': props,
    'geometry': {
      'type': 'Point',
      'coordinates': [p.lng, p.lat],
    },
  };
  Map<String, Object?> line(
    String role,
    List<DirectionsPoint> points,
    String color,
  ) => {
    'type': 'Feature',
    'properties': {'role': role, 'color': color, 'casing': _darker(color)},
    'geometry': {
      'type': 'LineString',
      'coordinates': [
        for (final p in points) [p.lng, p.lat],
      ],
    },
  };
  final lines = ride == null ? const <NearbyRideLine>[] : nearbyRideLines(ride);
  String colorOf(NearbyRideLine piece) =>
      piece.segment == 0 ? color : _hex(piece.route?.color) ?? color;
  return {
    'type': 'FeatureCollection',
    'features': [
      if (ride != null && shapeToStop.length >= 2)
        line('before', shapeToStop, color),
      for (final piece in lines)
        if (piece.points.length >= 2)
          line('line', piece.points, colorOf(piece)),
      for (final piece in lines)
        for (final visit in piece.stops)
          if (visit.stop.point case final p?)
            point(p, {'role': 'stop', 'casing': _darker(colorOf(piece))}),
      if (boarding?.point case final p?)
        point(p, {'role': 'boarding', 'casing': casing}),
      for (final v in vehicles)
        if (v.point case final p?) ...[
          if (v.bearing case final bearing?)
            point(p, {
              'role': 'heading',
              'icon': headingIcon,
              'bearing': bearing,
            }),
          point(p, {'role': 'vehicle', 'icon': vehicleIcon}),
        ],
    ],
  };
}

/// One trip's part of a ride's line, for the map.
typedef NearbyRideLine = ({
  /// Which of the ride's segments it is: 0 for the trip boarded, or a ride on one trip.
  int segment,

  /// Its trip's route, or null for a ride on one trip.
  TransitRoute? route,

  /// Its part of the ride's shape.
  List<DirectionsPoint> points,

  /// Its stops after the boarding stop, each once: a join at one stop is the arriving
  /// trip's.
  List<StopVisit> stops,
});

/// [ride]'s line and stops trip by trip: one for a ride on one trip, and one for each
/// trip of a stay-seated ride.
///
/// The shape is cut where each trip ends, at the point of it nearest that trip's last
/// stop, searched for from the last cut on: the first point within [_joinMeters] that's
/// nearer than the next one, or else the nearest. Each line begins where the one before
/// it ends, so they meet without a gap.
List<NearbyRideLine> nearbyRideLines(TransitLeg ride) {
  final shape = ride.shape;
  final stops = ride.stops;
  final segments = ride.segments;
  if (segments.length < 2) {
    return [
      (segment: 0, route: null, points: shape, stops: stops.skip(1).toList()),
    ];
  }
  final last = stops.length - 1;
  final lines = <NearbyRideLine>[];
  var cut = 0;
  var nextStop = 1;
  for (final (s, segment) in segments.indexed) {
    final to = segment.lastStop.clamp(0, last);
    final end = s == segments.length - 1
        ? shape.length - 1
        : _nearestFrom(shape, cut, stops[to].stop.point);
    final from = math.min(cut, end);
    lines.add((
      segment: s,
      route: segment.route,
      points: shape.isEmpty ? const [] : shape.sublist(from, end + 1),
      stops: [for (var i = nextStop; i <= to; i++) stops[i]],
    ));
    cut = end;
    nextStop = math.max(nextStop, to + 1);
  }
  return lines;
}

/// How near a ride's shape passes a trip's last stop where the trip ends, in meters.
const _joinMeters = 30.0;

/// The index of [shape]'s point from [from] on where it reaches [stop] (see
/// [nearbyRideLines]); [from] when there's no stop to look for.
int _nearestFrom(List<DirectionsPoint> shape, int from, DirectionsPoint? stop) {
  if (stop == null || from >= shape.length) {
    return math.min(from, math.max(0, shape.length - 1));
  }
  final scale = math.cos(stop.lat * math.pi / 180);
  double meters(DirectionsPoint p) {
    final dx = (p.lng - stop.lng) * scale;
    final dy = p.lat - stop.lat;
    return math.sqrt(dx * dx + dy * dy) * 111195;
  }

  var nearest = from;
  var nearestMeters = double.infinity;
  for (var i = from; i < shape.length; i++) {
    final d = meters(shape[i]);
    final rising = i + 1 >= shape.length || meters(shape[i + 1]) >= d;
    if (d <= _joinMeters && rising) return i;
    if (d < nearestMeters) {
      nearest = i;
      nearestMeters = d;
    }
  }
  return nearest;
}
