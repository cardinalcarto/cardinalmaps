import 'dart:async';
import 'dart:convert';

import 'package:http/http.dart' as http;
import 'package:material_ui/material_ui.dart';
import 'package:routing/routing.dart';

import '../map/distance.dart';
import '../map/location.dart';
import '../offline/offline_area.dart';
import '../offline/realtime.dart';
import '../store/store.dart';
import '../units.dart';
import 'transit_plan.dart';

/// Check the endpoints before asking any router to compute a route.
const longTripMeters = 300000.0;

bool isLongTrip(LngLat from, LngLat to) =>
    metersBetween(from, to) > longTripMeters;

/// A way of traveling, in the order the sheet's tabs show them.
enum TravelMode {
  driving('auto', 'Driving', Icons.directions_car),

  /// Planned by [TransitSource] rather than routed.
  transit(null, 'Transit', Icons.directions_transit),
  walking('pedestrian', 'Walking', Icons.directions_walk),
  cycling('bicycle', 'Cycling', Icons.directions_bike);

  const TravelMode(this.costing, this.label, this.icon);

  /// The street router's name for it, or null for transit.
  final String? costing;
  final String label;
  final IconData icon;

  bool get available => true;

  bool get allowsLongTrips => this == driving || this == transit;

  /// Whether it's walking by wheelchair, when walking is by [wheelchair].
  bool byWheelchair({required bool wheelchair}) =>
      wheelchair && this == walking;

  /// What its tab is called: Wheelchair for walking by [wheelchair].
  String labelFor({required bool wheelchair}) =>
      byWheelchair(wheelchair: wheelchair) ? 'Wheelchair' : label;

  IconData iconFor({required bool wheelchair}) =>
      byWheelchair(wheelchair: wheelchair) ? Icons.accessible : icon;
}

/// The way of traveling last chosen, which directions start with.
final lastTravelMode = Setting.choice(
  'directions.mode',
  TravelMode.values,
  TravelMode.driving,
);

/// How transit directions last got to and from stops, or null if that's never been
/// chosen.
final lastTransitAccess = Setting.optionalChoice(
  'directions.transitAccess',
  TransitAccess.values,
);

/// How transit gets to and from stops: as [remembered], or if nothing is, by
/// [wheelchair] or else on foot.
TransitAccess transitAccess(
  TransitAccess? remembered, {
  required bool wheelchair,
}) =>
    remembered ??
    (wheelchair ? TransitAccess.wheelchair : TransitAccess.walking);

/// The trip has an end the offline area's streets don't reach.
class OutsideOfflineArea implements Exception {
  const OutsideOfflineArea();
}

/// The app has no offline area to route in.
class NoOfflineArea implements Exception {
  const NoOfflineArea();
}

/// Snapshot of the trip when we asked. Fixes can keep arriving while
/// the router works, or a different trip can begin.
class RerouteContext {
  const RerouteContext({
    required this.previous,
    required this.geometryIndex,
    required this.origin,
    required this.fixes,
  });

  final NavigableRoute previous;
  final int geometryIndex;
  final NavLocation origin;
  final List<NavLocation> fixes;

  LngLat get from => LngLat(origin.lng, origin.lat);

  Future<DirectionsRoute> choose(DirectionsAdapter adapter, List<int> body) =>
      adapter.parseReroute(
        body: body,
        previous: previous,
        geometryIndex: geometryIndex,
        origin: origin,
        fixes: fixes,
      );
}

/// Where routes come from, behind what the app needs of it, so tests can fake it.
abstract class RouteSource {
  /// The routes [from] to [to], the best first, by wheelchair if [mode] is walking and
  /// [wheelchair] is set. Throws a [DirectionsError] if there are none,
  /// [OutsideOfflineArea] or [NoOfflineArea] if they can't be looked for, and
  /// [http.RequestAbortedException] if [abort] completes first.
  Future<List<DirectionsRoute>> routes({
    required TravelMode mode,
    required bool wheelchair,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  });

