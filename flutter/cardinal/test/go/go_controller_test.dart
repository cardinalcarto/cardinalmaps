import 'dart:async';
import 'dart:math' as math;

import 'package:cardinal/directions/connections.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/go/go_controller.dart';
import 'package:cardinal/go/go_signals.dart';
import 'package:cardinal/navigation/location_activity.dart';
import 'package:cardinal/navigation/shared_fixes.dart';
import 'package:cardinal/store/store.dart' show LngLat;
import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart' show NavLocation;

import '../fakes/fake_navigation.dart';
import '../fakes/fake_transit.dart';
import 'go_fakes.dart';
import 'go_journey.dart';

/// A controller over fakes, its clock minute 0 of the journeys ([at]) plus the fake
/// time elapsed.
class Harness {
  Harness(this.async) {
    controller = GoController(
      location: SharedFixes(source),
      planner: planner,
      source: transit,
      clock: now,
    );
  }

  final FakeAsync async;
  final planner = FakePlanner();

  /// Where the rides' live data, the stop's departures and the trip on past a stop
  /// come from, answered by the test.
  final transit = FakeTransit();
  late final GoController controller;
  late GoTrip trip;

  /// Where fixes come from, and the activities they were asked for, in turn.
  final source = FakeNavigationLocation();
  int get listens => source.activities.length;

  bool get listening => source.listening;
  GoState get state => controller.state;
  ConnectionChain get chain => controller.chain!;

  DateTime now() => at(0).add(async.elapsed);

  /// A fix at [p] now, or taken [age] ago.
  NavLocation fix(
    Point p, {
    double? speed = 0,
    double accuracy = 5,
    Duration age = Duration.zero,
  }) => NavLocation(
    lat: p.$1,
    lng: p.$2,
    horizontalAccuracy: accuracy,
    speed: speed,
    timestampMs: now().subtract(age).millisecondsSinceEpoch,
  );

  void send(
    Point p, {
    double? speed = 0,
    double accuracy = 5,
    Duration age = Duration.zero,
  }) {
    source.send(fix(p, speed: speed, accuracy: accuracy, age: age));
    async.flushMicrotasks();
  }

  /// Moves the clock on to [time].
  void until(DateTime time) => async.elapse(time.difference(now()));

  void second() => async.elapse(const Duration(seconds: 1));

  void start(GoTrip trip, {Point? from, int? boarded}) {
    this.trip = trip;
    controller.start(
      ConnectionChain(trip.journey),
      destination: trip.destination,
      access: TransitAccess.walking,
      at: from == null ? null : fix(from),
      boarded: boarded,
    );
    async.flushMicrotasks();
  }

  /// The questions for legs not yet answered nor given up on: of a departure between
  /// a ride's stops, or with [onward], of a trip on from its boarding stop.
  Iterable<RideQuestion> pendingRides({bool onward = false}) =>
      transit.rides.where(
        (q) =>
            !q.answer.isCompleted &&
            !q.aborted &&
            (q.query.alightStopId == null) == onward,
      );

  /// Answers every leg asked for [leg]'s departure, as real-time data has it now.
  void answerLegs(TransitLeg leg) {
    final asked = pendingRides().where((q) => q.query.tripId == leg.tripId);
    expect(asked, isNotEmpty);
    for (final q in asked.toList()) {
      q.answer.complete(leg);
    }
    async.flushMicrotasks();
  }

  /// Answers the trip on past its stop asked for as [leg]'s trip was boarded.
  void answerOnward(TransitLeg leg) {
    final asked = pendingRides(onward: true)
        .where((q) => q.query.tripId == leg.tripId)
        .toList();
    expect(asked, hasLength(1));
    asked.single.answer.complete(leg);
    async.flushMicrotasks();
  }

  /// Answers the departures asked for between [board] and the ride's alighting stop.
  void answerDepartures(String board, List<RideDeparture> departures) {
    final asked = transit.departuresAsked
        .where(
          (q) =>
              !q.answer.isCompleted &&
              !q.aborted &&
              q.query.boardStopId == board,
        )
        .toList();
    expect(asked, hasLength(1));
    asked.single.answer.complete(departures);
    async.flushMicrotasks();
  }

  /// At [stop], then moving north from it like a bus for [fixes] fixes, a second apart.
  void board(Point stop, {int fixes = boardedFixes, double speed = 8}) {
    send(stop);
    for (var i = 1; i <= fixes; i++) {
      second();
      send((stop.$1 + 0.0001 * i * i, stop.$2), speed: speed);
    }
  }

  /// Dismisses every notice showing.
  void dismissAll() {
    for (final notice in controller.notices) {
      controller.dismiss(notice);
    }
  }

  /// A second on, [meters] before [stop], heading north along the line into it.
  void getOff(Point stop, {double meters = 22}) {
    second();
    send((stop.$1 - meters / metersPerDegree, stop.$2), speed: 4);
  }

  /// A second on, [meters] north of [stop] along the line, at [speed].
  void past(Point stop, double meters, {double speed = 10}) {
    second();
    send((stop.$1 + meters / metersPerDegree, stop.$2), speed: speed);
  }

  /// Started from the start on [trip] (by default [goTrip]'s), waiting at stop A at
  /// minute 4.
  void waitAtA([GoTrip? trip]) {
    start(trip ?? goTrip(), from: startPoint);
    until(at(4));
    send(stopA);
    expect(state, GoState.waiting);
  }

  /// Waiting at A, then on the 40 just after minute 5.
  void rideFromA() {
    waitAtA();
    until(at(5));
    board(stopA);
    expect(state, GoState.riding);
  }
}

/// Meters in a degree of latitude.
const metersPerDegree = 111195.0;

/// [meters] east of [p].
Point east(Point p, double meters) =>
    (p.$1, p.$2 + meters / (metersPerDegree * math.cos(p.$1 * math.pi / 180)));

void fakeAsync(void Function(FakeAsync async, Harness h) body) {
  FakeAsync().run((async) {
    final h = Harness(async);
    body(async, h);
    // Leaves nothing running between tests.
    unawaited(h.controller.end());
    async.flushMicrotasks();
    async.flushTimers();
  });
}

