import 'dart:async';
import 'dart:convert';

import 'package:cardinal_address/lookup.dart';
import 'package:flutter/widgets.dart';
import 'package:http/http.dart' as http;

import '../store/store.dart';
import '../user_agent.dart';

/// A request to the geocoder failed.
class GeocoderException implements Exception {
  GeocoderException(this.message);

  final String message;

  @override
  String toString() => 'GeocoderException: $message';
}

/// What the map shows, in degrees.
typedef Viewport = ({double west, double south, double east, double north});

/// Finds places: online ([OnlineGeocoder]) or on the device ([OfflineGeocoder]).
abstract interface class Geocoder {
  /// Places matching [query], most relevant first.
  ///
  /// [prefix] matches the last word as a prefix, for search as you type; [typos]
  /// tolerates typos. Results near [focus] or the [viewport] rank higher.
  /// Completing [abort] cancels the search with [http.RequestAbortedException].
  Future<List<Place>> search(
    String query, {
    LngLat? focus,
    Viewport? viewport,
    String? lang,
    bool prefix = false,
    bool typos = false,
    int? limit,
    Future<void>? abort,
  });

  /// Only for shared links. The bounds describe the sender's pin and are
  /// deliberately finer than a normal search's quantized viewport.
  Future<List<Place>> searchSharedAddress(
    AddressLookup lookup, {
    Future<void>? abort,
  });

  /// The place with [id], a result ID such as `poi:97175`, or null if there's none.
  Future<Place?> place(String id, {String? lang, Future<void>? abort});
}

/// Whether [id] is local to the device. The offline index gives `local:<n>`
/// to a street joined from map tiles or a POI with neither a stable nor an
/// OSM ID. Shared addresses use `local:address:<digest>` in the place store.
bool isLocalPlaceId(String id) => id.startsWith('local:');

// Round online search coordinates here so every caller uses the same grid.
// Offline ranking and distances on the device keep their original precision.
const _steps = 20; // Cells per degree (0.05° grid).

int _cell(double scaled, int maximum) =>
    scaled == maximum ? maximum - 1 : scaled.floor();

/// Send the center of the cell containing the point, including at +180° or +90°.
String? _onlineFocus(LngLat focus) {
  if (!(focus.lon.abs() <= 180 && focus.lat.abs() <= 90)) return null;
  double center(double value, int limit) =>
      (_cell(value * _steps, limit * _steps) + 0.5) / _steps;
  return '${center(focus.lon, 180)},${center(focus.lat, 90)}';
}

String? _onlineViewport(Viewport view) {
  if (!(view.west.abs() <= 180 &&
      view.east.abs() <= 180 &&
      view.south >= -90 &&
      view.south <= view.north &&
      view.north <= 90)) {
    return null;
  }

  // Work in steps of 0.05° so coordinates already on the grid stay there.
  // Unwrap across the antimeridian before taking a width or midpoint.
  const world = 360 * _steps;
  final west = view.west * _steps - (view.west > view.east ? world : 0);
  final east = view.east * _steps;
  final south = view.south * _steps;
  final north = view.north * _steps;
  final small = east - west < 1 && north - south < 1;

  // A small view gets just the cell containing its center, even
  // when the edges straddle a grid line. Larger views round outwards.
  (int, int) bounds(double low, double high, int maximum) {
    if (!small && low != high) return (low.floor(), high.ceil());
    final cell = _cell((low + high) / 2, maximum);
    return (cell, cell + 1);
  }

  final (left, right) = bounds(west, east, 180 * _steps);
  final (bottom, top) = bounds(south, north, 90 * _steps);
  // Airmail takes the width modulo 360°, so a full world would look like a line.
  if (right - left >= world) return null;
  final w = left < -180 * _steps ? left + world : left;
  final e = right <= -180 * _steps ? right + world : right;
  return '${w / _steps},${bottom / _steps},${e / _steps},${top / _steps}';
}

/// Cardinal's geocoder server (airmail's `/v1` API; see `airmail_service/openapi.yaml`).
class OnlineGeocoder implements Geocoder {
  OnlineGeocoder(this.base, {http.Client? client})
    : _client = cardinalHttpClient(client);

  /// Where the API is: requests go to `<base>/v1/...`.
  final Uri base;
  final http.Client _client;

  @override
  Future<List<Place>> search(
    String query, {
    LngLat? focus,
    Viewport? viewport,
    String? lang,
    bool prefix = false,
    bool typos = false,
    int? limit,
    Future<void>? abort,
  }) {
    return _search({
      'q': query,
      'lang': ?lang,
      if (prefix) 'prefix': 'true',
      if (typos) 'typos': 'true',
      if (viewport != null) 'viewport': ?_onlineViewport(viewport),
      if (focus != null) 'focus': ?_onlineFocus(focus),
      if (limit != null) 'limit': '$limit',
    }, abort);
  }

  @override
  Future<List<Place>> searchSharedAddress(
    AddressLookup lookup, {
    Future<void>? abort,
  }) => _search(lookup.parameters, abort);

  Future<List<Place>> _search(
    Map<String, String> parameters,
    Future<void>? abort,
  ) async {
    final json = await _get('/v1/search', parameters, abort);
    return _results(json);
  }

  List<Place> _results(_Json json) => [
    for (final r in json['results'] as List<Object?>)
      placeFromResult(r as _Json),
  ];

