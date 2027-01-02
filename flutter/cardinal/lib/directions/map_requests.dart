/// Directions and places other apps ask for: from Apple Maps, which hands trips to
/// routing apps; from anything that opens a `geo-navigation:` URL, which the system
/// sends the default navigation app; and from `geo:` links to places and addresses.
/// `MapRequests.swift` receives them on iOS. Android sends NAVIGATE
/// intents for the phone here too. Android Auto uses the same parser.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:geolocator/geolocator.dart' show Geolocator;
import 'package:go_router/go_router.dart';

import '../geocoder/geocoder.dart';
import '../map/location.dart' show LocationSource, locationAllowed;
import '../offline/offline_mode.dart';
import '../routes.dart';
import '../store/store.dart';
import '../ui/toast.dart';
import 'route_source.dart';

/// A place a request names: where you are, a point (with what the asking app knows of
/// it), or text to look up (an address or a place's name).
@immutable
class RequestedPlace {
  const RequestedPlace.myLocation()
    : myLocation = true,
      point = null,
      query = null,
      name = null,
      address = null,
      countryCode = null,
      city = null,
      region = null;

  const RequestedPlace.point(
    LngLat this.point, {
    this.name,
    this.address,
    this.countryCode,
    this.city,
    this.region,
  }) : myLocation = false,
       query = null;

  const RequestedPlace.query(String this.query)
    : myLocation = false,
      point = null,
      name = null,
      address = null,
      countryCode = null,
      city = null,
      region = null;

  final bool myLocation;
  final LngLat? point;
  final String? query;
  final String? name;
  final Address? address;
  final String? countryCode;
  final String? city;
  final String? region;

  /// What a message from `MapRequests.swift` says of one end of a trip; null for none.
  static RequestedPlace? fromMessage(Object? message) {
    if (message is! Map) return null;
    if (message['current'] == true) return const RequestedPlace.myLocation();
    String? text(String key) => switch (message[key]) {
      final String s when s.trim().isNotEmpty => s.trim(),
      _ => null,
    };
    final lat = message['lat'];
    final lng = message['lng'];
    if (lat is num && lng is num) {
      final street = text('street');
      final housenumber = text('housenumber');
      final postcode = text('postcode');
      return RequestedPlace.point(
        LngLat(lng.toDouble(), lat.toDouble()),
        name: text('name'),
        address: street == null && housenumber == null && postcode == null
            ? null
            : Address(
                street: street,
                housenumber: housenumber,
                postcode: postcode,
              ),
        countryCode: text('countryCode'),
        city: text('city'),
        region: text('region'),
      );
    }
    final address = text('address') ?? text('name');
    return address == null ? null : RequestedPlace.query(address);
  }

  /// A `geo-navigation:` URL's value: `<lat>,<lng>`, or an address or place's name.
  static RequestedPlace? fromText(String? text) {
    final trimmed = text?.trim();
    if (trimmed == null || trimmed.isEmpty) return null;
    if (_coordinate.firstMatch(trimmed) case final m?) {
      final lat = double.parse(m[1]!);
      final lng = double.parse(m[2]!);
      if (lat.abs() <= 90 && lng.abs() <= 180) {
        return RequestedPlace.point(LngLat(lng, lat));
      }
    }
    return RequestedPlace.query(trimmed);
  }

  static final _coordinate = RegExp(
    r'^([-+]?\d+(?:\.\d+)?)\s*,\s*([-+]?\d+(?:\.\d+)?)$',
  );

  @override
  bool operator ==(Object other) =>
      other is RequestedPlace &&
      other.myLocation == myLocation &&
      other.point == point &&
      other.query == query &&
      other.name == name &&
      other.address == address &&
      other.countryCode == countryCode &&
      other.city == city &&
      other.region == region;

  @override
  int get hashCode => Object.hash(
    myLocation,
    point,
    query,
    name,
    address,
    countryCode,
    city,
    region,
  );

