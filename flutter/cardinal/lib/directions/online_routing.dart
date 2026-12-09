/// Routes and transit plans from the hosted router (`valinor-server`, `k8s/README.md`),
/// while offline mode is off; the device's router while it's on (`docs/offline-mode.md`).
library;

import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;
import 'package:routing/routing.dart';

import '../offline/offline_mode.dart';
import '../premium/entitlements.dart';
import '../store/store.dart' show LngLat, SettingsStore;
import '../user_agent.dart';
import 'route_source.dart';
import 'transit_plan.dart';

/// The router didn't answer within [OnlineRouter.timeout].
class RouterTimeout implements Exception {
  const RouterTimeout();

  @override
  String toString() => 'RouterTimeout';
}

/// A hosted router at [base], which takes JSON by `POST` at paths under it.
class OnlineRouter {
  OnlineRouter(
    this.base, {
    http.Client? client,
    this.timeout = const Duration(seconds: 20),
  }) : _client = cardinalHttpClient(client);

  /// Such as `https://api.example.org/routing`.
  final Uri base;
  final http.Client _client;

  /// How long an answer may take before the question is given up as failed.
  final Duration timeout;

  /// Where [path] (such as `/route`) is asked.
  Uri url(String path) =>
      base.replace(path: '${base.path.replaceFirst(RegExp(r'/$'), '')}$path');

  /// Posts [body] to [url], and returns the answer's status and body, whatever the
  /// status. Throws [http.RequestAbortedException] if [abort] completes first,
  /// [RouterTimeout] if [timeout] passes first, and the client's error if there's no
  /// connection.
  Future<({int status, List<int> body})> post(
    Uri url,
    List<int> body, {
    Map<String, String> headers = const {'Content-Type': 'application/json'},
    Future<void>? abort,
    required String what,
  }) async {
    var aborted = false;
    unawaited(abort?.then((_) => aborted = true));
    final timedOut = Completer<void>();
    final timer = Timer(timeout, timedOut.complete);
    final watch = Stopwatch()..start();
    final stop = abort == null
        ? timedOut.future
        : Future.any([abort, timedOut.future]);
    try {
      final request = http.AbortableRequest('POST', url, abortTrigger: stop);
      request.headers.addAll(headers);
      request.bodyBytes = body;
      // The client stops the request when it can; the answer isn't waited for either
      // way.
      final response = await Future.any<http.Response>([
        _client.send(request).then(http.Response.fromStream),
        stop.then<http.Response>((_) => throw http.RequestAbortedException()),
      ]);
      debugPrint(
        'cardinal-timing: online $what '
        '${watch.elapsedMilliseconds} ms (${response.statusCode})',
      );
      return (status: response.statusCode, body: response.bodyBytes);
    } on http.RequestAbortedException {
      if (aborted || !timedOut.isCompleted) rethrow;
      throw const RouterTimeout();
    } finally {
      timer.cancel();
    }
  }

  /// Posts [json] to [path], as [post] does.
  Future<({int status, List<int> body})> postJson(
    String path,
    Map<String, Object?> json, {
    Future<void>? abort,
    required String what,
  }) =>
      post(url(path), utf8.encode(jsonEncode(json)), abort: abort, what: what);
}

/// The hosted router's costing for driving with live traffic: live speeds and road
/// closures, departing now. Premium only (`docs/premium.md`).
const liveTrafficCosting = 'auto_traffic';

/// What the hosted router is asked for [mode] while `premium` is [status]: driving with
/// live traffic ([liveTrafficCosting]) while it's active (with or without `offline`),
/// and otherwise [mode]'s own costing. The device's router is always asked [mode]'s own.
String onlineCosting(TravelMode mode, EntitlementStatus status) =>
    mode == TravelMode.driving && status.unlocked
    ? liveTrafficCosting
    : mode.costing!;

