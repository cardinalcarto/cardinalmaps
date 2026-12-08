/// Synthetic journeys for go mode's tests, laid out along a street grid so fixes can
/// be put at, between and past their stops.
library;

import 'dart:convert';

import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/store/store.dart' show LngLat;

import '../fakes/fake_transit.dart' show polyline6;

/// 2026-11-30 17:00 UTC, in POSIX seconds: the journeys' minute 0.
final int t0 = DateTime.utc(2026, 11, 30, 17).millisecondsSinceEpoch ~/ 1000;

/// [minutes] and [seconds] after [t0].
DateTime at(int minutes, [int seconds = 0]) =>
    DateTime.fromMillisecondsSinceEpoch((t0 + minutes * 60 + seconds) * 1000);

/// A place, as `(lat, lng)`.
typedef Point = (double, double);

/// Where the rider starts.
const startPoint = (47.600, -122.330);

/// The first ride's stops, a straight line north, about 445 m apart.
const stopA = (47.602, -122.330);
const stopA1 = (47.606, -122.330);
const stopA2 = (47.610, -122.330);
const stopB = (47.614, -122.330);

/// The second ride's stops, a block east of the first's line.
const stopC = (47.614, -122.327);
const stopC1 = (47.618, -122.327);
const stopD = (47.622, -122.327);

/// The second ride's stops when it boards where the first alights.
const stopB1 = (47.618, -122.330);
const stopE = (47.622, -122.330);

/// Stops west of B along the street, where the 40 turns after B on some of its runs.
const stopW1 = (47.614, -122.333);
const stopW2 = (47.614, -122.336);

/// Routes, as a plan's JSON has them.
const route40 = {'route_id': '40', 'short_name': '40', 'route_type': 3};
const route7 = {'route_id': '7', 'short_name': '7', 'route_type': 3};
const route44 = {'route_id': '44', 'short_name': '44', 'route_type': 3};
const route8 = {'route_id': '8', 'short_name': '8', 'route_type': 3};

/// The stops' time zone's offset from UTC, in seconds, as a plan gives it: Pacific
/// standard time, so [t0] is 9:00 AM at the stops whatever the device's zone, and
/// clock times are tested the same anywhere.
const stopUtcOffset = -8 * 3600;

/// A journey and where it ends.
typedef GoTrip = ({Journey journey, LngLat destination});

Map<String, Object?> _stop(
  String name,
  Point p,
  int time, {
  int delay = 0,
  int? utcOffset = stopUtcOffset,
}) => {
  'feed': 'test',
  'stop_id': name,
  'name': name,
  'latitude': p.$1,
  'longitude': p.$2,
  'arrival': time + delay,
  'departure': time + delay,
  'scheduled_arrival': time,
  'scheduled_departure': time,
  if (delay != 0) ...{
    'predicted_arrival': time + delay,
    'predicted_departure': time + delay,
  },
  'utc_offset_seconds': ?utcOffset,
};

Map<String, Object?> _walk(
  String type,
  int from,
  int to, {
  (String, Point)? a,
  (String, Point)? b,
  String mode = 'walking',
  int? utcOffset = stopUtcOffset,
  List<Point>? path,
}) => {
  'type': type,
  'mode': mode,
  'accessibility': 'unknown',
  'duration_seconds': to - from,
  'departure': from,
  'arrival': to,
  if (type == 'access') 'stop': _stop(b!.$1, b.$2, to, utcOffset: utcOffset),
  if (type == 'egress') 'stop': _stop(a!.$1, a.$2, from, utcOffset: utcOffset),
  if (type == 'transfer') ...{
    'from': _stop(a!.$1, a.$2, from, utcOffset: utcOffset),
    'to': _stop(b!.$1, b.$2, to, utcOffset: utcOffset),
  },
  if (path != null)
    'walk': {
      'distance_meters': 222,
      'shape': polyline6([
        for (final p in path) [p.$2, p.$1],
      ]),
      'maneuvers': <Object>[],
    },
};