  /// A new route for a trip under way, traveling by [mode] (by wheelchair if [mode] is
  /// walking and [wheelchair] is set, as the trip's first route was), from the origin in
  /// [context] to [to] (where the trip ends), chosen against the remaining route.
  ///
  /// [request] makes what to ask the router, given the adapter for [mode]: the navigation
  /// session knows the stops not yet passed and which way you're heading, so it writes the
  /// request rather than this. The answer is read with the same adapter, so the new route's
  /// instructions are in the same language and units as the old one's.
  ///
  /// Throws as [routes] does: a [DirectionsError] if there's no route, and
  /// [OutsideOfflineArea] or [NoOfflineArea] if one can't be looked for.
  Future<DirectionsRoute> reroute({
    required TravelMode mode,
    required bool wheelchair,
    required RerouteContext context,
    required LngLat to,
    required Future<DirectionsRequest> Function(DirectionsAdapter adapter)
    request,
  });
}

/// Where transit plans come from, so tests can fake it.
abstract class TransitSource {
  /// Gets ready to plan, if that takes a while, so the first plan doesn't wait as long.
  void prepare() {}

  /// Fetches the real-time data plans are made with again now, if plans are made with
  /// data fetched here, so the next plan has the latest. Never throws.
  Future<void> refreshRealtime();

  /// Journeys [from] to [to] leaving in the next hour, getting to and from stops by
  /// [access]. Throws [TransitPlanError] if the plan fails, [OutsideOfflineArea] or
  /// [NoOfflineArea] if it can't be made, and [http.RequestAbortedException] if [abort]
  /// completes first.
  Future<TransitPlan> plan({
    required TransitAccess access,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  });

  /// The leg of a departure [query] names, of a ride a plan got to and from stops by
  /// [access]: as the plan's leg on it would be, with its stops and its line. Throws as
  /// [plan] does; a departure that isn't there is a [TransitPlanError] of kind
  /// `unknown_trip` (or `unknown_stop`), and one real-time data has since taken away
  /// `departure_canceled` or `departure_skipped`.
  Future<TransitLeg> ride({
    required RideQuery query,
    required TransitAccess access,
    Future<void>? abort,
  });

  /// The departures of every route between the two stops [query] names, around its
  /// time, in order of departure: what a plan getting to and from stops by [access]
  /// lists on a ride between them, for a ride no plan has any more. Each says its own
  /// route, headsign and service day, and none is [RideDeparture.suggested]. Two stops
  /// nothing runs between are an empty list.
  ///
  /// Throws as [plan] does: a stop that isn't there is a [TransitPlanError] of kind
  /// `unknown_stop` (or `unknown_feed`), and a time no timetable covers
  /// `date_not_covered`. Throws [TransitDeparturesUnsupported] if the source can't be
  /// asked this at all, so the asker can make do with what it has.
  Future<List<RideDeparture>> departures({
    required DeparturesQuery query,
    required TransitAccess access,
    Future<void>? abort,
  });

  /// Every departure of every route from the stop [query] names, in its span, which may
  /// reach into the past, by departure: which vehicles left a stop around a moment,
  /// read with the rules of getting to and from stops by [access]. With an alighting
  /// stop, each that lets the rider off there says when it gets there
  /// ([StopLineDeparture.arrival]). Throws as [plan] does: a stop that isn't there is a
  /// [TransitPlanError] of kind `unknown_stop` (or `unknown_feed`).
  Future<List<StopLineDeparture>> stopDepartures({
    required StopDeparturesQuery query,
    required TransitAccess access,
    Future<void>? abort,
  });

  /// Journeys to [to] for a rider aboard the ride [ride] names, getting off and to the
  /// destination by [access]: each starts with the rest of that ride, from the stop
  /// its vehicle left last, and has no walk to it. Throws as [plan] does; a trip that
  /// doesn't reach the next stop is a [TransitPlanError] of kind `unknown_trip`.
  Future<TransitPlan> planFromRide({
    required RideOrigin ride,
    required LngLat to,
    required TransitAccess access,
    Future<void>? abort,
  });
}

/// One of a ride's departures, by what the plan gave of the ride and of it: the feed
/// of the ride's stops, its boarding and alighting stops, and the departure's run and
/// when it leaves the boarding stop (which tells a frequency trip's runs apart).
///
/// Without an alighting stop, the leg rides on from the boarding stop to where its
/// vehicle stops carrying riders: the trip's stops and line beyond where a rider was
/// to get off.
typedef RideQuery = ({
  String feed,
  String boardStopId,
  String? alightStopId,
  String tripId,
  String startDate,
  DateTime departure,
});