/// [RouteSource] over the hosted router's Valhalla API at [router]: Ferrostar makes the
/// request and reads the answer, as for the device's router, with the same options.
/// Driving is asked with live traffic while `premium` is active, as [premium] says at
/// the moment each request is made, reroutes included ([onlineCosting]); nothing waits
/// for the store's answer.
class OnlineRouteSource implements RouteSource {
  OnlineRouteSource(
    this.router, {
    required SettingsStore settings,
    required this.premium,
  }) : _adapters = ValhallaAdapters(
         endpointUrl: router.url('/route').toString(),
         settings: settings,
       );

  final OnlineRouter router;

  /// The entitlement's status now (`Entitlements.status`).
  final EntitlementStatus Function() premium;

  final ValhallaAdapters _adapters;

  @override
  Future<List<DirectionsRoute>> routes({
    required TravelMode mode,
    required bool wheelchair,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  }) async {
    final adapter = await _adapters.of(
      mode,
      ValhallaAdapters.alternates,
      wheelchair: mode.byWheelchair(wheelchair: wheelchair),
      costing: onlineCosting(mode, premium()),
    );
    final made = adapter.request(
      from: directionsPoint(from),
      to: directionsPoint(to),
    );
    return _route(adapter, made, abort, 'street route ${mode.name}');
  }

  @override
  Future<DirectionsRoute> reroute({
    required TravelMode mode,
    required bool wheelchair,
    required LngLat from,
    required LngLat to,
    required Future<DirectionsRequest> Function(DirectionsAdapter adapter)
    request,
  }) async {
    // Only the best, as on the device. The entitlement as it is now: the navigation
    // session doesn't depend on the costing staying the same.
    final adapter = await _adapters.of(
      mode,
      0,
      wheelchair: mode.byWheelchair(wheelchair: wheelchair),
      costing: onlineCosting(mode, premium()),
    );
    final made = await request(adapter);
    final routes = await _route(adapter, made, null, 'reroute ${mode.name}');
    if (routes.isEmpty) {
      throw const DirectionsError(
        kind: DirectionsErrorKind.failed,
        message: 'the router answered with no routes',
      );
    }
    return routes.first;
  }

  /// The routes the router answers [made] with, read by [adapter]. The router's own
  /// answers, routes or not, are Ferrostar's to read, as the device's are; a server
  /// error or a refusal from in front of it is a failure.
  Future<List<DirectionsRoute>> _route(
    DirectionsAdapter adapter,
    DirectionsRequest made,
    Future<void>? abort,
    String what,
  ) async {
    final response = await router.post(
      Uri.parse(made.url),
      made.body,
      headers: made.headers,
      abort: abort,
      what: what,
    );
    if (response.status == 429 || response.status >= 500) {
      throw DirectionsError(
        kind: DirectionsErrorKind.failed,
        message: 'the router answered ${response.status}',
      );
    }
    return adapter.parse(body: Uint8List.fromList(response.body));
  }
}

/// [TransitSource] over the hosted router's transit API at [router] (`/plan`, `/ride`,
/// …). The server applies real-time data itself, so none is sent.
class OnlineTransitSource implements TransitSource {
  OnlineTransitSource(this.router);

  final OnlineRouter router;

  @override
  void prepare() {}

  /// The server applies real-time data itself, so there's none here to refresh.
  @override
  Future<void> refreshRealtime() async {}

  @override
  Future<TransitPlan> plan({
    required TransitAccess access,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  }) async {
    final response = await router.postJson(
      '/plan',
      {
        'origin': {'lat': from.lat, 'lon': from.lon},
        'destination': {'lat': to.lat, 'lon': to.lon},
        'mode': access.mode,
      },
      abort: abort,
      what: 'transit plan ${access.mode}',
    );
    return TransitPlan.decode(transitBody(response.status, response.body));
  }

  @override
  Future<TransitPlan> planFromRide({
    required RideOrigin ride,
    required LngLat to,
    required TransitAccess access,
    Future<void>? abort,
  }) async {
    final response = await router.postJson(
      '/plan',
      rideOriginRequest(ride, to, access),
      abort: abort,
      what: 'transit plan from a ride ${access.mode}',
    );
    return TransitPlan.decode(transitBody(response.status, response.body));
  }