  @override
  String toString() => myLocation
      ? 'RequestedPlace.myLocation()'
      : point != null
      ? 'RequestedPlace.point($point, $name)'
      : 'RequestedPlace.query($query)';
}

/// What another app asks for.
sealed class MapRequest {
  const MapRequest();

  /// What a message from `MapRequests.swift` asks for, or null if it's none of these.
  static MapRequest? fromMessage(Object? message) {
    if (message is! Map) return null;
    switch (message['type']) {
      case 'navigate':
        return fromAndroidNavigation(message['url']);
      case 'url':
        final url = message['url'];
        final uri = url is String ? Uri.tryParse(url) : null;
        if (uri == null) return null;
        return fromGeoNavigation(uri) ?? fromGeo(uri);
      case 'directions':
        final from = RequestedPlace.fromMessage(message['from']);
        // Only an omitted source or an explicit current location can start here.
        if (message['from'] != null && from == null) return null;
        final to = RequestedPlace.fromMessage(message['to']);
        if (from == null && to == null) return null;
        final mode = message['mode'];
        return DirectionsRequest(
          from: from,
          to: to,
          mode: mode is String ? TravelMode.values.asNameMap()[mode] : null,
        );
    }
    return null;
  }

  /// What a `geo:` URI shows: see [_fromGeo].
  static MapRequest? fromGeo(Uri uri) => _fromGeo(uri);

  /// Assistant and POI apps supply a geo URI. A query takes precedence
  /// over the coordinates, which can be the origin. Never turn an
  /// unsupported extra stop or avoidance into an unconstrained trip.
  static DirectionsRequest? fromAndroidNavigation(Object? url) {
    if (url is! String || url.length > 4096) return null;
    try {
      final uri = Uri.tryParse(url);
      if (uri == null ||
          uri.scheme != 'geo' ||
          uri.hasAuthority ||
          uri.hasFragment) {
        return null;
      }
      final params = uri.queryParametersAll;
      if (params.values.any((values) => values.length != 1)) return null;
      final query = uri.queryParameters;
      if ((query['intent'] ?? 'navigation') != 'navigation' ||
          (query['avoid'] ?? '').isNotEmpty) {
        return null;
      }
      final mode = switch (query['mode']) {
        null || 'd' => TravelMode.driving,
        'b' => TravelMode.cycling,
        'w' => TravelMode.walking,
        'r' => TravelMode.transit,
        _ => null,
      };
      final to = _fromGeo(uri, navigate: true)?.place;
      if (to == null || mode == null) return null;
      return DirectionsRequest(to: to, mode: mode);
    } on FormatException {
      return null;
    }
  }

  /// What a `geo-navigation:` URL asks for, or null if it asks for nothing this
  /// understands.
  ///
  /// `/directions` takes a `source`, a `destination`, and `waypoint`s between them;
  /// `/place` a `coordinate` or an `address`. Each is an address, a place's name, or
  /// `<lat>,<lng>`. The action may be the URL's path (`geo-navigation:///directions`)
  /// or its host (`geo-navigation://directions`).
  static MapRequest? fromGeoNavigation(Uri uri) {
    if (uri.scheme.toLowerCase() != 'geo-navigation') return null;
    final path = uri.pathSegments.where((s) => s.isNotEmpty).firstOrNull;
    final action = uri.host.isNotEmpty ? uri.host : path ?? '';
    final query = uri.queryParametersAll;
    String? first(String key) => query[key]?.firstOrNull;
    DirectionsRequest? directions() {
      final from = RequestedPlace.fromText(first('source'));
      final to = RequestedPlace.fromText(first('destination'));
      if (from == null && to == null) return null;
      return DirectionsRequest(
        from: from,
        to: to,
        waypoints: [
          for (final w in query['waypoint'] ?? const <String>[])
            ?RequestedPlace.fromText(w),
        ],
      );
    }

    PlaceRequest? place() {
      final name = first('name')?.trim();
      final at = switch (RequestedPlace.fromText(first('coordinate'))) {
        RequestedPlace(:final point?) when name != null && name.isNotEmpty =>
          RequestedPlace.point(point, name: name),
        final coordinate? => coordinate,
        null => RequestedPlace.fromText(first('address')),
      };
      return at == null ? null : PlaceRequest(at);
    }

    return switch (action.toLowerCase()) {
      'directions' => directions(),
      'place' => place(),
      // Unknown actions are read by their parameters.
      _ => directions() ?? place(),
    };
  }
}