  /// Explore ranks a limited page around the center of this exact map box.
  /// Send the selected expressions without the typed text or a location fix.
  Future<List<Place>> explore({
    required List<String> chips,
    required Viewport viewport,
    required String lang,
    Future<void>? abort,
  }) async {
    final (:west, :south, :east, :north) = viewport;
    if (!(west.abs() <= 180 &&
        east.abs() <= 180 &&
        west != east &&
        south >= -90 &&
        south < north &&
        north <= 90)) {
      throw GeocoderException('Invalid Explore viewport');
    }
    final request =
        http.AbortableRequest('POST', _uri('/v1/explore'), abortTrigger: abort)
          ..headers['Content-Type'] = 'application/json'
          ..body = jsonEncode({
            'chips': chips,
            'bbox': [west, south, east, north],
            'lang': lang,
            'limit': 50,
          });
    return _results(await _send(request));
  }

  @override
  Future<Place?> place(String id, {String? lang, Future<void>? abort}) async {
    // The server doesn't know the device's IDs, or points other apps asked for.
    if (isLocalPlaceId(id) || pointOfPlaceId(id) != null) return null;
    try {
      final json = await _get('/v1/place', {'id': id, 'lang': ?lang}, abort);
      return placeFromResult(json['result'] as _Json);
    } on _NotFound {
      return null;
    }
  }

  Future<_Json> _get(
    String path,
    Map<String, String> query,
    Future<void>? abort,
  ) => _send(
    http.AbortableRequest('GET', _uri(path, query), abortTrigger: abort),
  );

  Uri _uri(String path, [Map<String, String>? query]) {
    final basePath = base.path.endsWith('/')
        ? base.path.substring(0, base.path.length - 1)
        : base.path;
    return base.replace(path: '$basePath$path', queryParameters: query);
  }

  Future<_Json> _send(http.AbortableRequest request) async {
    final uri = request.url;
    final response = await http.Response.fromStream(
      await _client.send(request),
    );
    if (response.statusCode == 404) {
      throw _NotFound();
    }
    if (response.statusCode != 200) {
      throw GeocoderException(
        '${response.statusCode} from $uri: ${_problem(response)}',
      );
    }
    return jsonDecode(utf8.decode(response.bodyBytes)) as _Json;
  }

  /// The detail of an RFC 9457 problem, or the body.
  static String _problem(http.Response response) {
    try {
      final json = jsonDecode(response.body) as _Json;
      return (json['detail'] ?? json['title'] ?? response.body).toString();
    } on FormatException {
      return response.body;
    }
  }

  void close() => _client.close();
}

class _NotFound implements Exception {}

typedef _Json = Map<String, Object?>;

/// A geocoder result (the API's `Result`) as a [Place].
Place placeFromResult(Map<String, Object?> result) {
  final center = result['center'] as List<Object?>;
  final feature = result['feature'] as _Json?;
  final bbox = feature?['bbox'] as List<Object?>?;
  final geometry = feature?['geometry'] as _Json?;
  final address = result['address'] as _Json?;
  final matchedAddress = result['matched_address'] as _Json?;
  final poi = result['poi'] as _Json?;
  final osm = result['osm'] as _Json?;
  final tags = osm?['tags'] as _Json?;
  return Place(
    id: result['id'] as String,
    kind: result['kind'] as String,
    version: (poi?['version'] ?? osm?['version']) as int?,
    name: result['name'] as String?,
    countryCode: result['country_code'] as String?,
    center: LngLat(_double(center[0]), _double(center[1])),
    bbox: bbox == null
        ? null
        : Bounds(
            west: _double(bbox[0]),
            south: _double(bbox[1]),
            east: _double(bbox[2]),
            north: _double(bbox[3]),
          ),
    // A point says no more than the center.
    shape: geometry == null || geometry['type'] == 'Point' ? null : geometry,
    address: address == null ? null : Address.fromJson(address),
    matchedAddress: matchedAddress == null
        ? null
        : Address.fromJson(matchedAddress),
    admins: [
      for (final a in result['admins'] as List<Object?>? ?? const [])
        AdminRef.fromJson(a as _Json),
    ],
    tags: {
      for (final MapEntry(:key, :value) in (tags ?? const {}).entries)
        if (value is String) key: value,
    },
    osm: switch ((OsmElement.typeNamed(osm?['type'] as String?), osm?['id'])) {
      (final type?, final int id) => OsmElement(type, id),
      _ => null,
    },
  );
}

double _double(Object? n) => (n as num).toDouble();

/// Provides the geocoders to the widgets below it: search goes to [online] unless
/// offline mode (`offline/offline_mode.dart`) keeps it on the device, at [offline].
class GeocoderScope extends InheritedWidget {
  const GeocoderScope({
    super.key,
    required this.online,
    required this.offline,
    required super.child,
  });

  /// The geocoder server.
  final Geocoder online;

  /// The geocoder on the device, over the offline areas.
  final Geocoder offline;

  static GeocoderScope of(BuildContext context) =>
      context.getInheritedWidgetOfExactType<GeocoderScope>()!;

  /// [online] if [online] is what's asked for, otherwise [offline].
  Geocoder chosen({required bool online}) => online ? this.online : offline;

  @override
  bool updateShouldNotify(GeocoderScope oldWidget) =>
      online != oldWidget.online || offline != oldWidget.offline;
}