  @override
  Future<TransitLeg> ride({
    required RideQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async {
    final response = await router.postJson(
      '/ride',
      rideRequest(query, access),
      abort: abort,
      what: 'transit ride ${access.mode}',
    );
    return TransitLeg.decodeRide(transitBody(response.status, response.body));
  }

  @override
  Future<List<RideDeparture>> departures({
    required DeparturesQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async {
    final response = await router.postJson(
      '/departures',
      departuresRequest(query, access),
      abort: abort,
      what: 'transit departures ${access.mode}',
    );
    return RideDeparture.decodeLookup(
      departuresAnswer(response.status, response.body, device: false),
    );
  }

  @override
  Future<List<StopLineDeparture>> stopDepartures({
    required StopDeparturesQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async {
    final response = await router.postJson(
      '/stop_departures',
      stopDeparturesRequest(query, access),
      abort: abort,
      what: 'transit stop departures ${access.mode}',
    );
    return StopLineDeparture.decodeLookup(
      transitBody(response.status, response.body),
    );
  }
}

/// [online]'s routes while offline mode is off, [offline]'s while it's on, asked as
/// each question starts. With no [online] (a build without a router), always
/// [offline]'s. A failure online is the answer: there's no switch to the device.
class ModeRouteSource implements RouteSource {
  ModeRouteSource({
    required this.offline,
    required this.online,
    required this.offlineMode,
  });

  final RouteSource offline;
  final RouteSource? online;
  final OfflineMode offlineMode;

  Future<RouteSource> _source() async {
    final online = this.online;
    if (online == null || await offlineMode.current()) return offline;
    return online;
  }

  @override
  Future<List<DirectionsRoute>> routes({
    required TravelMode mode,
    required bool wheelchair,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  }) async => (await _source()).routes(
    mode: mode,
    wheelchair: wheelchair,
    from: from,
    to: to,
    abort: abort,
  );

  @override
  Future<DirectionsRoute> reroute({
    required TravelMode mode,
    required bool wheelchair,
    required LngLat from,
    required LngLat to,
    required Future<DirectionsRequest> Function(DirectionsAdapter adapter)
    request,
  }) async => (await _source()).reroute(
    mode: mode,
    wheelchair: wheelchair,
    from: from,
    to: to,
    request: request,
  );
}

/// [online]'s transit while offline mode is off, [offline]'s while it's on, as
/// [ModeRouteSource] chooses.
class ModeTransitSource implements TransitSource {
  ModeTransitSource({
    required this.offline,
    required this.online,
    required this.offlineMode,
  });

  final TransitSource offline;
  final TransitSource? online;
  final OfflineMode offlineMode;

  Future<TransitSource> _source() async {
    final online = this.online;
    if (online == null || await offlineMode.current()) return offline;
    return online;
  }

  /// Opens the device's timetables only when they're what will be asked.
  @override
  void prepare() => unawaited(_source().then((source) => source.prepare()));

  @override
  Future<void> refreshRealtime() async => (await _source()).refreshRealtime();

  @override
  Future<TransitPlan> plan({
    required TransitAccess access,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  }) async =>
      (await _source()).plan(access: access, from: from, to: to, abort: abort);

  @override
  Future<TransitPlan> planFromRide({
    required RideOrigin ride,
    required LngLat to,
    required TransitAccess access,
    Future<void>? abort,
  }) async => (await _source()).planFromRide(
    ride: ride,
    to: to,
    access: access,
    abort: abort,
  );

  @override
  Future<TransitLeg> ride({
    required RideQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async =>
      (await _source()).ride(query: query, access: access, abort: abort);

  @override
  Future<List<RideDeparture>> departures({
    required DeparturesQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async =>
      (await _source()).departures(query: query, access: access, abort: abort);

  @override
  Future<List<StopLineDeparture>> stopDepartures({
    required StopDeparturesQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async => (await _source()).stopDepartures(
    query: query,
    access: access,
    abort: abort,
  );
}