/// The router's request for [query], getting to and from stops by [access].
Map<String, Object?> rideRequest(RideQuery query, TransitAccess access) => {
  'feed': query.feed,
  'board_stop_id': query.boardStopId,
  'alight_stop_id': ?query.alightStopId,
  'trip_id': query.tripId,
  'start_date': query.startDate,
  'departure': query.departure.millisecondsSinceEpoch ~/ 1000,
  ...access.requestFields,
};

/// The departures between a ride's two stops, by what the plan gave of the ride: the
/// feed of its stops, and its boarding and alighting stops.
///
/// Up to [before] of them leave the boarding stop before [around] and up to [after] at
/// [around] or later (the router's two and six when null, at most ten each, and not
/// both zero), none more than an hour before it or two hours after. One that leaves
/// before the rider can be at the stop, at [ready], is [RideDeparture.missed]; none is
/// when that's null.
typedef DeparturesQuery = ({
  String feed,
  String boardStopId,
  String alightStopId,
  DateTime around,
  int? before,
  int? after,
  DateTime? ready,
});

/// The router's request for [query], getting to and from stops by [access].
Map<String, Object?> departuresRequest(
  DeparturesQuery query,
  TransitAccess access,
) => {
  'feed': query.feed,
  'board_stop_id': query.boardStopId,
  'alight_stop_id': query.alightStopId,
  'around': query.around.millisecondsSinceEpoch ~/ 1000,
  'departures_before': ?query.before,
  'departures_after': ?query.after,
  if (query.ready case final ready?)
    'ready': ready.millisecondsSinceEpoch ~/ 1000,
  ...access.requestFields,
};

/// The departures from one stop, of the feed [feed], from [from] to [to] (both
/// included, at most two hours apart), each saying whether it lets the rider off at
/// [alightStopId], a later stop of the same feed, when that's given.
typedef StopDeparturesQuery = ({
  String feed,
  String stopId,
  DateTime from,
  DateTime to,
  String? alightStopId,
});

/// The router's request for [query], getting to and from stops by [access].
Map<String, Object?> stopDeparturesRequest(
  StopDeparturesQuery query,
  TransitAccess access,
) => {
  'feed': query.feed,
  'stop_id': query.stopId,
  'from': query.from.millisecondsSinceEpoch ~/ 1000,
  'to': query.to.millisecondsSinceEpoch ~/ 1000,
  'alight_stop_id': ?query.alightStopId,
  ...access.requestFields,
};

/// A ride a rider is aboard, to plan from: the run of a trip ([tripId] on its service
/// day [startDate], of the feed [feed]), and the next stop its vehicle reaches, with
/// when it reaches it, if known, which tells a loop's two visits apart.
typedef RideOrigin = ({
  String feed,
  String tripId,
  String startDate,
  String nextStopId,
  DateTime? nextStopArrival,
});

/// The router's request for journeys to [to] from [ride], getting off and on by
/// [access].
Map<String, Object?> rideOriginRequest(
  RideOrigin ride,
  LngLat to,
  TransitAccess access,
) => {
  'from_ride': {
    'feed': ride.feed,
    'trip_id': ride.tripId,
    'start_date': ride.startDate,
    'next_stop_id': ride.nextStopId,
    if (ride.nextStopArrival case final arrival?)
      'next_stop_arrival': arrival.millisecondsSinceEpoch ~/ 1000,
  },
  'destination': {'lat': to.lat, 'lon': to.lon},
  ...access.requestFields,
};

/// The transit router can't list the departures between two stops: it's older than
/// the question (`POST /transit/departures`).
class TransitDeparturesUnsupported implements Exception {
  const TransitDeparturesUnsupported();

  @override
  String toString() => 'TransitDeparturesUnsupported';
}

/// Why a transit plan, or another question to the transit router, failed.
class TransitPlanError implements Exception {
  const TransitPlanError(this.kind, this.message);