/// What a `geo:` URI shows, or null if it's no `geo:` URI, or one this can't read.
///
/// `geo:<lat>,<lng>` (RFC 5870, with an altitude and `;` parameters ignored, and only
/// in WGS 84) is that point. Android's query adds to it: `geo:0,0?q=<address>` is the
/// address to look up; `geo:<lat>,<lng>?q=<lat>,<lng>(<label>)` is the second point,
/// named; and `geo:<lat>,<lng>?q=<name>` is the place of that name there, or the
/// point by that name if search finds none near it.
PlaceRequest? _fromGeo(Uri uri, {bool navigate = false}) {
  if (uri.scheme.toLowerCase() != 'geo') return null;
  final sections = Uri.decodeComponent(uri.path).split(';');
  for (final parameter in sections.skip(1)) {
    final equals = parameter.indexOf('=');
    if (equals < 0) continue;
    final key = parameter.substring(0, equals).trim().toLowerCase();
    final value = parameter.substring(equals + 1).trim().toLowerCase();
    if (key == 'crs' && value != 'wgs84') return null;
  }
  final parts = sections.first.split(',');
  final lat = parts.isNotEmpty ? double.tryParse(parts[0].trim()) : null;
  final lng = parts.length > 1 ? double.tryParse(parts[1].trim()) : null;
  final point =
      lat == null ||
          lng == null ||
          !lat.isFinite ||
          !lng.isFinite ||
          lat.abs() > 90 ||
          lng.abs() > 180
      ? null
      : LngLat(lng, lat);
  final q = uri.queryParameters['q']?.trim();
  if (navigate &&
      (point == null ||
          parts.length > 3 ||
          (parts.length == 3 &&
              double.tryParse(parts.last)?.isFinite != true) ||
          q == '' ||
          (q != null && RegExp(r'[\x00-\x1f]').hasMatch(q)))) {
    return null;
  }
  if (q == null || q.isEmpty) {
    return point == null ? null : PlaceRequest(RequestedPlace.point(point));
  }
  if (_labeled.firstMatch(q) case final m?) {
    final at = RequestedPlace.fromText(m[1]);
    final label = m[2]!.trim();
    if (at case RequestedPlace(point: final labeled?)) {
      return PlaceRequest(
        RequestedPlace.point(labeled, name: label.isEmpty ? null : label),
      );
    }
    if (navigate && RequestedPlace._coordinate.hasMatch(m[1]!.trim())) {
      return null;
    }
  }
  final asked = RequestedPlace.fromText(q)!;
  if (navigate) {
    if (asked.point == null && RequestedPlace._coordinate.hasMatch(q)) {
      return null;
    }
    return PlaceRequest(asked);
  }
  // `0,0` is no point: Android's way of asking only to look up the query.
  if (point == null || asked.point != null || (lat == 0 && lng == 0)) {
    return PlaceRequest(asked);
  }
  return PlaceRequest(RequestedPlace.point(point, name: q));
}

/// `<lat>,<lng>(<label>)`.
final _labeled = RegExp(r'^([^()]+)\((.*)\)$');

/// Directions [from] somewhere [to] somewhere, either of which may be missing, by
/// [mode] if the request says.
///
/// [waypoints] are read, but the router takes two ends, so trips go straight to [to].
class DirectionsRequest extends MapRequest {
  const DirectionsRequest({
    this.from,
    this.to,
    this.waypoints = const [],
    this.mode,
  });