Map<String, Object?> _departure(
  String trip,
  int departs,
  int ride, {
  bool suggested = false,
  bool missed = false,
  int delay = 0,
  Map<String, Object?>? route,
}) => {
  'trip_id': trip,
  'start_date': '20261130',
  'route': ?route,
  'status': delay != 0 ? 'live' : 'scheduled',
  'departure': departs + delay,
  'arrival': departs + ride + delay,
  'scheduled_departure': departs,
  'scheduled_arrival': departs + ride,
  if (delay != 0) ...{'delay_seconds': delay, 'realtime': true},
  if (suggested) 'suggested': true,
  if (missed) 'missed': true,
};

Map<String, Object?> _ride({
  required Map<String, Object?> route,
  required String trip,
  required List<(String, Point)> stops,
  required int departs,
  required int seconds,
  required List<Map<String, Object?>> departures,
  int? transfer,
  int delay = 0,
  Map<String, Object?>? vehicle,
  int? utcOffset = stopUtcOffset,
}) {
  final last = stops.length - 1;
  return {
    'type': 'transit',
    'accessibility': 'accessible',
    'departure': departs + delay,
    'arrival': departs + seconds + delay,
    'duration_seconds': seconds,
    'wait_seconds': 0,
    'transfer_seconds': ?transfer,
    if (delay != 0) ...{'delay_seconds': delay, 'realtime': true},
    'route': route,
    'trip': {'trip_id': trip, 'start_date': '20261130', 'headsign': 'North'},
    'stops': [
      for (final (i, (name, p)) in stops.indexed)
        _stop(
          name,
          p,
          departs + seconds * i ~/ last,
          delay: delay,
          utcOffset: utcOffset,
        ),
    ],
    'shape': polyline6([
      for (final (_, p) in stops) [p.$2, p.$1],
    ]),
    'vehicle': ?vehicle,
    'alerts': <Object>[],
    'departures': departures,
  };
}