  /// The router's error kind, such as `no_street_nearby` or `timed_out`.
  final String kind;
  final String message;

  @override
  String toString() => 'TransitPlanError($kind: $message)';
}

/// Throws [http.RequestAbortedException] if [abort] completes before [work] does.
Future<T> abortable<T>(Future<T> work, Future<void>? abort) {
  if (abort == null) return work;
  return Future.any([
    work,
    abort.then<T>((_) => throw http.RequestAbortedException()),
  ]);
}

/// Where the offline area comes from: null until there is one.
typedef OfflineAreaSource = Future<OfflineArea?> Function();

/// The offline area, or [NoOfflineArea] if there's none.
Future<OfflineArea> needOfflineArea(OfflineAreaSource area) async =>
    await area() ?? (throw const NoOfflineArea());

Future<void> _checkCovers(OfflineArea area, LngLat from, LngLat to) async {
  if (!await area.covers(from.lat, from.lon) ||
      !await area.covers(to.lat, to.lon)) {
    throw const OutsideOfflineArea();
  }
}

/// [point] as Ferrostar takes it.
DirectionsPoint directionsPoint(LngLat point) =>
    DirectionsPoint(lat: point.lat, lng: point.lon);

/// Ferrostar's Valhalla adapters for a router at [endpointUrl], with the app's options:
/// instructions in the device's language, distances in the app's [unitSystem], as they
/// are when each is asked for. The device's router and the server's are asked alike.
class ValhallaAdapters {
  ValhallaAdapters({required this.endpointUrl, required this.settings});

  /// Where requests are made for.
  final String endpointUrl;

  /// Where the app's [unitSystem] is kept.
  final SettingsStore settings;

  /// How many routes to ask for besides the best, when planning a trip.
  static const alternates = 3;

  /// A wider search for routes that preserve the traveler's choice after a turn.
  static const rerouteAlternates = 10;

  /// Ferrostar's adapters, by mode, costing, how many alternates, language, units and
  /// whether it's by wheelchair.
  final _adapters =
      <
        (TravelMode, String, int, String, DistanceUnits, bool),
        DirectionsAdapter
      >{};

  /// The adapter for [mode] asking for [alternates] routes besides the best, by
  /// wheelchair if [wheelchair], with instructions in the device's language and distances
  /// in the app's units, as they are now. It asks the router for [costing], which is
  /// [mode]'s own ([TravelMode.costing]) unless given.
  Future<DirectionsAdapter> of(
    TravelMode mode,
    int alternates, {
    required bool wheelchair,
    String? costing,
  }) async {
    costing ??= mode.costing!;
    // The binding's dispatcher, as in [UnitSystem.onDevice], so tests can set the locale.
    final locale = WidgetsBinding.instance.platformDispatcher.locale;
    final language = locale.toLanguageTag();
    final units = switch ((await settings.get(unitSystem)).resolve(locale)) {
      UnitSystem.imperial => DistanceUnits.miles,
      _ => DistanceUnits.kilometers,
    };

    // Ferrostar's adapter is in the routing library too, made before the router opens.
    await initRouting();
    return _adapters[(
      mode,
      costing,
      alternates,
      language,
      units,
      wheelchair,
    )] ??= DirectionsAdapter.valhalla(
      endpointUrl: endpointUrl,
      costing: costing,
      alternates: alternates,
      // The routing library finds the nearest language Valhalla has.
      language: language,
      units: units,
      wheelchair: wheelchair,
    );
  }
}

/// [RouteSource] on the device, over the offline area's streets: Ferrostar makes the
/// request and reads the answer, as it would from a server.
///
/// Instructions are in the device's language, with distances in the app's [unitSystem].
class OfflineRouteSource implements RouteSource {
  OfflineRouteSource(this._area, {required this.settings, this.used})
    // Ferrostar wants an endpoint to make the request for; nothing is sent to it.
    : _adapters = ValhallaAdapters(
        endpointUrl: 'offline:route',
        settings: settings,
      );

  final OfflineAreaSource _area;

  /// Where the app's [unitSystem] is kept.
  final SettingsStore settings;

  /// Told the line of each route found, so the tiles it passes through count as used
  /// (`OfflineDownloads.touchRoute`).
  final void Function(List<DirectionsPoint> shape)? used;