  final RequestedPlace? from;
  final RequestedPlace? to;
  final List<RequestedPlace> waypoints;
  final TravelMode? mode;

  @override
  bool operator ==(Object other) =>
      other is DirectionsRequest &&
      other.from == from &&
      other.to == to &&
      listEquals(other.waypoints, waypoints) &&
      other.mode == mode;

  @override
  int get hashCode => Object.hash(from, to, Object.hashAll(waypoints), mode);

  @override
  String toString() => 'DirectionsRequest($from → $to, $waypoints, $mode)';
}

/// A place to show.
class PlaceRequest extends MapRequest {
  const PlaceRequest(this.place);

  final RequestedPlace place;

  @override
  bool operator ==(Object other) =>
      other is PlaceRequest && other.place == place;

  @override
  int get hashCode => place.hashCode;

  @override
  String toString() => 'PlaceRequest($place)';
}

/// Receives what other apps ask for (on `cardinal/maps`, from `MapRequests.swift`) and
/// shows it: a place's card, or directions to it.
///
/// Each end becomes a stored place, as search's results are, and the app goes to its
/// route, so the page shows it as it would one found by search, and restores it:
///
/// - a point with a name (a place Maps knows) is the place search finds by that name
///   within [sameWithin] of it, if there's one; otherwise, as for a point without a
///   name, a place known only by where it is ([pointPlace]), with what Maps said of it;
/// - an address or a name is looked up, near where you are if you've allowed that, and
///   is the first result; if there's none, a toast says so and nothing changes;
/// - where you are is where directions start anyway, so it needs no place.
///
/// Search goes where the app's search does: to the device in offline mode, online
/// otherwise.
///
/// On iOS a trip under way is ended first. A phone NAVIGATE intent on
/// Android mustn't stop guidance or replace a trip started during lookup. Only the latest
/// request counts: one still being looked up when another comes is dropped.
class MapRequests {
  MapRequests({
    required this.router,
    required this.places,
    required this.offline,
    required this.online,
    required this.offlineMode,
    required this.location,
    required this.endTrip,
    this.tripInProgress,
    this.lang,
    this.channel = const MethodChannel('cardinal/maps'),
  });

  final GoRouter router;
  final PlaceStore places;
  final Geocoder offline;
  final Geocoder online;
  final OfflineMode offlineMode;
  final LocationSource location;

  /// Ends the trip under way, if there is one.
  final Future<void> Function() endTrip;

  /// On Android, refuse incoming phone intents during a trip. Only iOS
  /// navigation handoffs may end a trip without a separate confirmation.
  final bool Function()? tripInProgress;
  final String? lang;
  final MethodChannel channel;

  /// How near a place search finds has to be to the point Maps gave to be the same.
  static const sameWithin = 150.0;

  /// How long a lookup is waited for before giving up.
  static const _patience = Duration(seconds: 10);

  /// Counts requests: a lookup for an earlier one that finishes late is dropped.
  int _latest = 0;

  /// Listens for requests, and takes those that came before Dart was running. Nothing
  /// on platforms with no such requests.
  Future<void> start() async {
    channel.setMethodCallHandler((call) async {
      if (call.method != 'request') {
        throw MissingPluginException('cardinal/maps: ${call.method}');
      }
      unawaited(_receive(call.arguments));
    });
    final List<Object?>? pending;
    try {
      pending = await channel.invokeListMethod<Object?>('ready');
    } on MissingPluginException {
      return;
    }
    // Only the last matters: each takes the place of the one before.
    if (pending case [..., final last]) {
      await _receive(last);
    }
  }

  Future<void> _receive(Object? message) async {
    final request = MapRequest.fromMessage(message);
    if (request == null && message is Map && message['type'] == 'navigate') {
      _latest++;
      _message("Can't use those directions");
      return;
    }
    await open(request, exact: message is Map && message['type'] == 'navigate');
  }