/// A journey of a walk from [startPoint] to stop A (minutes 0 to 3), the 40 from A to
/// B, then, with [secondRide], a walk to C and the 8 from C to D, or with no
/// [transfer], the 8 from B to E; and, with [egress], a walk to the destination a
/// block east of the last stop, three minutes. Without [access] the journey starts at
/// stop A.
///
/// The 40 leaves A at minute 5 ([firstRideDelay] seconds late, by real-time data)
/// and takes [firstRideMinutes], stopping at A1 and A2 on the way. It lists its own
/// run (`40a`) and three others between A and B: the 7 at minute 6 (`7a`), and the
/// 40 at 13 (`40b`) and 21 (`40c`). With [missedEarlier], it lists first the 40 at
/// minute 2 (`40z`), which the plan has the rider miss by the walk to A. With
/// [vehicle], real-time data places its vehicle.
///
/// The 8 leaves at minute 20 (`8a`), then 30 (`8b`) and 40 (`8c`), taking 8 minutes;
/// it's ready three minutes after the 40 arrives (one without [transfer]).
///
/// The walks are by [streetMode], as the plan names it: `walking`, `cycling` or
/// `wheelchair`.
///
/// With [walkPath], the walk to stop A has its path, straight north from [startPoint]
/// to the stop, 222 m, so how far along it the rider is can be measured; with
/// [egressPath], the walk to the destination has its path, straight east.
///
/// Its stops' time zone is [utcOffset]'s, [stopUtcOffset] unless it's given; with
/// null, the plan doesn't say, and the app takes the device's.
///
/// With [fromRide], the journey is one planned from a ride the rider is on: it starts
/// with the 40 (on [firstRideTrip]), which lists no departures, as the rest of that
/// ride.
///
/// With [startMinute], every time is that many minutes later: the walk to A starts
/// then, and the 40 leaves A five minutes after.
GoTrip goTrip({
  bool access = true,
  bool secondRide = true,
  bool transfer = true,
  bool egress = true,
  bool fromRide = false,
  int firstRideDelay = 0,
  int firstRideMinutes = 10,
  String firstRideTrip = '40a',
  bool missedEarlier = false,
  Map<String, Object?>? vehicle,
  String streetMode = 'walking',
  int? utcOffset = stopUtcOffset,
  bool walkPath = false,
  bool egressPath = false,
  int startMinute = 0,
  Map<String, Object?> firstRoute = route40,
}) {
  // A ride the rider is on has no walk to it.
  final walksToStop = access && !fromRide;
  int m(int minutes) => t0 + (startMinute + minutes) * 60;
  final ride1 = firstRideMinutes * 60;
  final firstArrives = m(5) + ride1 + firstRideDelay;
  final legs = <Map<String, Object?>>[
    if (walksToStop)
      _walk(
        'access',
        m(0),
        m(3),
        b: ('A', stopA),
        mode: streetMode,
        utcOffset: utcOffset,
        path: walkPath ? [startPoint, stopA] : null,
      ),
    _ride(
      route: firstRoute,
      trip: firstRideTrip,
      stops: [('A', stopA), ('A1', stopA1), ('A2', stopA2), ('B', stopB)],
      departs: m(5),
      seconds: ride1,
      delay: firstRideDelay,
      vehicle: vehicle,
      utcOffset: utcOffset,
      departures: fromRide
          ? const []
          : [
              if (missedEarlier) _departure('40z', m(2), ride1, missed: true),
              _departure(
                firstRideTrip,
                m(5),
                ride1,
                suggested: true,
                delay: firstRideDelay,
              ),
              _departure('7a', m(6), ride1 + 60, route: route7),
              _departure('40b', m(13), ride1),
              _departure('40c', m(21), ride1),
            ],
    ),
  ];
  Point last = stopB;
  if (secondRide) {
    final stops = transfer
        ? [('C', stopC), ('C1', stopC1), ('D', stopD)]
        : [('B', stopB), ('B1', stopB1), ('E', stopE)];
    if (transfer) {
      legs.add(
        _walk(
          'transfer',
          firstArrives,
          firstArrives + 180,
          a: ('B', stopB),
          b: ('C', stopC),
          mode: streetMode,
          utcOffset: utcOffset,
        ),
      );
    }
    legs.add(
      _ride(
        route: route8,
        trip: '8a',
        stops: stops,
        departs: m(20),
        seconds: 480,
        transfer: transfer ? 180 : 60,
        utcOffset: utcOffset,
        departures: [
          _departure('8a', m(20), 480, suggested: true),
          _departure('8b', m(30), 480),
          _departure('8c', m(40), 480),
        ],
      ),
    );
    last = stops.last.$2;
  }
  final destination = egress ? (last.$1, last.$2 + 0.003) : last;
  final lastArrives = secondRide ? m(28) : firstArrives;
  if (egress) {
    legs.add(
      _walk(
        'egress',
        lastArrives,
        lastArrives + 180,
        a: (secondRide ? (transfer ? 'D' : 'E') : 'B', last),
        mode: streetMode,
        utcOffset: utcOffset,
        path: egressPath ? [last, destination] : null,
      ),
    );
  }
  final departs = walksToStop ? m(0) : m(5);
  final arrives = lastArrives + (egress ? 180 : 0);
  final plan = TransitPlan.fromJson({
    'journeys': [
      {
        'departure': departs,
        'arrival': arrives,
        'duration_seconds': arrives - departs,
        'trips': secondRide ? 2 : 1,
        'legs': legs,
      },
    ],
  });
  return (
    journey: plan.journeys.single,
    destination: LngLat(destination.$2, destination.$1),
  );
}

/// The 40's run [trip] from stop A on past B to where it ends, as a ride lookup without
/// an alighting stop has it: on north through B1 to E, or with [turnWest], turning
/// west at B through W1 to W2. It leaves A at minute 5 and reaches B at 15.
TransitLeg onwardFromA({String trip = '40a', bool turnWest = false}) =>
    TransitLeg.fromJson(
      _ride(
        route: route40,
        trip: trip,
        stops: [
          ('A', stopA),
          ('A1', stopA1),
          ('A2', stopA2),
          ('B', stopB),
          if (turnWest) ...[('W1', stopW1), ('W2', stopW2)],
          if (!turnWest) ...[('B1', stopB1), ('E', stopE)],
        ],
        departs: t0 + 5 * 60,
        seconds: 1000,
        departures: const [],
      ),
    );