  final ValhallaAdapters _adapters;

  @override
  Future<List<DirectionsRoute>> routes({
    required TravelMode mode,
    required bool wheelchair,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  }) => abortable(
    _routes(mode, mode.byWheelchair(wheelchair: wheelchair), from, to),
    abort,
  );

  Future<List<DirectionsRoute>> _routes(
    TravelMode mode,
    bool wheelchair,
    LngLat from,
    LngLat to,
  ) async {
    final area = await needOfflineArea(_area);
    await _checkCovers(area, from, to);
    final adapter = await _adapters.of(
      mode,
      ValhallaAdapters.alternates,
      wheelchair: wheelchair,
    );
    final made = adapter.request(
      from: directionsPoint(from),
      to: directionsPoint(to),
    );
    final body = await _route(area, made, 'street route ${mode.name}');
    final routes = await adapter.parse(body: body);
    if (routes.isNotEmpty) used?.call(routes.first.geometry);
    return routes;
  }

  @override
  Future<DirectionsRoute> reroute({
    required TravelMode mode,
    required bool wheelchair,
    required RerouteContext context,
    required LngLat to,
    required Future<DirectionsRequest> Function(DirectionsAdapter adapter)
    request,
  }) async {
    final area = await needOfflineArea(_area);
    await _checkCovers(area, context.from, to);
    final adapter = await _adapters.of(
      mode,
      ValhallaAdapters.rerouteAlternates,
      wheelchair: mode.byWheelchair(wheelchair: wheelchair),
    );
    final made = await request(adapter);
    final body = await _route(area, made, 'reroute ${mode.name}');
    final route = await context.choose(adapter, body);
    used?.call(route.geometry);
    return route;
  }

  Future<List<int>> _route(
    OfflineArea area,
    DirectionsRequest made,
    String what,
  ) async {
    final watch = Stopwatch()..start();
    final response = await area.useRouter(
      (router) => router.route(body: made.body),
    );
    debugPrint(
      'cardinal-timing: $what '
      '${watch.elapsedMilliseconds} ms (${response.status})',
    );
    return response.body;
  }
}

/// [TransitSource] on the device, over the offline area's timetables, with the latest
/// real-time data its agencies publish when there's a network.
class OfflineTransitSource implements TransitSource {
  OfflineTransitSource(this._area, this._feeds);

  final OfflineAreaSource _area;

  /// The area's real-time feeds, shared with the planner's other askers.
  final AreaRealtimeFeeds _feeds;

  RealtimeFeeds _realtime(OfflineArea area) => _feeds.of(area);

  @override
  void prepare() {
    unawaited(() async {
      try {
        final area = await _area();
        if (area == null || !area.hasTransit) return;
        await Future.wait([area.transit, _realtime(area).prefetch()]);
      } on Object catch (e) {
        debugPrint('transit: $e');
      }
    }());
  }

  @override
  Future<void> refreshRealtime() async {
    try {
      final area = await _area();
      if (area == null || !area.hasTransit) return;
      await _realtime(area).refresh();
    } on Object catch (e) {
      debugPrint('transit: refreshing real-time: $e');
    }
  }

  @override
  Future<TransitPlan> plan({
    required TransitAccess access,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  }) async {
    final cancel = TransitCancel();
    unawaited(abort?.then((_) => cancel.cancel()));
    return abortable(_plan(access, from, to, cancel), abort);
  }

  Future<TransitPlan> _plan(
    TransitAccess access,
    LngLat from,
    LngLat to,
    TransitCancel cancel,
  ) async {
    final area = await needOfflineArea(_area);
    await _checkCovers(area, from, to);
    // Real-time messages are fetched while the timetables open.
    final fetching = _realtime(area).fresh();
    final opening = area.transit;
    final feeds = await fetching;
    await opening;
    final request = utf8.encode(
      jsonEncode({
        'origin': {'lat': from.lat, 'lon': from.lon},
        'destination': {'lat': to.lat, 'lon': to.lon},
        ...access.requestFields,
      }),
    );
    final watch = Stopwatch()..start();
    final response = await area.useTransit(
      (transit) => transit.plan(request: request, feeds: feeds, cancel: cancel),
    );
    debugPrint(
      'cardinal-timing: transit plan ${access.mode} '
      '${watch.elapsedMilliseconds} ms (${response.status}, '
      '${feeds.length} new real-time messages)',
    );
    return TransitPlan.decode(transitAnswer(response), onDevice: true);
  }