  /// Shows what [request] asks for.
  Future<void> open(MapRequest? request, {bool exact = false}) async {
    if (request == null) return;
    final run = ++_latest;
    bool stale() {
      if (run != _latest) return true;
      if (tripInProgress?.call() != true) return false;
      _message('End your current trip first');
      return true;
    }

    if (stale()) return;
    switch (request) {
      case PlaceRequest(:final place):
        final found = await _resolve(place);
        if (stale()) return;
        if (found == null) return _notFound(place);
        if (tripInProgress == null) await endTrip();
        if (stale()) return;
        router.go(placeLocation(found.id));
      case DirectionsRequest(:final from, :final to, :final mode):
        // Directions to where you are, or with no end: there's a place to show at most.
        if (to == null || to.myLocation) {
          if (from == null || from.myLocation) return;
          return open(PlaceRequest(from));
        }
        final requestedOrigin = from != null && !from.myLocation ? from : null;
        final (destination, origin) = await (
          _resolve(to, exact: exact),
          requestedOrigin == null
              ? Future<Place?>.value()
              : _resolve(requestedOrigin),
        ).wait;
        if (stale()) return;
        if (destination == null) return _notFound(to);
        if (requestedOrigin != null && origin == null) {
          return _notFound(requestedOrigin);
        }
        if (tripInProgress == null) await endTrip();
        if (stale()) return;
        router.go(
          directionsLocation(destination.id, from: origin?.id, mode: mode),
        );
    }
  }

  /// The stored place [requested] names, or null if it's where you are or couldn't be
  /// found.
  Future<Place?> _resolve(
    RequestedPlace requested, {
    bool exact = false,
  }) async {
    if (requested.myLocation) return null;
    if (requested.point case final point?) {
      if (requested.name case final name? when !exact) {
        final match = await _search(name, focus: point, near: point);
        if (match != null) return places.put(match);
      }
      return places.put(
        pointPlace(
          point,
          name: requested.name,
          address: requested.address,
          countryCode: requested.countryCode,
          city: requested.city,
          region: requested.region,
        ),
      );
    }
    if (requested.query case final query?) {
      final found = await _search(query, focus: await _here());
      return found == null ? null : places.put(found);
    }
    return null;
  }

  /// The first result for [query], or with [near] the first within [sameWithin] of
  /// it; null if there's none, or search failed.
  Future<Place?> _search(String query, {LngLat? focus, LngLat? near}) async {
    try {
      final geocoder = await offlineMode.current() ? offline : online;
      final limit = near == null ? 1 : 5;
      final results = await geocoder
          .search(query, focus: focus, lang: lang, limit: limit)
          .timeout(_patience);
      for (final place in results) {
        if (near == null || _meters(near, place.center) <= sameWithin) {
          return place;
        }
      }
    } on Object catch (e) {
      debugPrint('map request: search failed (${e.runtimeType})');
    }
    return null;
  }

  static double _meters(LngLat a, LngLat b) =>
      Geolocator.distanceBetween(a.lat, a.lon, b.lat, b.lon);

  /// Where you are, if you've allowed it and it comes quickly: never asked for.
  Future<LngLat?> _here() async {
    try {
      if (!locationAllowed(await location.checkPermission())) return null;
      final fix = await location
          .current(recentOnly: true)
          .timeout(const Duration(seconds: 2));
      return fix == null ? null : LngLat(fix.lng, fix.lat);
    } on Object {
      return null;
    }
  }

  void _notFound(RequestedPlace requested) {
    final what = requested.query ?? requested.name;
    _message(
      what == null ? "Couldn't find that place" : "Couldn't find “$what”",
    );
  }

  void _message(String text) {
    // The navigator's own context is above its overlay, so the toast is put in that.
    final navigator = router.routerDelegate.navigatorKey.currentState;
    final overlay = navigator?.overlay;
    if (navigator == null || !navigator.mounted || overlay == null) return;
    showToast(navigator.context, text, overlay: overlay);
  }
}
