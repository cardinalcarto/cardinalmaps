import 'dart:convert';

import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/store/store.dart' show LngLat;
import 'package:flutter_test/flutter_test.dart';

/// 2026-06-15 08:00 in Seattle, in POSIX seconds.
const _eight = 1781535600;

DateTime _at(int seconds) =>
    DateTime.fromMillisecondsSinceEpoch(seconds * 1000);

void main() {
  group('a stop departures request', () {
    test('names the stop, the span and the mode, and the alighting stop if '
        'given', () {
      final query = (
        feed: 'metro',
        stopId: 'A',
        from: _at(_eight - 180),
        to: _at(_eight + 180),
        alightStopId: null,
      );
      expect(stopDeparturesRequest(query, TransitAccess.walking), {
        'feed': 'metro',
        'stop_id': 'A',
        'from': _eight - 180,
        'to': _eight + 180,
        'mode': 'walking',
      });
      expect(
        stopDeparturesRequest((
          feed: 'metro',
          stopId: 'A',
          from: _at(_eight - 180),
          to: _at(_eight + 180),
          alightStopId: 'B',
        ), TransitAccess.wheelchair)['alight_stop_id'],
        'B',
      );
    });
  });

  group('a stop departures answer', () {
    test('says, of each, its route, and when it reaches the alighting stop if '
        'it lets the rider off there', () {
      final body = utf8.encode(
        jsonEncode({
          'generated_at': _eight,
          'departures': [
            {
              'trip_id': '44a',
              'start_date': '20260615',
              'headsign': 'Ballard',
              'route': {'route_id': '44', 'short_name': '44', 'route_type': 3},
              'status': 'live',
              'departure': _eight + 60,
              'scheduled_departure': _eight,
              'arrival': _eight + 660,
              'scheduled_arrival': _eight + 600,
              'alerts': [0],
            },
            {
              'trip_id': '7a',
              'start_date': '20260615',
              'route': {'route_id': '7', 'short_name': '7', 'route_type': 3},
              'status': 'scheduled',
              'departure': _eight + 120,
            },
          ],
          'alerts': [
            {
              'id': 'a1',
              'effect': 'detour',
              'header': [
                {'text': 'Detour'},
              ],
            },
          ],
        }),
      );
      final [the44, the7] = StopLineDeparture.decodeLookup(body);
      expect(the44.route?.id, '44');
      expect(the44.departure, _at(_eight + 60));
      expect(the44.arrival, _at(_eight + 660));
      expect(the44.scheduledArrival, _at(_eight + 600));
      expect(the44.alerts.single.header, 'Detour');
      expect(the7.route?.id, '7');
      expect(the7.arrival, isNull);
    });
  });

  test('a ride without an alighting stop asks for none', () {
    final request = rideRequest((
      feed: 'metro',
      boardStopId: 'A',
      alightStopId: null,
      tripId: '44a',
      startDate: '20260615',
      departure: _at(_eight),
    ), TransitAccess.walking);
    expect(request.containsKey('alight_stop_id'), isFalse);
    expect(request['board_stop_id'], 'A');
  });

  test('a plan from a ride names it in place of an origin', () {
    expect(
      rideOriginRequest(
        (
          feed: 'metro',
          tripId: '44a',
          startDate: '20260615',
          nextStopId: 'A1',
          nextStopArrival: _at(_eight + 300),
        ),
        const LngLat(-122.33, 47.61),
        TransitAccess.cycling,
      ),
      {
        'from_ride': {
          'feed': 'metro',
          'trip_id': '44a',
          'start_date': '20260615',
          'next_stop_id': 'A1',
          'next_stop_arrival': _eight + 300,
        },
        'destination': {'lat': 47.61, 'lon': -122.33},
        'mode': 'cycling',
        'allow_unknown_bikes': true,
        'allow_unknown_bus_bikes': true,
      },
    );
  });
}