  @override
  Future<TransitPlan> planFromRide({
    required RideOrigin ride,
    required LngLat to,
    required TransitAccess access,
    Future<void>? abort,
  }) async {
    final cancel = TransitCancel();
    unawaited(abort?.then((_) => cancel.cancel()));
    return abortable(_planFromRide(ride, to, access, cancel), abort);
  }

  Future<TransitPlan> _planFromRide(
    RideOrigin ride,
    LngLat to,
    TransitAccess access,
    TransitCancel cancel,
  ) async {
    final area = await needOfflineArea(_area);
    if (!await area.covers(to.lat, to.lon)) throw const OutsideOfflineArea();
    // Real-time messages are fetched while the timetables open, as for any plan.
    final fetching = _realtime(area).fresh();
    final opening = area.transit;
    final feeds = await fetching;
    await opening;
    final request = utf8.encode(
      jsonEncode(rideOriginRequest(ride, to, access)),
    );
    final watch = Stopwatch()..start();
    final response = await area.useTransit(
      (transit) => transit.plan(request: request, feeds: feeds, cancel: cancel),
    );
    debugPrint(
      'cardinal-timing: transit plan from a ride ${access.mode} '
      '${watch.elapsedMilliseconds} ms (${response.status}, '
      '${feeds.length} new real-time messages)',
    );
    return TransitPlan.decode(transitAnswer(response), onDevice: true);
  }