void main() {
  group('transitions', () {
    test('idle to transferring, on Go away from the boarding stop', () {
      fakeAsync((async, h) {
        expect(h.state, GoState.idle);
        h.start(goTrip(), from: startPoint);
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 0);
        expect(h.controller.leg, 0);
        expect(h.listening, isTrue);
        expect(h.controller.bubble, const GoMinutes(5));
      });
    });

    test('idle to transferring, on Go where the rider is not known', () {
      fakeAsync((async, h) {
        h.start(goTrip());
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 0);
      });
    });

    test('idle to transferring with no walk, on Go for a journey starting at a '
        'stop', () {
      fakeAsync((async, h) {
        h.start(goTrip(access: false), from: startPoint);
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 0);
        expect(h.controller.leg, isNull);
      });
    });

    test('idle to waiting, on Go at the boarding stop', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: stopA);
        expect(h.state, GoState.waiting);
        expect(h.controller.ride, 0);
        expect(h.controller.leg, 1);
      });
    });

    test(
      'idle to riding, on Go from the boarding dialog, with no line card',
      () {
        fakeAsync((async, h) {
          h.until(at(5, 10));
          h.start(goTrip(), from: stopA, boarded: 0);
          expect(h.state, GoState.riding);
          expect(h.controller.ride, 0);
          expect(h.controller.leg, 1);
          expect(h.controller.notices, isEmpty);
          // No card, but the lines that left then, for Change line on the row.
          expect(
            [for (final l in h.controller.boardedLines) l.tripId],
            ['40a', '7a'],
          );
          expect(h.controller.lineChoices?.assumed.tripId, '40a');
        });
      },
    );

    test('transferring to waiting, on reaching the boarding stop', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.until(at(3));
        h.send((47.6015, -122.330));
        expect(h.state, GoState.transferring);
        h.second();
        h.send(stopA);
        expect(h.state, GoState.waiting);
        expect(h.controller.ride, 0);
        expect(h.controller.bubble, const GoMinutes(1));
      });
    });

    test('transferring to arrived, on reaching the destination after the last '
        'ride', () {
      fakeAsync((async, h) {
        h.start(goTrip(secondRide: false), from: startPoint);
        h.until(at(4));
        h.send(stopA);
        h.until(at(5));
        h.board(stopA);
        h.until(at(15));
        h.getOff(stopB);
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, isNull);
        expect(h.controller.leg, 2);
        // Off a few seconds after minute 15, at the start of the three minute walk:
        // arrival three minutes from now, as the walk left has it.
        expect(h.controller.bubble, const GoMinutes(3));
        h.until(at(17));
        final to = h.trip.destination;
        h.send((to.lat, to.lon));
        expect(h.state, GoState.arrived);
        expect(h.controller.bubble, isNull);
      });
    });

    test('waiting to riding, on moving off from the stop along the line', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(5));
        h.board(stopA, fixes: boardedFixes - 1);
        expect(h.state, GoState.waiting);
        h.second();
        h.send((stopA.$1 + 0.0010, stopA.$2), speed: 8);
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 0);
        expect(h.controller.leg, 1);
      });
    });

    test('waiting stays waiting, walking off sideways from the stop', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(4, 30));
        for (final m in <double>[20, 80, 150, 400]) {
          h.second();
          h.send(east(stopA, m), speed: 1.2);
        }
        expect(h.state, GoState.waiting);
      });
    });

    test('riding to transferring, on getting off at the alighting stop', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(15));
        h.getOff(stopB, meters: 40);
        expect(h.state, GoState.riding);
        h.getOff(stopB, meters: 29);
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 1);
        expect(h.controller.leg, 2);
        // The 8 leaves at minute 20.
        expect(h.controller.bubble, const GoMinutes(4));
      });
    });

    test('riding to waiting, on getting off where the next ride boards', () {
      fakeAsync((async, h) {
        h.start(goTrip(transfer: false), from: stopA);
        h.until(at(5));
        h.board(stopA);
        h.until(at(15));
        h.getOff(stopB);
        expect(h.state, GoState.waiting);
        expect(h.controller.ride, 1);
      });
    });

    test(
      'riding to arrived, on getting off at a stop that is the destination',
      () {
        fakeAsync((async, h) {
          h.start(goTrip(secondRide: false, egress: false), from: stopA);
          h.until(at(5));
          h.board(stopA);
          h.until(at(15));
          h.getOff(stopB);
          expect(h.state, GoState.arrived);
          expect(h.controller.ride, isNull);
        });
      },
    );

    test('arrived to idle, 5 min after arriving', () {
      fakeAsync((async, h) {
        h.start(goTrip(secondRide: false, egress: false), from: stopA);
        h.until(at(5));
        h.board(stopA);
        h.until(at(15));
        h.getOff(stopB);
        expect(h.state, GoState.arrived);
        async.elapse(arrivedTimeout - const Duration(seconds: 1));
        expect(h.state, GoState.arrived);
        async.elapse(const Duration(seconds: 1));
        expect(h.state, GoState.idle);
        expect(h.listening, isFalse);
        expect(h.controller.chain, isNull);
      });
    });

    test('any to idle, on End: stops the fixes and forgets the trip', () {
      fakeAsync((async, h) {
        h.rideFromA();
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.state, GoState.idle);
        expect(h.listening, isFalse);
        expect(h.controller.chain, isNull);
        expect(h.controller.notices, isEmpty);
        expect(h.controller.bubble, isNull);
      });
    });

    test('arrived to idle, on End', () {
      fakeAsync((async, h) {
        h.start(goTrip(secondRide: false, egress: false), from: stopA);
        h.until(at(5));
        h.board(stopA);
        h.until(at(15));
        h.getOff(stopB);
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.state, GoState.idle);
      });
    });

    test('start is only from idle', () {
      fakeAsync((async, h) {
        h.start(goTrip());
        expect(() => h.start(goTrip()), throwsStateError);
      });
    });
  });

  group('boarding', () {
    test('on the line more than 60 m past the stop, at any speed', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(5));
        h.past(stopA, boardedDistance - 1, speed: 0.5);
        expect(h.state, GoState.waiting);
        h.past(stopA, boardedDistance + 1, speed: 0.5);
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 0);
        expect(h.chain.rides[0].departure!.tripId, '40a');
      });
    });

    test('moving off sideways stays waiting', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(5, 30));
        for (final m in <double>[30, 90, 150, 300, 600]) {
          h.second();
          h.send(east(stopA, m), speed: 10);
        }
        expect(h.state, GoState.waiting);
      });
    });

    test('back the way the vehicle comes stays waiting', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(5, 30));
        for (final m in <double>[30, 90, 150, 300, 600]) {
          h.second();
          h.send((stopA.$1 - m / metersPerDegree, stopA.$2), speed: 10);
        }
        expect(h.state, GoState.waiting);
      });
    });

    test('on the way to the stop, only once at it', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.until(at(4));
        h.send((stopA.$1 + 70 / metersPerDegree, stopA.$2));
        expect(h.state, GoState.transferring);
        h.second();
        h.send(stopA);
        expect(h.state, GoState.waiting);
        h.past(stopA, 70);
        expect(h.state, GoState.riding);
      });
    });
  });

  group('the departure boarded', () {
    test('the late bus without real-time data: shown as left, then boarded, '
        'on the departure closest to boarding', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(6, 30));
        h.send(stopA);
        final left = h.controller.left!;
        expect(left.at, at(5));
        expect(h.chain.rides[0].departures[left.next!].tripId, '40b');
        expect(h.controller.bubble, const GoMinutes(6));
        expect(h.chain.rides[0].departureTime, at(5));
        expect(h.controller.notices, isEmpty);
        // The 40 comes three minutes late, and the rider leaves on it.
        h.until(at(8));
        h.send(stopA);
        h.past(stopA, 30, speed: 4);
        h.past(stopA, 80, speed: 6);
        expect(h.state, GoState.riding);
        expect(h.controller.left, isNull);
        expect(h.chain.rides[0].departure!.tripId, '40a');
        expect(h.chain.rides[1].departure!.tripId, '8a');
        expect(h.planner.fromHereAsked, isEmpty);
      });
    });

    test('the late bus the plan has the rider miss: boarded, that one, '
        'whether the journey was Go\'s or planned again', () {
      for (final again in [false, true]) {
        fakeAsync((async, h) {
          h.start(goTrip(missedEarlier: !again), from: startPoint);
          if (again) {
            h.until(at(1));
            h.send(startPoint);
            h.planner.answer = goTrip(missedEarlier: true).journey;
            unawaited(h.controller.replan());
            async.flushMicrotasks();
          }
          expect(h.chain.rides[0].departures.first.missed, isTrue);
          // The 40 at 2 comes late, without real-time data, as the rider
          // reaches A, and they leave on it.
          h.until(at(3));
          h.board(stopA);
          expect(h.state, GoState.riding, reason: 'again: $again');
          expect(
            h.chain.rides[0].departure!.tripId,
            '40z',
            reason: 'again: $again',
          );
        });
      }
    });

    test('boarded nearer the next one of the line: that one, what follows '
        're-timed', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(12, 30));
        h.board(stopA);
        expect(h.state, GoState.riding);
        expect(h.chain.rides[0].departure!.tripId, '40b');
        // Off the 40 at 23, ready for the 8 at 26: the one at 30.
        expect(h.chain.rides[1].departure!.tripId, '8b');
        // The rider didn't choose it: no Undo.
        expect(h.controller.notices.whereType<TripRetimed>(), isEmpty);
      });
    });

    test("I'm on board takes the departure closest to now too", () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(12));
        h.controller.onBoard();
        expect(h.state, GoState.riding);
        expect(h.chain.rides[0].departure!.tripId, '40b');
      });
    });

    test("another line's departure is never taken by its time", () {
      fakeAsync((async, h) {
        h.waitAtA();
        // The 7 leaves at 6, the 40s at 5 and 13.
        h.until(at(6));
        h.board(stopA);
        expect(h.chain.rides[0].departure!.tripId, '40a');
        // The line correction still lists the 7 that left then.
        final card = h.controller.notices.whereType<LineCorrection>().single;
        expect([for (final l in card.candidates) l.tripId], ['40a', '7a']);
      });
    });

    test("the departure's own vehicle reported at the stop keeps it", () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(12));
        h.answerLegs(
          goTrip(vehicle: vehicleAt(stopA, at(12, 20))).journey.rides.first,
        );
        h.until(at(12, 30));
        h.board(stopA);
        expect(h.chain.rides[0].departure!.tripId, '40a');
      });
    });

    test('its vehicle reported well past the stop says nothing', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(12));
        h.answerLegs(
          goTrip(vehicle: vehicleAt(stopA1, at(12, 20))).journey.rides.first,
        );
        h.until(at(12, 30));
        h.board(stopA);
        expect(h.chain.rides[0].departure!.tripId, '40b');
      });
    });
  });

  group('departure left', () {
    test('shown a full 60 s after its time, never asked, nothing re-timed', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(5, 59));
        expect(h.controller.left, isNull);
        expect(h.controller.bubble, const GoMinutes(-1));
        h.until(at(6, 1));
        final left = h.controller.left!;
        expect(left.ride, 0);
        expect(left.at, at(5));
        expect(left.route?.name, '40');
        expect(left.next, 2);
        expect(h.controller.bubble, const GoMinutes(6));
        expect(h.controller.notices, isEmpty);
        expect(h.chain.rides[0].departureTime, at(5));
        expect(h.chain.rides[1].departureTime, at(20));
        // However long the rider stays, wherever they go off the line.
        for (final m in <double>[0, 150, 400, 1000]) {
          h.second();
          h.send(east(stopA, m), speed: 1);
        }
        expect(h.state, GoState.waiting);
        expect(h.chain.rides[0].departureTime, at(5));
        expect(h.controller.notices, isEmpty);
        expect(h.planner.fromHereAsked, isEmpty);
      });
    });

    test('without GPS, near the stop or far, the same', () {
      fakeAsync((async, h) {
        h.start(goTrip());
        h.until(at(6, 30));
        expect(h.state, GoState.transferring);
        expect(h.controller.left?.next, 2);
        expect(h.controller.bubble, const GoMinutes(6));
      });
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.until(at(6, 30));
        h.send(east(startPoint, 2000), speed: 1);
        expect(h.state, GoState.transferring);
        expect(h.controller.left?.next, 2);
        expect(h.chain.rides[0].departureTime, at(5));
      });
    });

    test('the next of its line: not another line, nor one that left too', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(14, 30));
        expect(
          h.chain.rides[0].departures[h.controller.left!.next!].tripId,
          '40c',
        );
        expect(h.controller.bubble, const GoMinutes(6));
        h.until(at(22, 30));
        // None listed: the timetable is looked further ahead, and while it is,
        // nothing says there's none.
        expect(h.controller.left, isNull);
        answerNoStopDeparturesNow(h.transit, async.flushMicrotasks);
        expect(h.controller.left!.next, isNull);
        expect(h.controller.left!.nextDeparture, isNull);
        expect(h.controller.bubble, isNull);
        // Planning again from here stays the rider's to ask.
        h.send(stopA);
        unawaited(h.controller.replan());
        async.flushMicrotasks();
        expect(h.planner.fromHereAsked, hasLength(1));
      });
    });

    test('none listed: the timetable looked further ahead finds a later one '
        'of the line', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(22, 30));
        // While it's looked up, nothing says there's none: the face as it was.
        expect(h.controller.left, isNull);
        expect(h.controller.bubble, const GoMinutes(-18));
        final asked = pendingStopDepartures(h.transit).single.query;
        expect(asked.feed, 'test');
        expect(asked.stopId, 'A');
        expect(asked.alightStopId, 'B');
        expect(asked.from, at(21, 30));
        expect(asked.to, at(21, 30).add(stopDeparturesSpan));
        pendingStopDepartures(h.transit).single.answer.complete(
          stopDepartures([
            // Another line, and the 40 on a run that doesn't stop at B.
            stopDeparture('7b', at(25), route: route7, arrives: at(36)),
            stopDeparture('40x', at(27), route: route40),
            stopDeparture('40d', at(29), route: route40, arrives: at(39)),
            stopDeparture('40e', at(37), route: route40, arrives: at(47)),
          ]),
        );
        async.flushMicrotasks();
        final left = h.controller.left!;
        expect(left.at, at(5));
        expect(left.next, isNull);
        expect(left.nextDeparture?.tripId, '40d');
        expect(h.controller.bubble, const GoMinutes(6));
        // Looked up once for the departure that left, not on each refresh.
        async.elapse(refreshEvery * 3);
        expect(h.controller.left?.nextDeparture?.tripId, '40d');
        expect(h.transit.stopDeparturesAsked, hasLength(1));
        // Once that one has left too, the next found.
        h.until(at(30, 30));
        expect(h.controller.left?.nextDeparture?.tripId, '40e');
        expect(h.transit.stopDeparturesAsked, hasLength(1));
      });
    });

    test('once every one found has left too, the face stays as it was while '
        'the timetable is looked on, and changes only as it answers', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(22, 30));
        expect(h.controller.left, isNull);
        pendingStopDepartures(h.transit).single.answer.complete(
          stopDepartures([
            stopDeparture('40d', at(29), route: route40, arrives: at(39)),
          ]),
        );
        async.flushMicrotasks();
        expect(h.controller.left?.nextDeparture?.tripId, '40d');
        // 40d has left too: looked on from it, with "Next 40" as it was, never the
        // departure that left first.
        h.until(at(30, 30));
        final held = h.controller.left!;
        final asked = pendingStopDepartures(h.transit).single.query;
        expect(asked.from, at(29));
        expect(held.at, at(5));
        expect(held.nextDeparture?.tripId, '40d');
        expect(held.nextUnknown, isFalse);
        async.elapse(refreshEvery);
        expect(h.controller.left, held);
        expect(h.transit.stopDeparturesAsked, hasLength(2));
        // Asked from 40d's time, which the timetable answers with it again: not
        // looked on from it again.
        pendingStopDepartures(h.transit).single.answer.complete(
          stopDepartures([
            stopDeparture('40d', at(29), route: route40, arrives: at(39)),
            stopDeparture('40e', at(37), route: route40, arrives: at(47)),
          ]),
        );
        async.flushMicrotasks();
        expect(h.controller.left?.nextDeparture?.tripId, '40e');
        expect(h.transit.stopDeparturesAsked, hasLength(2));
      });
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(22, 30));
        expect(h.controller.left, isNull);
        pendingStopDepartures(h.transit).single.answer.complete(
          stopDepartures([
            stopDeparture('40d', at(29), route: route40, arrives: at(39)),
          ]),
        );
        async.flushMicrotasks();
        h.until(at(30, 30));
        expect(h.controller.left?.nextDeparture?.tripId, '40d');
        // Failing, it says only that it left.
        pendingStopDepartures(h.transit).single.answer
            .completeError(Exception('no timetable'));
        async.flushMicrotasks();
        expect(h.controller.left?.nextUnknown, isTrue);
      });
    });

    test('the look ahead goes on span after span to the end of the service day, '
        'and only then says none', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(22, 30));
        expect(h.controller.left, isNull);
        pendingStopDepartures(h.transit).single.answer.complete(const []);
        async.flushMicrotasks();
        // Still looking: nothing said yet.
        expect(h.controller.left, isNull);
        final second = pendingStopDepartures(h.transit).single;
        expect(second.query.from, at(21, 30).add(stopDeparturesSpan));
        second.answer.complete(
          stopDepartures([
            stopDeparture(
              '40z',
              second.query.from.add(const Duration(minutes: 30)),
              route: route40,
              arrives: second.query.from.add(const Duration(minutes: 40)),
            ),
          ]),
        );
        async.flushMicrotasks();
        expect(h.controller.left?.nextDeparture?.tripId, '40z');
      });
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(22, 30));
        expect(h.controller.left, isNull);
        answerNoStopDeparturesNow(h.transit, async.flushMicrotasks);
        expect(h.controller.left?.nextDeparture, isNull);
        expect(h.controller.left?.nextUnknown, isFalse);
        expect(h.controller.left?.noMoreToday, isTrue);
        // To the end of the ride's service day, 2026-11-30, in the stop's time
        // zone.
        expect(
          h.transit.stopDeparturesAsked.last.query.to,
          DateTime.utc(2026, 11, 30)
              .subtract(const Duration(seconds: stopUtcOffset))
              .add(serviceDayLength),
        );
        async.elapse(refreshEvery * 3);
        expect(pendingStopDepartures(h.transit), isEmpty);
      });
      fakeAsync((async, h) {
        h.waitAtA(goTrip(utcOffset: null));
        h.until(at(22, 30));
        expect(h.controller.left, isNull);
        answerNoStopDeparturesNow(h.transit, async.flushMicrotasks);
        expect(h.controller.left?.noMoreToday, isTrue);
        // With the stop's time zone unknown: the device's.
        expect(
          h.transit.stopDeparturesAsked.last.query.to,
          DateTime(2026, 11, 30).add(serviceDayLength),
        );
      });
    });

    test(
      'a look ahead that fails says only that it left, not that none run, and '
      'is asked again on each refresh without the face changing meanwhile',
      () {
        fakeAsync((async, h) {
          h.waitAtA();
          h.until(at(22, 30));
          expect(h.controller.left, isNull);
          pendingStopDepartures(h.transit).single.answer
              .completeError(Exception('no timetable'));
          async.flushMicrotasks();
          final unknown = h.controller.left!;
          expect(unknown.at, at(5));
          expect(unknown.nextDeparture, isNull);
          expect(unknown.nextUnknown, isTrue);
          expect(unknown.noMoreToday, isFalse);
          expect(h.controller.bubble, isNull);
          async.elapse(refreshEvery);
          final again = pendingStopDepartures(h.transit).single;
          // Asking again, it still says what it said.
          expect(h.controller.left, unknown);
          // Failing again, still.
          again.answer.completeError(Exception('no timetable'));
          async.flushMicrotasks();
          expect(h.controller.left, unknown);
          async.elapse(refreshEvery);
          final third = pendingStopDepartures(h.transit).single;
          expect(h.controller.left, unknown);
          // An answer of none for the rest of the day: now it says so.
          answerNoStopDeparturesNow(h.transit, async.flushMicrotasks);
          expect(third.answer.isCompleted, isTrue);
          expect(h.controller.left?.noMoreToday, isTrue);
        });
        fakeAsync((async, h) {
          h.waitAtA();
          h.until(at(22, 30));
          expect(h.controller.left, isNull);
          pendingStopDepartures(h.transit).single.answer
              .completeError(Exception('no timetable'));
          async.flushMicrotasks();
          async.elapse(refreshEvery);
          final again = pendingStopDepartures(h.transit).single;
          again.answer.complete(
            stopDepartures([
              stopDeparture('40d', at(29), route: route40, arrives: at(39)),
            ]),
          );
          async.flushMicrotasks();
          expect(h.controller.left?.nextDeparture?.tripId, '40d');
        });
      },
    );

    test('a departure picked takes its place, with Undo back to the one that '
        'left', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(6, 30));
        h.controller.select(0, h.controller.left!.next!);
        expect(h.controller.left, isNull);
        expect(h.chain.rides[0].departureTime, at(13));
        expect(h.chain.rides[1].departureTime, at(30));
        final retimed = h.controller.notices.single as TripRetimed;
        h.controller.undo(retimed);
        expect(h.chain.rides[0].departureTime, at(5));
        expect(h.controller.left?.at, at(5));
      });
    });

    test('from the real-time departure when known', () {
      fakeAsync((async, h) {
        h.start(goTrip(firstRideDelay: 180), from: stopA);
        h.until(at(7));
        expect(h.controller.left, isNull);
        h.until(at(9, 1));
        expect(h.controller.left?.at, at(8));
      });
    });

    test('from real-time data taken while following the trip', () {
      fakeAsync((async, h) {
        h.waitAtA();
        async.elapse(refreshEvery);
        h.answerDepartures('A', departuresFromA(firstRideDelay: 180));
        expect(h.chain.rides[0].departureTime, at(8));
        h.until(at(7));
        expect(h.controller.left, isNull);
        h.until(at(9, 1));
        expect(h.controller.left?.at, at(8));
      });
    });

    test("not while the departure's vehicle is reported at the stop", () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.answerLegs(
          goTrip(vehicle: vehicleAt(stopA, at(6, 20))).journey.rides.first,
        );
        h.until(at(6, 30));
        expect(h.controller.left, isNull);
        expect(h.controller.bubble, const GoMinutes(-2));
      });
    });

    test("not while the departure's vehicle is reported before the stop", () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.answerLegs(
          goTrip(vehicle: vehicleAt(startPoint, at(6, 20))).journey.rides.first,
        );
        h.until(at(6, 30));
        expect(h.controller.left, isNull);
      });
    });

    test("as ever once the vehicle's position at the stop is stale", () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.answerLegs(
          goTrip(vehicle: vehicleAt(stopA, at(4))).journey.rides.first,
        );
        h.until(at(6, 30));
        expect(h.controller.left, isNotNull);
      });
    });

    test('as ever with the vehicle reported past the stop', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.answerLegs(
          goTrip(vehicle: vehicleAt(stopA1, at(6, 20))).journey.rides.first,
        );
        h.until(at(6, 30));
        expect(h.controller.left, isNotNull);
      });
    });

    test('not once riding, nor for the way to the destination', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(7));
        expect(h.controller.left, isNull);
      });
    });
  });

  group('line correction', () {
    test('boarding noticed with another line leaving then: a card, past 30 s, '
        'until the next stop', () {
      fakeAsync((async, h) {
        h.rideFromA();
        final card = h.controller.notices.single as LineCorrection;
        expect(card.ride, 0);
        expect(card.assumed.tripId, '40a');
        expect([for (final l in card.candidates) l.tripId], ['40a', '7a']);
        expect(card.candidates[1].route?.name, '7');
        expect(card.candidates[1].index, 1);
        expect(h.controller.boardedLines, card.candidates);
        h.until(at(5, 40));
        h.send((47.6040, -122.330), speed: 8);
        expect(h.controller.notices, [card]);
        // 22 m before A1: as stops left counts it, passed. 200 m on at 8 m/s, as
        // far as a bus goes in the time.
        async.elapse(const Duration(seconds: 25));
        h.send((47.6058, -122.330), speed: 8);
        expect(h.controller.notices, isEmpty);
        // Still there to change the line from the screen.
        expect(h.controller.boardedLines, hasLength(2));
        // Change line on the ride's row offers them, the card gone.
        final choices = h.controller.lineChoices!;
        expect(choices.assumed.tripId, '40a');
        expect(choices.candidates, h.controller.boardedLines);
      });
    });

    test("I'm on board: no card, but Change line offers the lines that left "
        'then, for the whole ride, re-timed with Undo', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.controller.onBoard();
        expect(h.state, GoState.riding);
        expect(h.controller.notices, isEmpty);
        final choices = h.controller.lineChoices!;
        expect([for (final l in choices.candidates) l.tripId], ['40a', '7a']);
        // Long past the first stop: still offered.
        h.until(at(12));
        expect(h.controller.lineChoices, isNotNull);
        unawaited(h.controller.correctLine(choices.candidates[1]));
        async.flushMicrotasks();
        expect(h.controller.chain!.rides[0].departure?.tripId, '7a');
        final retimed = h.controller.notices.whereType<TripRetimed>().single;
        // The departure assumed is now the 7, the 40 offered in its place.
        expect(h.controller.lineChoices?.assumed.tripId, '7a');
        h.controller.undo(retimed);
        expect(h.controller.chain!.rides[0].departure?.tripId, '40a');
      });
    });

    test('Change line offers nothing before boarding, nor off the ride', () {
      fakeAsync((async, h) {
        h.waitAtA();
        expect(h.controller.lineChoices, isNull);
        h.controller.onBoard();
        expect(h.controller.lineChoices, isNotNull);
        h.controller.gotOff();
        expect(h.controller.lineChoices, isNull);
      });
    });

    test(
      'without fixes, the card leaves as the timetable passes the next stop',
      () {
        fakeAsync((async, h) {
          h.rideFromA();
          // A1 is due at 8:20.
          h.until(at(8, 19));
          expect(h.controller.notices.single, isA<LineCorrection>());
          async.elapse(const Duration(seconds: 1));
          expect(h.controller.notices, isEmpty);
        });
      },
    );

    test("without fixes, the card leaves as the vehicle's position passes the "
        'next stop', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(6));
        h.answerLegs(
          goTrip(vehicle: vehicleAt((47.6040, -122.330), at(6)))
              .journey
              .rides
              .first,
        );
        expect(h.controller.notices.single, isA<LineCorrection>());
        // Looked up again on the next refresh.
        h.until(at(7));
        h.answerLegs(
          goTrip(vehicle: vehicleAt(stopA1, at(7))).journey.rides.first,
        );
        expect(h.controller.notices, isEmpty);
      });
    });

    test('the card goes with getting off', () {
      fakeAsync((async, h) {
        h.start(goTrip(firstRideMinutes: 1), from: stopA);
        h.until(at(5));
        h.board(stopA, fixes: boardedFixes);
        expect(h.controller.notices.single, isA<LineCorrection>());
        h.getOff(stopB);
        expect(h.state, GoState.transferring);
        expect(h.controller.notices, isEmpty);
      });
    });

    test('no card when no other line left then', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.controller.select(0, 3);
        expect(h.chain.rides[0].departureTime, at(21));
        h.until(at(21));
        h.board(stopA);
        expect(h.state, GoState.riding);
        expect(h.controller.notices, isEmpty);
        expect([for (final l in h.controller.boardedLines) l.tripId], ['40c']);
      });
    });

    test('to a departure that goes to the alighting stop: the ride on it, what '
        'follows re-timed', () {
      fakeAsync((async, h) {
        h.rideFromA();
        final card = h.controller.notices.single as LineCorrection;
        unawaited(h.controller.correctLine(card.candidates[1]));
        async.flushMicrotasks();
        expect(h.state, GoState.riding);
        expect(h.chain.rides[0].departure!.tripId, '7a');
        expect(h.chain.rides[0].arrival, at(17));
        expect(h.chain.rides[1].departureTime, at(20));
        expect(h.controller.notices.single, isA<TripRetimed>());
        expect(h.planner.fromRideAsked, isEmpty);
      });
    });

    test('to the one assumed: only the card goes', () {
      fakeAsync((async, h) {
        h.rideFromA();
        final card = h.controller.notices.single as LineCorrection;
        unawaited(h.controller.correctLine(card.assumed));
        async.flushMicrotasks();
        expect(h.chain.rides[0].departure!.tripId, '40a');
        expect(h.controller.notices, isEmpty);
      });
    });

    test('every line from the stop is listed, each saying whether it serves '
        'the alighting stop, and one that does not plans again from that '
        'ride', () {
      fakeAsync((async, h) {
        h.rideFromA();
        final asked = h.transit.stopDeparturesAsked.single;
        // Boarded as the rider was last at A, two seconds after minute 5.
        expect(asked.query.stopId, 'A');
        expect(asked.query.alightStopId, 'B');
        expect(asked.query.from, at(2, 2));
        expect(asked.query.to, at(8, 2));
        asked.answer.complete(
          stopDepartures([
            stopDeparture('40a', at(5), route: route40, arrives: at(15)),
            stopDeparture('44a', at(5, 30), route: route44),
            stopDeparture('8x', at(6, 30), route: route8, arrives: at(14)),
          ]),
        );
        async.flushMicrotasks();
        final card = h.controller.notices.single as LineCorrection;
        expect(
          [for (final l in card.candidates) (l.tripId, l.serves, l.index)],
          [
            ('40a', true, 0),
            ('44a', false, null),
            ('7a', true, 1),
            ('8x', true, null),
          ],
        );

        final the44 = card.candidates[1];
        final again = goTrip(
          fromRide: true,
          firstRideTrip: '44a',
          secondRide: false,
        );
        final boarded = h.controller.boardedAt(0);
        expect(boarded, isNotNull);
        // A minute on, so the time of the plan isn't the time of boarding.
        async.elapse(const Duration(minutes: 1));
        h.planner.answer = again.journey;
        unawaited(h.controller.correctLine(the44));
        async.flushMicrotasks();
        expect(h.controller.replanning, isTrue);
        // Where the 44 goes on from A, to find the next stop it reaches.
        h.answerOnward(onwardFromA(trip: '44a'));
        final ride = h.planner.fromRideAsked.single;
        expect(ride.from.tripId, '44a');
        expect(ride.from.startDate, '20261130');
        expect(ride.from.feed, 'test');
        expect(ride.from.nextStopId, 'A1');
        expect(ride.to, h.trip.destination);
        expect(ride.access, TransitAccess.walking);
        expect(h.chain.journey, same(again.journey));
        // Still on the vehicle boarded then: boarded when they boarded it.
        expect(h.controller.boardedAt(0), boarded);
        // Planned from the ride: Change line offers nothing on its rest.
        expect(h.controller.boardedLines, isEmpty);
        expect(h.controller.lineChoices, isNull);
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 0);
      });
    });
  });

  group('rider changes the trip', () {
    test('choosing another departure re-times what follows', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.controller.select(0, 2);
        expect(h.state, GoState.transferring);
        expect(h.chain.rides[0].departureTime, at(13));
        expect(h.chain.rides[1].departureTime, at(30));
        expect(h.controller.bubble, const GoMinutes(13));
      });
    });

    test('planning again from here follows the new journey as Go does', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.until(at(1));
        h.send(startPoint);
        final again = goTrip();
        h.planner.answer = again.journey;
        unawaited(h.controller.replan());
        expect(h.controller.replanning, isTrue);
        async.flushMicrotasks();
        expect(h.planner.fromHereAsked.single.from, LngLat(-122.330, 47.600));
        expect(h.chain.journey, same(again.journey));
        expect(h.state, GoState.transferring);
        expect(h.controller.replanning, isFalse);
        expect(h.controller.replanError, isNull);
        expect(h.listens, 1);
      });
    });

    test('planning again that fails keeps the trip, and says why', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        final before = h.chain;
        h.send(startPoint);
        h.planner.error = const TransitPlanError('timed_out', 'slow');
        unawaited(h.controller.replan());
        async.flushMicrotasks();
        expect(h.chain, same(before));
        expect(h.controller.replanError, isA<TransitPlanError>());
        expect(h.controller.replanning, isFalse);
      });
    });

    test('planning again with no fresh fix fails', () {
      fakeAsync((async, h) {
        h.start(goTrip());
        unawaited(h.controller.replan());
        async.flushMicrotasks();
        expect(h.planner.fromHereAsked, isEmpty);
        expect(h.controller.replanError, isA<GoReplanFailed>());
      });
    });
  });

  group('manual advances', () {
    test("I'm on board while waiting: riding, as from the boarding dialog", () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.controller.onBoard();
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 0);
        // Said by the rider, so no card asks about the line.
        expect(h.controller.notices, isEmpty);
        expect(h.controller.activity, LocationActivity.transit);
      });
    });

    test("I'm on board on the way to the stop, with no fix to say so", () {
      fakeAsync((async, h) {
        h.start(goTrip());
        expect(h.state, GoState.transferring);
        h.controller.onBoard();
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 0);
      });
    });

    test(
      "I'm on board does nothing riding, or on the way to the destination",
      () {
        fakeAsync((async, h) {
          h.start(goTrip(secondRide: false));
          h.controller.onBoard();
          h.controller.gotOff();
          expect(h.state, GoState.transferring);
          expect(h.controller.ride, isNull);
          h.controller.onBoard();
          expect(h.state, GoState.transferring);
        });
      },
    );

    test('I got off: off at the alighting stop, on to the next ride, its line '
        'not watched', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.controller.gotOff();
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 1);
        // Riding on past B, as if they'd stayed on: not asked, as they said.
        h.until(at(16));
        h.send(stopB);
        for (var i = 1; i <= 6; i++) {
          h.past(stopB, 250.0 + i * 20);
        }
        expect(h.controller.notices.whereType<RodePastPrompt>(), isEmpty);
      });
    });

    test('I got off the last ride: arrived where nothing is left to walk', () {
      fakeAsync((async, h) {
        h.start(goTrip(secondRide: false, egress: false), from: stopA);
        h.until(at(5));
        h.board(stopA);
        h.controller.gotOff();
        expect(h.state, GoState.arrived);
        expect(h.controller.arrivedAt, at(5, 3));
        expect(h.controller.activity, isNull);
        expect(h.listening, isFalse);
      });
    });

    test('I got off does nothing but riding', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.controller.gotOff();
        expect(h.state, GoState.waiting);
      });
    });
  });

  group('re-timed by the rider', () {
    test('choosing another departure says so, with the new arrival', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        final arrival = h.chain.arrival;
        h.controller.select(0, 2);
        final told = h.controller.notices.single as TripRetimed;
        expect(told.ride, 0);
        // The notice says the trip's arrival as it is, here the new departure's.
        expect(h.chain.arrival, isNot(arrival));
        expect(told.previous?.tripId, '40a');
      });
    });

    test('a second choice takes the place of the first notice', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.controller.select(0, 2);
        h.controller.select(0, 3);
        final told = h.controller.notices.single as TripRetimed;
        expect(told.previous?.tripId, '40b');
      });
    });

    test('Undo takes the ride back to the departure it took, and the rest '
        'with it', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.controller.select(0, 2);
        h.controller.undo(h.controller.notices.single as TripRetimed);
        expect(h.controller.notices, isEmpty);
        expect(h.chain.rides[0].departureTime, at(5));
        expect(h.chain.rides[1].departureTime, at(20));
      });
    });

    test('a line correction onto another of the ride\'s departures says so, '
        'and Undo goes back to the one assumed', () {
      fakeAsync((async, h) {
        h.rideFromA();
        final card = h.controller.notices.single as LineCorrection;
        unawaited(h.controller.correctLine(card.candidates[1]));
        async.flushMicrotasks();
        final told = h.controller.notices.single as TripRetimed;
        expect(h.chain.rides[0].departure?.tripId, '7a');
        h.controller.undo(told);
        expect(h.chain.rides[0].departure?.tripId, '40a');
        expect(h.state, GoState.riding);
      });
    });
  });

  group('notices in the line under the bar', () {
    test('stay while the state does', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.controller.select(0, 2);
        h.until(at(2));
        h.send(startPoint);
        expect(h.controller.notices.single, isA<TripRetimed>());
      });
    });

    test('go as the state changes', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.controller.select(0, 2);
        h.until(at(4));
        h.send(stopA);
        expect(h.state, GoState.waiting);
        expect(h.controller.notices, isEmpty);
      });
    });

    test('the approach alert goes on getting off', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.dismissAll();
        h.until(at(12).add(alertWithin));
        expect(h.controller.notices.single, isA<ApproachAlert>());
        h.controller.gotOff();
        expect(h.controller.notices, isEmpty);
      });
    });

    test('dismissed, gone at once', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.controller.select(0, 2);
        h.dismissAll();
        expect(h.controller.notices, isEmpty);
      });
    });
  });

  group('the trip followed', () {
    test("Trip details' chain is followed without its time", () {
      fakeAsync((async, h) {
        final trip = goTrip();
        h.trip = trip;
        // Made by a clock past the first departure, as Trip details may be.
        h.controller.start(
          ConnectionChain(trip.journey, now: at(30)),
          destination: trip.destination,
          access: TransitAccess.walking,
        );
        expect(h.chain.now, isNull);
        expect(h.chain.rides[0].departureTime, at(5));
      });
    });

    test(
      'follows the journey it started with, re-timed or not, and no other',
      () {
        fakeAsync((async, h) {
          final trip = goTrip();
          h.start(trip, from: startPoint);
          expect(h.controller.follows(trip.journey), isTrue);
          h.controller.select(0, 2);
          expect(h.controller.follows(trip.journey), isTrue);
          expect(
            h.controller.follows(goTrip(firstRideTrip: '40z').journey),
            isFalse,
          );
        });
      },
    );

    test('when it started and arrived, and the names of its ends', () {
      fakeAsync((async, h) {
        final trip = goTrip(secondRide: false, egress: false);
        h.trip = trip;
        h.until(at(1));
        h.controller.start(
          ConnectionChain(trip.journey),
          destination: trip.destination,
          access: TransitAccess.walking,
          startName: 'Maple Court',
          destinationName: 'Linden Books',
        );
        expect(h.controller.startedAt, at(1));
        expect(h.controller.startName, 'Maple Court');
        expect(h.controller.destinationName, 'Linden Books');
        expect(h.controller.arrivedAt, isNull);
      });
    });
  });

  group('got off, and riding past', () {
    test('stopped at a light 40 m before the stop for 60 s: still riding', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(14));
        for (var i = 0; i < 60; i++) {
          h.getOff(stopB, meters: 40);
          h.async.flushMicrotasks();
        }
        expect(h.state, GoState.riding);
      });
    });

    test('30 m before the stop along the line: got off', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(15));
        h.getOff(stopB, meters: 29);
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 1);
      });
    });

    test('off the line by the stop: not got off', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(15));
        // Two blocks west of B.
        h.send((stopB.$1, stopB.$2 - 0.003));
        expect(h.state, GoState.riding);
      });
    });

    /// Rides the 40 from A, is taken to get off at B, and carries on past it, the 40
    /// going on north past B.
    void rideOnPast(Harness h, {GoTrip? trip}) {
      if (trip == null) {
        h.rideFromA();
      } else {
        h.start(trip, from: stopA);
        h.until(at(5));
        h.board(stopA);
      }
      h.answerOnward(onwardFromA());
      h.until(at(15));
      h.dismissAll();
      h.getOff(stopB);
      h.past(stopB, 0);
      h.past(stopB, 220);
      h.past(stopB, 280);
      expect(h.controller.notices.whereType<RodePastPrompt>(), isEmpty);
      h.past(stopB, 340);
    }

    test('carried on past the stop after got off: asked once, nothing else '
        'changes', () {
      fakeAsync((async, h) {
        rideOnPast(h);
        final prompt = h.controller.notices.single as RodePastPrompt;
        expect(prompt.ride, 0);
        expect(prompt.stop.id, 'B');
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 1);
        expect(h.planner.fromHereAsked, isEmpty);
        expect(h.planner.fromRideAsked, isEmpty);
        // Unanswered, it isn't asked again.
        for (var m = 400.0; m < 800; m += 60) {
          h.past(stopB, m);
        }
        expect(h.controller.notices, [prompt]);
      });
    });

    test('still on: riding that ride again, planned again from it', () {
      fakeAsync((async, h) {
        rideOnPast(h);
        final again = goTrip(access: false, secondRide: false);
        h.planner.answer = again.journey;
        final prompt = h.controller.notices.single as RodePastPrompt;
        final answered = h.controller.stillOn(prompt);
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 0);
        expect(h.controller.replanning, isTrue);
        unawaited(answered);
        async.flushMicrotasks();
        final asked = h.planner.fromRideAsked.single;
        expect(asked.from.tripId, '40a');
        // 340 m past B: the next stop the 40 reaches is B1, looked up as it was
        // boarded.
        expect(asked.from.nextStopId, 'B1');
        expect(asked.from.nextStopArrival, at(18, 20));
        expect(h.planner.fromHereAsked, isEmpty);
        expect(h.chain.journey, same(again.journey));
        expect(h.state, GoState.riding);
        expect(h.controller.notices, isEmpty);
      });
    });

    test('still on, planning again failing: riding on, until off the line', () {
      fakeAsync((async, h) {
        rideOnPast(h);
        h.planner.error = const TransitPlanError('timed_out', 'slow');
        final before = h.chain;
        unawaited(
          h.controller.stillOn(h.controller.notices.single as RodePastPrompt),
        );
        async.flushMicrotasks();
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 0);
        expect(h.controller.replanError, isA<TransitPlanError>());
        // The same choices, the ride after no longer held.
        expect(h.chain.choosesAs(before), isTrue);
        // Past the stop it has no got-off rule, nor asks again.
        h.past(stopB, 600);
        h.past(stopB, 700);
        expect(h.state, GoState.riding);
        expect(h.controller.notices, isEmpty);
        // Off the line: got off after all, the journey going on as it was.
        h.second();
        h.send((stopB.$1 + 0.007, stopB.$2 + 0.003), speed: 1);
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 1);
      });
    });

    test('still on while another plan is coming: that one is dropped', () {
      fakeAsync((async, h) {
        rideOnPast(h);
        h.planner.fromHereReply = Completer();
        h.planner.fromRideReply = Completer();
        unawaited(h.controller.replan());
        async.flushMicrotasks();
        expect(h.planner.fromHereAsked, hasLength(1));
        unawaited(
          h.controller.stillOn(h.controller.notices.single as RodePastPrompt),
        );
        async.flushMicrotasks();
        expect(h.planner.fromRideAsked, hasLength(1));
        final before = h.chain;

        h.planner.fromHereReply!.complete(goTrip().journey);
        async.flushMicrotasks();
        expect(h.chain, same(before));
        expect(h.state, GoState.riding);
        expect(h.controller.replanning, isTrue);

        final again = goTrip(access: false, secondRide: false);
        h.planner.fromRideReply!.complete(again.journey);
        async.flushMicrotasks();
        expect(h.chain.journey, same(again.journey));
        expect(h.state, GoState.riding);
        expect(h.controller.replanning, isFalse);
      });
    });

    test('dismissed: the rider got off, and the line is no longer watched', () {
      fakeAsync((async, h) {
        rideOnPast(h);
        h.controller.dismiss(h.controller.notices.single);
        for (var m = 400.0; m < 800; m += 60) {
          h.past(stopB, m);
        }
        expect(h.controller.notices, isEmpty);
        expect(h.state, GoState.transferring);
        expect(h.planner.fromRideAsked, isEmpty);
      });
    });

    test('unanswered while arrived: the arrived timer still ends the trip', () {
      fakeAsync((async, h) {
        rideOnPast(h, trip: goTrip(secondRide: false, egress: false));
        expect(h.controller.notices.single, isA<RodePastPrompt>());
        expect(h.state, GoState.arrived);
        async.elapse(arrivedTimeout);
        expect(h.state, GoState.idle);
      });
    });

    test('leaving the line withdraws the question, and ends the watch', () {
      fakeAsync((async, h) {
        rideOnPast(h);
        expect(h.controller.notices.single, isA<RodePastPrompt>());
        h.second();
        h.send((stopB.$1 + 0.004, stopB.$2 + 0.003), speed: 10);
        expect(h.controller.notices, isEmpty);
      });
    });

    test('leaving the line ends the watch before anything is asked', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(15));
        h.dismissAll();
        h.getOff(stopB);
        // A block east, at C.
        h.second();
        h.send(stopC);
        for (var m = 220.0; m < 600; m += 60) {
          h.past(stopB, m);
        }
        expect(h.controller.notices, isEmpty);
      });
    });

    test('walking on along the line after getting off asks nothing', () {
      fakeAsync((async, h) {
        h.start(goTrip(secondRide: false), from: stopA);
        h.until(at(5));
        h.board(stopA);
        h.until(at(15));
        h.dismissAll();
        h.getOff(stopB);
        for (var m = 0.0; m < 500; m += 1.4) {
          h.past(stopB, m, speed: 1.4);
        }
        expect(h.controller.notices, isEmpty);
        expect(h.state, GoState.transferring);
      });
    });

    test('past a stop where the route turns: watched round the turn, once the '
        'trip on past it is looked up', () {
      fakeAsync((async, h) {
        h.start(goTrip(secondRide: false), from: stopA);
        h.until(at(5));
        h.board(stopA);
        final onward = h.pendingRides(onward: true).single.query;
        expect(onward.boardStopId, 'A');
        expect(onward.tripId, '40a');
        h.answerOnward(onwardFromA(turnWest: true));
        h.until(at(15));
        h.dismissAll();
        h.getOff(stopB);
        expect(h.state, GoState.transferring);
        // On west along the street, as the 40 turns.
        for (final m in [0.0, 220.0, 280.0, 340.0]) {
          h.second();
          h.send(east(stopB, -m), speed: 10);
        }
        final prompt = h.controller.notices.single as RodePastPrompt;
        expect(prompt.stop.id, 'B');
      });
    });

    test(
      'past a stop before the trip on past it is looked up: the line carried '
      'on straight past its end',
      () {
        /// Rides the 40 to B, its trip on past B still being looked up, and carries
        /// on [heading] from B.
        void rideOn(Harness h, Point Function(double meters) heading) {
          h.start(goTrip(secondRide: false), from: stopA);
          h.until(at(5));
          h.board(stopA);
          h.until(at(15));
          h.dismissAll();
          h.getOff(stopB);
          for (final m in [0.0, 220.0, 280.0, 340.0]) {
            h.second();
            h.send(heading(m), speed: 10);
          }
          expect(h.pendingRides(onward: true), hasLength(1));
        }

        // North, straight on from the 40's last segment: riding past.
        fakeAsync((async, h) {
          rideOn(h, (m) => (stopB.$1 + m / metersPerDegree, stopB.$2));
          expect(h.controller.notices.single, isA<RodePastPrompt>());
        });
        // West, as the 40 turns: off the line, so not asked.
        fakeAsync((async, h) {
          rideOn(h, (m) => east(stopB, -m));
          expect(h.controller.notices, isEmpty);
        });
      },
    );

    test('boarding the next ride ends the watch', () {
      fakeAsync((async, h) {
        h.start(goTrip(transfer: false), from: stopA);
        h.until(at(5));
        h.board(stopA);
        h.until(at(15));
        h.dismissAll();
        h.getOff(stopB);
        expect(h.state, GoState.waiting);
        h.until(at(20));
        // The 8 heads on north along the 40's line.
        h.board(stopB);
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 1);
        for (var m = 220.0; m < 600; m += 60) {
          h.past(stopB, m);
        }
        expect(h.controller.notices.whereType<RodePastPrompt>(), isEmpty);
      });
    });
  });

  group('approach alert', () {
    test('once per ride, 3 min before the alighting stop', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.controller.dismiss(h.controller.notices.single);
        h.until(at(12).subtract(const Duration(seconds: 1)));
        expect(h.controller.notices, isEmpty);
        // Within two checks of the estimates of when it's due.
        async.elapse(alertWithin);
        final alert = h.controller.notices.single as ApproachAlert;
        expect(alert.ride, 0);
        expect(alert.stop.name, 'B');
        expect(h.controller.chain!.rides[0].arrival, at(15));

        h.controller.dismiss(alert);
        // Real-time data moving the arrival doesn't bring a second.
        h.answerLegs(goTrip(firstRideDelay: 60).journey.rides.first);
        async.elapse(const Duration(minutes: 2));
        expect(h.controller.notices, isEmpty);
      });
    });

    test('later when real-time data delays the arrival', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.controller.dismiss(h.controller.notices.single);
        h.answerLegs(goTrip(firstRideDelay: 120).journey.rides.first);
        h.until(at(13, 59));
        expect(h.controller.notices, isEmpty);
        // Within two checks of the estimates of when it's due.
        async.elapse(alertWithin);
        expect(h.controller.notices.single, isA<ApproachAlert>());
      });
    });

    test('timed from the departure boarded, as the boarding rule picks it', () {
      fakeAsync((async, h) {
        h.waitAtA();
        // Still at A as the 40 at 13 comes, the one at 5 long gone.
        h.until(at(13));
        h.board(stopA);
        expect(h.state, GoState.riding);
        expect(h.controller.chain!.rides[0].departureTime, at(13));
        h.dismissAll();
        h.until(at(20).subtract(const Duration(seconds: 1)));
        expect(h.controller.notices.whereType<ApproachAlert>(), isEmpty);
        // Within two checks of the estimates of when it's due.
        async.elapse(alertWithin);
        expect(h.controller.notices.single, isA<ApproachAlert>());
        expect(h.controller.chain!.rides[0].arrival, at(23));
      });
    });

    test('on a ride boarded through the auto-start dialog', () {
      fakeAsync((async, h) {
        h.until(at(5, 10));
        h.start(goTrip(), from: stopA, boarded: 0);
        expect(h.state, GoState.riding);
        h.until(at(12).subtract(const Duration(seconds: 1)));
        expect(h.controller.notices, isEmpty);
        // Within two checks of the estimates of when it's due.
        async.elapse(alertWithin);
        expect(h.controller.notices.single, isA<ApproachAlert>());
        h.until(at(14));
        expect(h.controller.notices.whereType<ApproachAlert>(), hasLength(1));
      });
    });

    test('a reason that holds only for a moment brings none', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.dismissAll();
        // Long without a fix, one past A2 starts the ride's progress there: the next
        // stop is B.
        h.until(at(9));
        h.send((stopA2.$1 + 0.0005, stopA2.$2), speed: 9);
        expect(h.controller.stopsLeft, 1);
        // Two seconds on, two fixes that agree put the rider back at A1, where they
        // are.
        h.second();
        h.send(stopA1, speed: 9);
        h.second();
        h.send((stopA1.$1 + 0.0001, stopA1.$2), speed: 9);
        expect(h.controller.stopsLeft, 2);
        h.until(at(9, 30));
        expect(h.controller.notices, isEmpty);
      });
    });

    test('past the stop before the alighting stop, by where the rider is: the '
        'alert, however far the time says the stop is', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.dismissAll();
        // At 9, already past A2 on the way to B, as on a run ahead of the one go
        // mode takes the rider to be on.
        h.until(at(9));
        h.send((stopA2.$1 + 0.0005, stopA2.$2), speed: 9);
        h.second();
        h.send((stopA2.$1 + 0.0006, stopA2.$2), speed: 9);
        expect(h.controller.stopsLeft, 1);
        async.elapse(alertWithin);
        expect(h.controller.notices.whereType<ApproachAlert>(), hasLength(1));
      });
    });

    test('none on a ride shorter than 3 min', () {
      fakeAsync((async, h) {
        h.start(goTrip(firstRideMinutes: 2), from: stopA);
        h.until(at(5));
        h.board(stopA);
        expect(h.state, GoState.riding);
        h.controller.dismiss(h.controller.notices.single);
        async.elapse(const Duration(minutes: 3));
        expect(h.controller.notices, isEmpty);
      });
    });
  });

  group('estimates', () {
    // The 40 leaves A at minute 5 and reaches A1 at 8:20 and B at 15, as timetabled;
    // the walk from B to C is 3 min, and the 8 leaves C at 20, 30 and 40.

    test("the chain: a ride's estimate stands only for the run it's of, and "
        'the rides after are judged from it', () {
      final chain = ConnectionChain(goTrip().journey).untimed;
      final forty = chain.rides[0].run;
      expect(forty?.tripId, '40a');
      final late = chain.estimating(
        TripEstimates(
          arrivals: {0: (at: at(19), source: TimeSource.measured, run: forty)},
        ),
      );
      expect(late.rides[0].arrival, at(19));
      expect(late.rides[1].ready, at(22));
      expect(late.rides[1].departure?.tripId, '8b');
      final other = chain.estimating(
        TripEstimates(
          arrivals: {
            0: (
              at: at(19),
              source: TimeSource.measured,
              run: (tripId: '7a', startDate: '20261130'),
            ),
          },
        ),
      );
      expect(other.rides[0].estimate, isNull);
      expect(other.rides[0].arrival, at(15));
      expect(other.rides[1].departure?.tripId, '8a');
    });

    test('riding: the arrival from where the rider is, as late as they are '
        'behind the timetable there', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(10));
        h.send(stopA1);
        final ride = h.chain.rides[0];
        // 1:40 behind at A1, so 1:40 late at B.
        expect(ride.arrival, at(16, 40));
        expect(ride.arrivalSource, TimeSource.measured);
        expect(ride.listedArrival, at(15));
        expect(
          h.controller.measuredDelay,
          const Duration(minutes: 1, seconds: 40),
        );
      });
    });

    test('riding ahead of the timetable: early too, by the time the timetable '
        'has left from there, whichever run it is', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(7));
        h.send(stopA1);
        // At A1 at 7, 6:40 from B as timetabled.
        expect(h.chain.rides[0].arrival, at(13, 40));
        expect(h.chain.rides[0].arrivalSource, TimeSource.measured);
        expect(
          h.controller.measuredDelay,
          const Duration(minutes: -1, seconds: -20),
        );
      });
    });

    test('on board at the boarding stop ahead of its time: on time, not early, '
        'until it leaves', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(4, 30));
        h.controller.onBoard();
        expect(h.state, GoState.riding);
        h.send(stopA);
        expect(h.controller.measuredDelay, Duration.zero);
        expect(h.chain.rides[0].arrival, at(15));
      });
    });

    test('so late it may be the next run of the line: the stops ahead timed by it, '
        'how late not told', () {
      fakeAsync((async, h) {
        h.rideFromA();
        // At A1 at 14, timetabled at 8:20: 5:40 behind, more than half the 8 min to
        // the next 40, at 13.
        h.until(at(14));
        h.send(stopA1);
        expect(
          h.controller.measuredDelay,
          const Duration(minutes: 5, seconds: 40),
        );
        expect(h.controller.measuredLateness, isNull);
      });
    });

    test('the delay is the alighting estimate\'s, as go mode last made it', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(10));
        h.send(stopA1);
        // The fix stays fresh 10 s, and the estimate moves with the clock.
        for (var i = 0; i < 4; i++) {
          async.elapse(const Duration(seconds: 2));
          expect(h.chain.rides[0].arrivalSource, TimeSource.measured);
          expect(
            h.controller.measuredDelay,
            h.chain.rides[0].arrival!.difference(at(15)),
          );
          expect(h.controller.measuredLateness, h.controller.measuredDelay);
        }
      });
    });

    test('standing still with no fixes: later as time passes', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(10));
        h.send(stopA1);
        expect(h.chain.rides[0].arrival, at(16, 40));
        // The fix stays fresh 10 s; 5 s on, the estimate has moved with the clock.
        async.elapse(const Duration(seconds: 5));
        expect(h.chain.rides[0].arrival, at(16, 45));
      });
    });

    test('a ride running late as the rider sees it makes a later connection, '
        'and the trip arrives by it', () {
      fakeAsync((async, h) {
        h.rideFromA();
        expect(h.chain.rides[1].departure?.tripId, '8a');
        h.until(at(12));
        h.send(stopA1);
        final rides = h.chain.rides;
        // 3:40 behind: at B at 18:40, at C at 21:40, after the 8 at 20.
        expect(rides[0].arrival, at(18, 40));
        expect(rides[1].ready, at(21, 40));
        expect(rides[1].departure?.tripId, '8b');
        // The 8 at 30 reaches D at 38; the walk on is 3 min.
        expect(h.chain.arrival, at(41));
        expect(h.chain.legTimes!.last.end, h.chain.arrival);
      });
    });

    test('the last walk: arriving when the walk left is done', () {
      fakeAsync((async, h) {
        h.start(goTrip(secondRide: false, egressPath: true), from: startPoint);
        h.until(at(4));
        h.send(stopA);
        h.until(at(5));
        h.board(stopA);
        h.until(at(15));
        h.getOff(stopB);
        expect(h.state, GoState.transferring);
        // Halfway to the destination a minute later.
        h.until(at(16, 1));
        final to = h.trip.destination;
        h.send(((stopB.$1 + to.lat) / 2, (stopB.$2 + to.lon) / 2), speed: 1.4);
        final arrival = h.chain.arrival!;
        expect(
          arrival.difference(at(16, 1)).inSeconds,
          closeTo(90, 5),
          reason: 'half the 3 min walk left',
        );
        expect(h.chain.legTimes!.last.end, arrival);
      });
    });

    test('a change of line re-times the trip down to the last walk, '
        "the line before's estimate dropped", () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.dismissAll();
        h.until(at(10));
        h.send(stopA1);
        expect(h.chain.rides[0].arrival, at(16, 40));
        final choices = h.controller.lineChoices!;
        final seven = choices.candidates.firstWhere((l) => l.tripId == '7a');
        unawaited(h.controller.correctLine(seven));
        async.flushMicrotasks();
        final rides = h.chain.rides;
        expect(rides[0].departure?.tripId, '7a');
        // The 7 as listed, until it's estimated: from A at 6, at B at 17.
        expect(rides[0].estimate, isNull);
        expect(rides[0].arrival, at(17));
        expect(rides[1].ready, at(20));
        expect(rides[1].departure?.tripId, '8a');
        expect(h.chain.arrival, at(31));
        expect(h.chain.legTimes!.last.end, h.chain.arrival);
      });
    });
  });

  group('stops left', () {
    test('from progress along the line, in the bubble', () {
      fakeAsync((async, h) {
        h.rideFromA();
        // A1, A2 and B.
        expect(h.controller.stopsLeft, 3);
        h.until(at(8));
        h.send((47.6058, -122.330), speed: 0);
        // At A1.
        expect(h.controller.stopsLeft, 2);
        expect(h.controller.bubble, const GoStops(2));
        // 690 m on at 9 m/s, as far as a bus goes in the time.
        async.elapse(const Duration(seconds: 77));
        h.send((47.6120, -122.330), speed: 9);
        expect(h.controller.stopsLeft, 1);
      });
    });

    test(
      'a stray fix far down the line changes nothing; two that agree move it '
      'there',
      () {
        fakeAsync((async, h) {
          h.rideFromA();
          h.until(at(8));
          h.send((47.6058, -122.330), speed: 0);
          expect(h.controller.stopsLeft, 2);
          // 690 m on a second later: faster than a bus goes.
          h.second();
          h.send((47.6120, -122.330), speed: 9);
          expect(h.controller.stopsLeft, 2);
          // A second fix there, as far on as a bus goes in the second: it was right.
          h.second();
          h.send((47.6121, -122.330), speed: 9);
          expect(h.controller.stopsLeft, 1);
        });
      },
    );

    test("without fresh fixes, from the vehicle's real-time position", () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(12));
        h.answerLegs(
          goTrip(vehicle: vehicleAt((47.611, -122.330), at(11, 50)))
              .journey
              .rides
              .first,
        );
        expect(h.controller.stopsLeft, 1);
      });
    });

    test(
      'without fresh fixes or a vehicle seen lately, from the timetable',
      () {
        fakeAsync((async, h) {
          h.rideFromA();
          h.answerLegs(
            goTrip(vehicle: vehicleAt((47.611, -122.330), at(5)))
                .journey
                .rides
                .first,
          );
          // A1 at 8:20 passed; A2 at 11:40 and B at 15 to come.
          h.until(at(9));
          expect(h.controller.stopsLeft, 2);
          h.until(at(12));
          expect(h.controller.stopsLeft, 1);
        });
      },
    );

    test('none while not riding', () {
      fakeAsync((async, h) {
        h.waitAtA();
        expect(h.controller.stopsLeft, isNull);
      });
    });
  });

  group('signals', () {
    test("a leg's line is told apart by its shape, not its ends or length", () {
      // Two copies of one leg, as each refresh brings, are the same line.
      expect(onwardFromA().shapeIdentity, onwardFromA().shapeIdentity);
      // The same trip turning another way past B is another.
      expect(
        onwardFromA(turnWest: true).shapeIdentity,
        isNot(onwardFromA().shapeIdentity),
      );
    });

    test('a line out and back has its stops on the way back on the way back, '
        'and counts them left', () {
      final leg = outAndBack();
      final along = stopsAlong(leg)!;
      final turn = along[1];
      expect(along[0], closeTo(0, 1));
      expect(along[2], closeTo(2 * turn, 1));
      // Halfway back from B, A3 still to come.
      expect(stopsLeftAlong(leg, 1.5 * turn), 1);
      // Past B on the way back, the nearest point is the way back's.
      final halfway = progressAlong(
        leg.shape,
        (stopA.$1 + stopB.$1) / 2,
        stopA.$2,
        from: turn,
      )!;
      expect(halfway.along, closeTo(1.5 * turn, 1));
      expect(halfway.off, closeTo(0, 1));
    });
  });

  group('bubble', () {
    test('waiting: min until the vehicle comes, as real-time data has it', () {
      fakeAsync((async, h) {
        h.start(goTrip(firstRideDelay: 120), from: stopA);
        h.until(at(2, 30));
        expect(h.controller.bubble, const GoMinutes(4));
      });
    });

    test('idle: nothing', () {
      fakeAsync((async, h) {
        expect(h.controller.bubble, isNull);
      });
    });
  });

  group('fixes', () {
    test('walking to the stop, transit waiting and riding, walking again off '
        'the ride, and none once ended', () {
      fakeAsync((async, h) {
        final (walk, transit) = (
          LocationActivity.walking,
          LocationActivity.transit,
        );
        h.start(goTrip(), from: startPoint);
        expect(h.controller.activity, walk);
        expect(h.source.activities, [walk]);
        h.until(at(4));
        h.send(stopA);
        expect(h.state, GoState.waiting);
        expect(h.controller.activity, transit);
        expect(h.source.activities, [walk, transit]);
        h.until(at(5));
        h.board(stopA);
        expect(h.state, GoState.riding);
        // Riding takes the fixes waiting did.
        expect(h.source.activities, [walk, transit]);
        h.until(at(15));
        h.getOff(stopB, meters: 29);
        expect(h.state, GoState.transferring);
        expect(h.source.activities, [walk, transit, walk]);
        unawaited(h.controller.end());
        async.flushMicrotasks();
        expect(h.controller.activity, isNull);
        expect(h.listening, isFalse);
      });
    });

    test('cycling on a journey that cycles to its stops', () {
      fakeAsync((async, h) {
        h.start(goTrip(streetMode: 'cycling'), from: startPoint);
        expect(h.source.activities, [LocationActivity.cycling]);
      });
    });

    test('walking by wheelchair, and with no street leg to the stop', () {
      fakeAsync((async, h) {
        h.start(goTrip(streetMode: 'wheelchair'), from: startPoint);
        expect(h.controller.activity, LocationActivity.walking);
        unawaited(h.controller.end());
        h.start(goTrip(access: false), from: startPoint);
        expect(h.controller.leg, isNull);
        expect(h.controller.activity, LocationActivity.walking);
      });
    });

    test('walking once arrived off the last ride', () {
      fakeAsync((async, h) {
        h.start(goTrip(secondRide: false, egress: false), from: stopA);
        h.until(at(5));
        h.board(stopA);
        h.until(at(15));
        h.getOff(stopB, meters: 29);
        expect(h.state, GoState.arrived);
        expect(h.controller.activity, LocationActivity.walking);
      });
    });

    test('taken again for a new activity, the trip is kept, and each fix '
        'counts once', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.controller.select(0, 2);
        h.until(at(12));
        h.send(stopA);
        expect(h.state, GoState.waiting);
        expect(h.controller.activity, LocationActivity.transit);
        expect(h.chain.rides[0].departureTime, at(13));
        // Boarded on the fixes since, each counted once.
        h.until(at(13));
        h.board(stopA, fixes: 2);
        expect(h.state, GoState.waiting);
        h.past(stopA, 0.0001 * 9 * metersPerDegree);
        expect(h.state, GoState.riding);
      });
    });
  });

  group('live data', () {
    test('a refresh takes the departures looked up without the clock missing '
        'any', () {
      fakeAsync((async, h) {
        h.waitAtA();
        async.elapse(refreshEvery);
        final asked = h.transit.departuresAsked.where(
          (q) => !q.aborted && !q.answer.isCompleted,
        );
        expect([for (final q in asked) q.query.boardStopId], ['A', 'C']);
        // Past when the 40 was to leave, by the plan and by the newer list; no fix
        // says the rider missed it, so it's still the one taken.
        h.until(at(6, 30));
        final newer = departuresFromA();
        h.answerDepartures('A', newer);
        final ride = h.chain.rides[0];
        expect(h.chain.now, isNull);
        expect(ride.departures, hasLength(newer.length));
        expect(ride.departure!.tripId, '40a');
        expect(ride.departureTime, at(5));
        expect(h.state, GoState.waiting);
        expect(h.controller.notices, isEmpty);
      });
    });

    test('a refresh looks up the rides ahead and never plans', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.answerOnward(onwardFromA());
        final askedBefore = h.transit.departuresAsked.length;
        for (var i = 0; i < 4; i++) {
          async.elapse(refreshEvery);
          // The ride being ridden has its leg looked up, not its departures.
          expect(
            [for (final q in h.pendingRides()) q.query.tripId],
            ['40a', '8a'],
          );
          h.answerLegs(goTrip(firstRideDelay: 60).journey.rides.first);
          h.answerDepartures('C', h.chain.rides[1].ride.departures);
        }
        expect(
          h.transit.departuresAsked
              .skip(askedBefore)
              .map((q) => q.query.boardStopId),
          everyElement('C'),
        );
        expect(h.planner.fromHereAsked, isEmpty);
        expect(h.planner.fromRideAsked, isEmpty);
        expect(h.transit.asked, isEmpty);
        expect(h.transit.ridePlansAsked, isEmpty);
        expect(h.controller.replanning, isFalse);
        expect(h.state, GoState.riding);
      });
    });

    test('held, what would change the itinerary waits for the last release; '
        'what fixes do does not', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        final release = h.controller.hold();
        final another = h.controller.hold();
        async.elapse(refreshEvery);
        final before = h.chain;
        h.answerDepartures('A', departuresFromA(firstRideDelay: 180));
        h.answerLegs(goTrip(firstRideDelay: 180).journey.rides.first);
        expect(h.chain, same(before));
        expect(h.controller.fetched, everyElement(isNull));

        // Fixes still move the trip on.
        h.until(at(4));
        h.send(stopA);
        expect(h.state, GoState.waiting);

        // A journey planned again waits too.
        final again = goTrip(access: false);
        h.planner.answer = again.journey;
        unawaited(h.controller.replan());
        async.flushMicrotasks();
        expect(h.planner.fromHereAsked, hasLength(1));
        expect(h.chain, same(before));
        expect(h.controller.replanning, isTrue);

        release();
        release();
        expect(h.chain, same(before));
        another();
        expect(h.chain.journey, same(again.journey));
        expect(h.controller.replanning, isFalse);
        // What was looked up was of the journey before.
        expect(h.chain.rides[0].departureTime, at(5));

        // Held again, then released: the newest looked up is taken.
        final third = h.controller.hold();
        async.elapse(refreshEvery);
        h.answerDepartures('A', departuresFromA(firstRideDelay: 60));
        expect(h.chain.rides[0].departureTime, at(5));
        third();
        expect(h.chain.rides[0].departureTime, at(6));
      });
    });

    test('a journey planned from a ride, starting with the rest of it, is '
        'followed riding it', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.transit.stopDeparturesAsked.single.answer.complete(
          stopDepartures([stopDeparture('44a', at(5), route: route44)]),
        );
        async.flushMicrotasks();
        final card = h.controller.notices.single as LineCorrection;
        // On the 44, which doesn't stop at B, but runs by it as the 40 does.
        final again = goTrip(fromRide: true, firstRideTrip: '44a');
        expect(again.journey.legs.first, isA<TransitLeg>());
        h.planner.answer = again.journey;
        unawaited(h.controller.correctLine(card.candidates[1]));
        async.flushMicrotasks();
        h.answerOnward(onwardFromA(trip: '44a'));
        expect(h.chain.journey, same(again.journey));
        expect(h.state, GoState.riding);
        expect(h.controller.ride, 0);
        expect(h.controller.leg, 0);
        expect(h.controller.activity, LocationActivity.transit);
        // Its stops from A, by the rider's progress along it.
        h.until(at(5, 10));
        h.send((stopA.$1 + 0.0004, stopA.$2), speed: 8);
        expect(h.controller.stopsLeft, 3);
        expect(h.controller.bubble, const GoStops(3));
        // Got off at B as from any ride, on to the next.
        h.until(at(15));
        h.getOff(stopB);
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 1);
        expect(h.controller.leg, 1);
      });
    });
  });

  group('tight connection', () {
    /// Off the 40 at B at minute 15, on the way to C for the 8, whose departures the
    /// next refresh lists with the 8 at minute 20 [firstDelay] seconds late.
    void toC(Harness h, {int firstDelay = -150}) {
      h.rideFromA();
      h.until(at(15));
      h.dismissAll();
      h.getOff(stopB);
      expect(h.state, GoState.transferring);
      expect(h.controller.ride, 1);
      h.dismissAll();
      h.async.elapse(refreshEvery);
      h.answerDepartures('C', departuresFromC(firstDelay: firstDelay));
    }

    test('real-time data leaving the rider no time to get there re-times '
        'nothing, and says so once', () {
      fakeAsync((async, h) {
        toC(h);
        final ride = h.chain.rides[1];
        // 17:30, before the rider can be at C at 18:00 off the 40.
        expect(ride.departure!.tripId, '8a');
        expect(ride.departureTime, at(17, 30));
        expect(ride.tight, isTrue);
        final notice = h.controller.notices.single as TightConnection;
        expect(notice.ride, 1);
        expect(notice.departure.tripId, '8a');
        expect(notice.route?.shortName, '8');
        expect(ride.departures[notice.nextOption!].tripId, '8b');
        expect(h.planner.fromHereAsked, isEmpty);
        // Dismissed, and the data the same on the next refresh: not posted again.
        h.controller.dismiss(notice);
        async.elapse(refreshEvery);
        h.answerDepartures('C', departuresFromC(firstDelay: -150));
        expect(h.controller.notices, isEmpty);
        expect(h.chain.rides[1].departure!.tripId, '8a');
      });
    });

    test('withdrawn when the prediction recovers', () {
      fakeAsync((async, h) {
        toC(h);
        expect(h.controller.notices.single, isA<TightConnection>());
        async.elapse(refreshEvery);
        h.answerDepartures('C', departuresFromC());
        expect(h.chain.rides[1].tight, isFalse);
        expect(h.controller.notices, isEmpty);
      });
    });

    test('switching takes the next option, and withdraws it', () {
      fakeAsync((async, h) {
        toC(h);
        final notice = h.controller.notices.single as TightConnection;
        h.controller.select(1, notice.nextOption!);
        expect(h.chain.rides[1].departure!.tripId, '8b');
        expect(h.chain.rides[1].departureTime, at(30));
        expect(h.controller.notices.single, isA<TripRetimed>());
      });
    });

    test('once the rider is at the stop, the clock says whether it left', () {
      fakeAsync((async, h) {
        toC(h);
        expect(h.controller.notices.single, isA<TightConnection>());
        h.until(at(16));
        h.send(stopC);
        expect(h.state, GoState.waiting);
        expect(h.controller.notices, isEmpty);
        // Still at the stop a full minute after the 8 was to leave.
        h.until(at(18, 30));
        h.send(stopC);
        expect(h.controller.notices, isEmpty);
        final left = h.controller.left!;
        expect(left.ride, 1);
        expect(left.at, at(17, 30));
        expect(h.chain.rides[1].departures[left.next!].tripId, '8b');
      });
    });
  });

  group('waiting to leave', () {
    /// [goTrip] ten minutes on: the walk to A from minute 10, the 40 at 15.
    GoTrip later() => goTrip(startMinute: 10);

    /// When to leave for the 40 at minute 15 of [later], three minutes' walk from A:
    /// (3 + 2) / 0.85 min before it.
    final leave = at(15).subtract(const Duration(microseconds: 352941176));

    test('the time to leave: the walk and 2 min, over 85% of the time until the '
        'vehicle', () {
      final departure = at(20);
      final leaving = leaveTime(departure, walk: const Duration(minutes: 6));
      // A 6 min walk: 9.4 min before.
      expect(departure.difference(leaving).inSeconds, 564);
      expect(departure.difference(leaving).inMicroseconds, 564705882);
      // What's to spare at the stop is 2 min and 15% of the time from leaving.
      final before = departure.difference(leaving);
      final spare = before - const Duration(minutes: 6);
      expect(
        spare.inMicroseconds,
        closeTo(
          (const Duration(minutes: 2) + before * leaveShare).inMicroseconds,
          1,
        ),
      );
    });

    test(
      'idle to waiting to leave, on Go away from the stop before the time to '
      'leave',
      () {
        fakeAsync((async, h) {
          h.start(later(), from: startPoint);
          expect(h.state, GoState.waitingToLeave);
          expect(h.controller.ride, 0);
          expect(h.controller.leg, 0);
          expect(h.controller.leaveAt, leave);
          // 9 min 7 s to leaving, counted up; the 40 leaves in 15.
          expect(h.controller.bubble, const GoLeave(10, ride: 15));
          expect(h.controller.activity, LocationActivity.walking);
          expect(h.controller.notices, isEmpty);
          expect(h.controller.left, isNull);
        });
        fakeAsync((async, h) {
          h.start(later());
          expect(h.state, GoState.waitingToLeave);
        });
      },
    );

    test('idle to transferring, on Go once it is time to leave', () {
      fakeAsync((async, h) {
        h.until(leave);
        h.start(later(), from: startPoint);
        expect(h.state, GoState.transferring);
        expect(h.controller.leaveAt, isNull);
        expect(h.controller.notices, isEmpty);
        expect(h.controller.bubble, const GoMinutes(5));
      });
      // The plan's own times: already past it.
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        expect(h.state, GoState.transferring);
      });
    });

    test('idle to waiting, on Go at the stop, however early', () {
      fakeAsync((async, h) {
        h.start(later(), from: stopA);
        expect(h.state, GoState.waiting);
        h.until(at(14));
        expect(h.state, GoState.waiting);
        expect(h.controller.notices, isEmpty);
      });
    });

    test('a journey starting at the stop has no walk to leave for', () {
      fakeAsync((async, h) {
        h.start(goTrip(startMinute: 10, access: false), from: startPoint);
        expect(h.state, GoState.transferring);
      });
    });

    test('to transferring at the time to leave, by the clock alone, with one '
        'alert', () {
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        h.until(at(2));
        // Setting off early changes nothing: only the clock ends it.
        h.send((47.601, -122.330));
        expect(h.state, GoState.waitingToLeave);
        h.until(leave.subtract(const Duration(seconds: 1)));
        expect(h.state, GoState.waitingToLeave);
        expect(h.controller.bubble, const GoLeave(1, ride: 5));
        h.until(leave);
        expect(h.state, GoState.transferring);
        expect(h.controller.ride, 0);
        expect(h.controller.leg, 0);
        final alert = h.controller.notices.single as LeaveAlert;
        expect(alert.ride, 0);
        expect(alert.run.tripId, '40a');
        expect(h.controller.bubble, const GoMinutes(5));
        h.until(at(12));
        expect(h.controller.notices.whereType<LeaveAlert>(), hasLength(1));
        // Gone as the rider reaches the stop, as the approach alert is off the ride.
        h.send(stopA);
        expect(h.state, GoState.waiting);
        expect(h.controller.notices, isEmpty);
      });
    });

    test('to waiting on reaching the stop early, with no alert', () {
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        h.until(at(3));
        h.send(stopA);
        expect(h.state, GoState.waiting);
        expect(h.controller.leaveAt, isNull);
        h.until(at(14));
        expect(h.state, GoState.waiting);
        expect(h.controller.notices, isEmpty);
      });
    });

    test("to riding on I'm on board, with no alert", () {
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        h.until(at(1));
        h.controller.onBoard();
        expect(h.state, GoState.riding);
        h.until(at(10));
        expect(h.controller.notices.whereType<LeaveAlert>(), isEmpty);
      });
    });

    test(
      'a departure picked moves the time to leave; one whose time has passed, '
      'or undoing back to it, sets off without an alert',
      () {
        fakeAsync((async, h) {
          h.start(later(), from: startPoint);
          // The 40 at 31.
          h.controller.select(0, 3);
          expect(h.chain.rides[0].departureTime, at(31));
          expect(
            h.controller.leaveAt,
            at(31).subtract(const Duration(microseconds: 352941176)),
          );
          h.until(at(12));
          expect(h.state, GoState.waitingToLeave);
          final retimed = h.controller.notices.whereType<TripRetimed>().single;
          // Back on the 40 at 15, whose time to leave has passed.
          h.controller.undo(retimed);
          expect(h.chain.rides[0].departureTime, at(15));
          expect(h.state, GoState.transferring);
          // Only the clock reaching the time to leave alerts.
          expect(h.controller.notices.whereType<LeaveAlert>(), isEmpty);
        });
        fakeAsync((async, h) {
          h.start(later(), from: startPoint);
          h.controller.select(0, 3);
          h.until(at(12));
          expect(h.state, GoState.waitingToLeave);
          h.controller.select(0, 0);
          expect(h.state, GoState.transferring);
          expect(h.controller.notices.whereType<LeaveAlert>(), isEmpty);
          // Never waiting to leave again, though the next is far off.
          h.controller.select(0, 3);
          expect(h.state, GoState.transferring);
        });
      },
    );

    test('real-time data moves the time to leave with the departure', () {
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        async.elapse(refreshEvery);
        h.answerDepartures(
          'A',
          departuresFromA(firstRideDelay: 120, startMinute: 10),
        );
        expect(h.chain.rides[0].departureTime, at(17));
        expect(h.controller.leaveAt, leave.add(const Duration(minutes: 2)));
        h.until(leave);
        expect(h.state, GoState.waitingToLeave);
        h.until(leave.add(const Duration(minutes: 2)));
        expect(h.state, GoState.transferring);
        expect(h.controller.notices.single, isA<LeaveAlert>());
      });
    });

    test('real-time data moving the time to leave into the past sets off with the '
        'alert; none once the vehicle has left', () {
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        h.until(leave.subtract(const Duration(minutes: 1)));
        expect(h.state, GoState.waitingToLeave);
        async.elapse(refreshEvery);
        // The 40 two minutes early: its time to leave a minute ago.
        h.answerDepartures(
          'A',
          departuresFromA(firstRideDelay: -120, startMinute: 10),
        );
        expect(h.chain.rides[0].departureTime, at(13));
        expect(h.state, GoState.transferring);
        expect(h.controller.notices.single, isA<LeaveAlert>());
      });
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        h.until(leave.subtract(const Duration(minutes: 1)));
        async.elapse(refreshEvery);
        // The 40 eleven minutes early, at 4: gone before the rider hears of it.
        h.answerDepartures(
          'A',
          departuresFromA(firstRideDelay: -660, startMinute: 10),
        );
        expect(h.chain.rides[0].departureTime, at(4));
        expect(h.state, GoState.transferring);
        expect(h.controller.notices.whereType<LeaveAlert>(), isEmpty);
      });
    });

    test('planned again while waiting to leave: waits again; on the way or once '
        'a ride is boarded, never again', () {
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        h.send(startPoint);
        final again = goTrip(startMinute: 30);
        h.planner.answer = again.journey;
        unawaited(h.controller.replan());
        async.flushMicrotasks();
        expect(h.chain.journey, same(again.journey));
        expect(h.state, GoState.waitingToLeave);
        expect(
          h.controller.leaveAt,
          at(35).subtract(const Duration(microseconds: 352941176)),
        );
      });
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        h.send(startPoint);
        // Planned again while waiting, to the 40 at 15 again: its time to leave
        // passed meanwhile, so it comes with the alert.
        h.until(leave.subtract(const Duration(seconds: 30)));
        h.planner.answer = later().journey;
        unawaited(h.controller.replan());
        async.elapse(const Duration(seconds: 40));
        expect(h.state, GoState.transferring);
        expect(h.controller.notices.whereType<LeaveAlert>(), hasLength(1));
      });
      fakeAsync((async, h) {
        h.start(later(), from: startPoint);
        // Past the time to leave, not yet boarded.
        h.until(at(11));
        expect(h.state, GoState.transferring);
        h.send(startPoint);
        final again = goTrip(startMinute: 30);
        h.planner.answer = again.journey;
        unawaited(h.controller.replan());
        async.flushMicrotasks();
        expect(h.chain.journey, same(again.journey));
        expect(h.state, GoState.transferring);
        expect(h.controller.leaveAt, isNull);
      });
      fakeAsync((async, h) {
        h.rideFromA();
        final again = goTrip(startMinute: 30);
        h.planner.answer = again.journey;
        unawaited(h.controller.replan());
        async.flushMicrotasks();
        expect(h.chain.journey, same(again.journey));
        expect(h.state, GoState.transferring);
        expect(h.controller.leaveAt, isNull);
      });
    });
  });
}