/// The 40 out from A to B and back down the same street to A, as a run that turns at
/// the end of its line has it: its last stop, A3, is where A is.
TransitLeg outAndBack() => TransitLeg.fromJson(
  _ride(
    route: route40,
    trip: '40r',
    stops: [('A', stopA), ('B', stopB), ('A3', stopA)],
    departs: t0 + 5 * 60,
    seconds: 1200,
    departures: const [],
  ),
);

/// The departures the plan lists for the 40's ride from A to B, as a departures lookup
/// between A and B would give them now, the 40 [firstRideDelay] seconds late; with
/// [startMinute], as [goTrip]'s.
List<RideDeparture> departuresFromA({
  int firstRideDelay = 0,
  int startMinute = 0,
}) => goTrip(
  firstRideDelay: firstRideDelay,
  startMinute: startMinute,
).journey.rides.first.departures;

/// The departures between C and D, as a departures lookup would give them now, the 8
/// at minute 20 [firstDelay] seconds late (early, below zero).
List<RideDeparture> departuresFromC({int firstDelay = 0}) {
  int m(int minutes) => t0 + minutes * 60;
  return [
    for (final d in [
      _departure('8a', m(20), 480, delay: firstDelay),
      _departure('8b', m(30), 480),
      _departure('8c', m(40), 480),
    ])
      RideDeparture.listed({...d, 'route': route8, 'headsign': 'North'}),
  ];
}

/// A stop lookup's departure on [trip] of [route], leaving at [departs], reaching the
/// alighting stop asked about at [arrives] if it lets the rider off there.
Map<String, Object?> stopDeparture(
  String trip,
  DateTime departs, {
  required Map<String, Object?> route,
  DateTime? arrives,
}) {
  int seconds(DateTime t) => t.millisecondsSinceEpoch ~/ 1000;
  return {
    'trip_id': trip,
    'start_date': '20261130',
    'headsign': 'North',
    'route': route,
    'status': 'scheduled',
    'departure': seconds(departs),
    'scheduled_departure': seconds(departs),
    if (arrives != null) ...{
      'arrival': seconds(arrives),
      'scheduled_arrival': seconds(arrives),
    },
  };
}

/// [departures], as a stop lookup's answer is read.
List<StopLineDeparture> stopDepartures(List<Map<String, Object?>> departures) =>
    StopLineDeparture.decodeLookup(
      utf8.encode(jsonEncode({'generated_at': t0, 'departures': departures})),
    );

/// A vehicle at [p], seen at [seen], running [trip].
Map<String, Object?> vehicleAt(Point p, DateTime seen, {String trip = '40a'}) =>
    {
      'id': 'v1',
      'trip_id': trip,
      'latitude': p.$1,
      'longitude': p.$2,
      'timestamp': seen.millisecondsSinceEpoch ~/ 1000,
    };

/// A plan of [journey] alone, as directions would be given it.
TransitPlan planOf(Journey journey) {
  final empty = TransitPlan.fromJson({'journeys': <Object>[]});
  return TransitPlan(
    journeys: [journey],
    realtime: empty.realtime,
    feedsApplied: 0,
    feedsReported: 0,
  );
}

/// A ride due north, its stops [stops] meters from the first and at the seconds after
/// [t0] each gives, scheduled and as run: for the ride bar's timeline.
TransitLeg legWithTimes(List<({double meters, int seconds})> stops) {
  Point at(double meters) => (47.6 + meters / 111195, -122.33);
  final first = stops.first.seconds, last = stops.last.seconds;
  return TransitLeg.fromJson({
    'type': 'transit',
    'accessibility': 'accessible',
    'departure': t0 + first,
    'arrival': t0 + last,
    'duration_seconds': last - first,
    'wait_seconds': 0,
    'route': route40,
    'trip': {'trip_id': 'timed', 'start_date': '20261130', 'headsign': 'North'},
    'stops': [
      for (final (i, s) in stops.indexed)
        _stop('S$i', at(s.meters), t0 + s.seconds),
    ],
    'shape': polyline6([
      for (final s in stops) [at(s.meters).$2, at(s.meters).$1],
    ]),
    'alerts': <Object>[],
    'departures': <Object>[],
  });
}