  @override
  Future<TransitLeg> ride({
    required RideQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async {
    final cancel = TransitCancel();
    unawaited(abort?.then((_) => cancel.cancel()));
    return abortable(_ride(query, access, cancel), abort);
  }

  Future<TransitLeg> _ride(
    RideQuery query,
    TransitAccess access,
    TransitCancel cancel,
  ) async {
    final area = await needOfflineArea(_area);
    await area.transit;
    // What has arrived since the plan, without waiting for more: the plan was just made.
    final feeds = _realtime(area).arrived().feeds;
    final request = utf8.encode(jsonEncode(rideRequest(query, access)));
    final watch = Stopwatch()..start();
    final response = await area.useTransit(
      (transit) => transit.ride(request: request, feeds: feeds, cancel: cancel),
    );
    debugPrint(
      'cardinal-timing: transit ride ${access.mode} '
      '${watch.elapsedMilliseconds} ms (${response.status}, '
      '${feeds.length} new real-time messages)',
    );
    return TransitLeg.decodeRide(transitAnswer(response));
  }

  @override
  Future<List<RideDeparture>> departures({
    required DeparturesQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async {
    final cancel = TransitCancel();
    unawaited(abort?.then((_) => cancel.cancel()));
    return abortable(_departures(query, access, cancel), abort);
  }

  Future<List<RideDeparture>> _departures(
    DeparturesQuery query,
    TransitAccess access,
    TransitCancel cancel,
  ) async {
    final area = await needOfflineArea(_area);
    await area.transit;
    // What has arrived since the last question, without waiting for more, as for a
    // ride: plans are what fetch.
    final feeds = _realtime(area).arrived().feeds;
    final request = utf8.encode(jsonEncode(departuresRequest(query, access)));
    final watch = Stopwatch()..start();
    final response = await area.useTransit(
      (transit) =>
          transit.departures(request: request, feeds: feeds, cancel: cancel),
    );
    debugPrint(
      'cardinal-timing: transit departures ${access.mode} '
      '${watch.elapsedMilliseconds} ms (${response.status}, '
      '${feeds.length} new real-time messages)',
    );
    return RideDeparture.decodeLookup(
      departuresAnswer(response.status, response.body, device: true),
    );
  }

  @override
  Future<List<StopLineDeparture>> stopDepartures({
    required StopDeparturesQuery query,
    required TransitAccess access,
    Future<void>? abort,
  }) async {
    final cancel = TransitCancel();
    unawaited(abort?.then((_) => cancel.cancel()));
    return abortable(_stopDepartures(query, access, cancel), abort);
  }

  Future<List<StopLineDeparture>> _stopDepartures(
    StopDeparturesQuery query,
    TransitAccess access,
    TransitCancel cancel,
  ) async {
    final area = await needOfflineArea(_area);
    await area.transit;
    // What has arrived since the last question, without waiting for more, as for a
    // ride.
    final feeds = _realtime(area).arrived().feeds;
    final request = utf8.encode(
      jsonEncode(stopDeparturesRequest(query, access)),
    );
    final watch = Stopwatch()..start();
    final response = await area.useTransit(
      (transit) => transit.stopDepartures(
        request: request,
        feeds: feeds,
        cancel: cancel,
      ),
    );
    debugPrint(
      'cardinal-timing: transit stop departures ${access.mode} '
      '${watch.elapsedMilliseconds} ms (${response.status}, '
      '${feeds.length} new real-time messages)',
    );
    return StopLineDeparture.decodeLookup(transitAnswer(response));
  }
}

/// The body of the device's transit router's [response]: throws
/// [http.RequestAbortedException] if it was cancelled (the router's 499), and
/// [TransitPlanError] if it failed.
List<int> transitAnswer(TransitResponse response) {
  if (response.status == 499) throw http.RequestAbortedException();
  return transitBody(response.status, response.body);
}

/// The [body] of a transit router's answer, which came with [status], from the device
/// or a server: throws [TransitPlanError] if it failed. A server's 499 is a failure
/// like any other: only the device's router says a question was cancelled that way,
/// and [transitAnswer] reads it.
List<int> transitBody(int status, List<int> body) {
  if (status != 200) {
    Object? json;
    try {
      json = jsonDecode(utf8.decode(body));
    } on FormatException {
      // Not the router's words: a proxy's error page, or nothing.
    }
    final error = json is Map<String, Object?> ? json : const {};
    throw TransitPlanError(
      error['kind'] as String? ?? 'failed',
      error['error'] as String? ?? 'status $status',
    );
  }
  return body;
}

/// The [body] of the transit router's answer to a departures lookup, which came with
/// [status], from the device or a server: throws as [transitBody] does, and
/// [TransitDeparturesUnsupported] if the router doesn't know the question. With
/// [device], a 499 is the device's router saying it was cancelled, as for
/// [transitAnswer].
///
/// A router that knows it says why it can't answer (`{"error": …, "kind": …}`), also
/// when what's missing is a feed, a stop or a date, which are 404s too. A 404 that
/// doesn't is the path's own: nothing answers there.
List<int> departuresAnswer(int status, List<int> body, {required bool device}) {
  if (device && status == 499) throw http.RequestAbortedException();
  if (status == 200) return body;
  Object? error;
  try {
    error = jsonDecode(utf8.decode(body));
  } on FormatException {
    // Not the router's words: a 404 page, or nothing.
  }
  final kind = error is Map<String, Object?> ? error['kind'] : null;
  if (kind is! String) {
    if (status == 404) throw const TransitDeparturesUnsupported();
    throw TransitPlanError('failed', 'status $status');
  }
  final message = (error as Map<String, Object?>)['error'];
  throw TransitPlanError(kind, message is String ? message : 'status $status');
}

/// Provides what directions need to the widgets below it.
class DirectionsScope extends InheritedWidget {
  const DirectionsScope({
    super.key,
    required this.routes,
    required this.transit,
    required this.location,
    this.clock = DateTime.now,
    required super.child,
  });

  final RouteSource routes;
  final TransitSource transit;
  final LocationSource location;

  /// The time, for when a route arrives and how long until a journey does; a test
  /// gives its own.
  final DateTime Function() clock;

  static DirectionsScope of(BuildContext context) =>
      context.getInheritedWidgetOfExactType<DirectionsScope>()!;

  @override
  bool updateShouldNotify(DirectionsScope oldWidget) =>
      routes != oldWidget.routes ||
      transit != oldWidget.transit ||
      location != oldWidget.location ||
      clock != oldWidget.clock;
}
