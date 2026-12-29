import 'dart:async';
import 'dart:math' as math;

import 'package:cardinal/directions/connections.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/go/go_controller.dart';
import 'package:cardinal/go/go_outside.dart';
import 'package:cardinal/go/go_signals.dart';
import 'package:cardinal/l10n/app_localizations.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_notification.dart';
import 'package:cardinal/navigation/shared_fixes.dart';
import 'package:cardinal/navigation/trip_notification.dart';
import 'package:cardinal/store/store.dart';
import 'package:fake_async/fake_async.dart';
import 'package:flutter/material.dart' show Icons, Locale;
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart';

import '../fakes/fake_navigation.dart';
import '../fakes/fake_notifier.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_transit.dart';
import 'go_fakes.dart';
import 'go_journey.dart';

final words = lookupAppLocalizations(const Locale('en'));

/// Clock times as the tests write them, in the journeys' stops' time zone
/// ([stopUtcOffset]), as the notification has them whatever the device's.
String hm(DateTime at) {
  final local = at.toUtc().add(const Duration(seconds: stopUtcOffset));
  return clock(local.hour, local.minute);
}

String clock(int hour, int minute) =>
    '$hour:${minute.toString().padLeft(2, '0')}';

/// Meters in a degree of latitude.
const metersPerDegree = 111195.0;

/// [meters] east of [p].
Point east(Point p, double meters) =>
    (p.$1, p.$2 + meters / (metersPerDegree * math.cos(p.$1 * math.pi / 180)));

/// Plans nothing: go mode's planning has its own tests.
class NoPlanner implements GoPlanner {
  @override
  Future<Journey?> fromHere({
    required LngLat from,
    required LngLat to,
    required TransitAccess access,
  }) async => null;

  @override
  Future<Journey?> fromRide({
    required RideOrigin from,
    required LngLat to,
    required TransitAccess access,
  }) async => null;
}

/// Go mode and turn-by-turn on the same fixes, with the trip's notification over both,
/// the clock minute 0 of the journeys ([at]) plus the fake time elapsed.
class Harness {
  Harness(this.async) {
    fixes = SharedFixes(source);
    go = GoController(
      location: fixes,
      planner: NoPlanner(),
      source: transit,
      clock: now,
    );
    navigation = fakeNavigationController(fixes: fixes, sessions: sessions);
    notification = TripNotification(
      controller: navigation,
      fixes: fixes,
      go: go,
      notifier: notifier,
      settings: SettingsStore.inMemory(),
      words: () => words,
      clock: clock,
      now: now,
      foreground: () => foreground,
    )..start();
    async.flushMicrotasks();
  }

  /// Whether the app is taken to be in front.
  bool foreground = false;

  final FakeAsync async;
  final source = FakeNavigationLocation();
  final sessions = FakeSessions();
  final notifier = FakeNotifier();
  final transit = FakeTransit();
  late final SharedFixes fixes;
  late final GoController go;
  late final NavigationController navigation;
  late final TripNotification notification;

  DateTime now() => at(0).add(async.elapsed);

  NavigationNotice? get last => notifier.shown.lastOrNull;

  /// What go mode's notification says now, on its own.
  NavigationNotice get notice =>
      goNoticeOf(go, words: words, now: now(), clock: clock)!;

  void send(Point p, {double speed = 0}) {
    source.send(
      NavLocation(
        lat: p.$1,
        lng: p.$2,
        horizontalAccuracy: 5,
        speed: speed,
        timestampMs: now().millisecondsSinceEpoch,
      ),
    );
    async.flushMicrotasks();
  }

  void until(DateTime time) => async.elapse(time.difference(now()));

  void second() => async.elapse(const Duration(seconds: 1));

  void start(GoTrip trip, {Point? from}) {
    go.start(
      ConnectionChain(trip.journey),
      destination: trip.destination,
      access: TransitAccess.walking,
    );
    async.flushMicrotasks();
    if (from != null) send(from);
  }

  /// At [stop], then moving north from it like a bus.
  void board(Point stop) {
    send(stop);
    for (var i = 1; i <= boardedFixes; i++) {
      second();
      send((stop.$1 + 0.0001 * i * i, stop.$2), speed: 8);
    }
  }

  /// Started from the start, waiting at stop A at minute 4.
  void waitAtA([GoTrip? trip]) {
    start(trip ?? goTrip(), from: startPoint);
    until(at(4));
    send(stopA);
    expect(go.state, GoState.waiting);
  }

  /// Waiting at A, then on the 40 just after minute 5.
  void rideFromA([GoTrip? trip]) {
    waitAtA(trip);
    until(at(5));
    board(stopA);
    expect(go.state, GoState.riding);
  }

  /// A second on, just before [stop], heading north along the line into it.
  void getOff(Point stop) {
    second();
    send((stop.$1 - 22 / metersPerDegree, stop.$2), speed: 4);
  }

  /// A second on, [meters] north of [stop] along the line.
  void past(Point stop, double meters) {
    second();
    send((stop.$1 + meters / metersPerDegree, stop.$2), speed: 10);
  }

  void dismissAll() {
    for (final notice in go.notices) {
      go.dismiss(notice);
    }
  }

  /// Turn-by-turn on foot, as for a transfer's walk.
  void navigate() {
    navigation.start(
      route: fakeRoute([
        [-122.330, 47.600],
        [-122.330, 47.602],
      ]),
      mode: TravelMode.walking,
      wheelchair: false,
    );
    async.flushMicrotasks();
  }
}

void fakeAsync(void Function(FakeAsync async, Harness h) body) {
  FakeAsync().run((async) {
    final h = Harness(async);
    body(async, h);
    unawaited(h.navigation.end());
    unawaited(h.go.end());
    async.flushMicrotasks();
    h.notification.dispose();
    async.flushTimers();
  });
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('what it says', () {
    test('waiting to leave: the time to leave in the title, the vehicle and the '
        'walk under it', () {
      fakeAsync((async, h) {
        h.start(goTrip(startMinute: 10), from: startPoint);
        expect(h.go.state, GoState.waitingToLeave);
        final notice = h.last!;
        expect(notice.title, 'Leave in 10 min');
        // The walk is 3 min of the 15 to the 40: 12 to spare, setting off now.
        expect(
          notice.text,
          '40 leaves 9:15 · Walk 3 min to A · 12 min to spare',
        );
        expect(notice.subText, isNull);
        expect(notice.chip, 'in 10 min');
        expect(notice.chipGlyph, Icons.directions_walk);
        expect(notice.badge, const NoticeBadge('40'));
        expect(notice.directions, 'Directions');
        // Counting down to the time to leave, 9:07.
        h.until(at(5));
        expect(h.last!.title, 'Leave in 5 min');
        expect(h.last!.chip, 'in 5 min');
        expect(
          h.last!.text,
          '40 leaves 9:15 · Walk 3 min to A · 7 min to spare',
        );
      });
    });

    test('transferring: the vehicle in the title, the walk and its spare time '
        'under it', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        expect(h.go.state, GoState.transferring);
        final notice = h.last!;
        expect(notice.title, '40 leaves in 5 min');
        // The plan's walk is 3 min, leaving 2 to spare.
        expect(notice.text, 'Walk 3 min to A · 2 min to spare');
        expect(notice.subText, isNull);
        expect(notice.chip, 'in 5 min');
        expect(notice.chipGlyph, Icons.directions_bus);
        expect(notice.badge, const NoticeBadge('40'));
        expect(notice.end, 'End trip');
        expect(notice.open, NavigationNotice.openGo);
      });
    });

    test('transferring: the bar the walk done along its line, as the bubble '
        'fills', () {
      fakeAsync((async, h) {
        h.start(goTrip(walkPath: true), from: startPoint);
        expect(h.last!.progress?.progress, 0);
        h.send((47.601, -122.330));
        expect(h.last!.progress?.progress, 50);
        final street = h.go.chain!.journey.legs[h.go.leg!] as StreetLeg;
        expect(streetDone(street, h.go.lastFix, h.now()), closeTo(0.5, 0.01));
        expect(h.last!.text, 'Walk 2 min to A · 3 min to spare');
      });
    });

    test('transferring: counts down as the minutes pass', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.until(at(2, 30));
        expect(h.last!.title, '40 leaves in 2 min');
        expect(h.last!.chip, 'in 2 min');
        h.until(at(5));
        expect(h.last!.title, '40 leaves now');
        expect(h.last!.chip, 'now');
      });
    });

    test('waiting: the vehicle coming, the stop and its time', () {
      fakeAsync((async, h) {
        h.waitAtA();
        final notice = h.last!;
        expect(notice.title, '40 arrives in 1 min');
        expect(notice.text, 'A · ${hm(at(5))}');
        expect(notice.chip, 'in 1 min');
        expect(notice.progress, isNull);
      });
    });

    test('waiting: late by real-time data', () {
      fakeAsync((async, h) {
        h.waitAtA(goTrip(firstRideDelay: 120));
        expect(h.last!.title, '40 arrives in 3 min');
        expect(h.last!.text, 'A · ${hm(at(7))}, 2 min late');
      });
    });

    test('riding: stops left and where to get off, the stops as points', () {
      fakeAsync((async, h) {
        h.rideFromA();
        final notice = h.last!;
        expect(notice.title, 'Get off in 3 stops · B');
        expect(notice.text, 'North · there in 9 min, ${hm(at(15))}');
        expect(notice.detail, 'Next: A1');
        expect(notice.chip, '3 stops');
        expect(notice.chipGlyph, Icons.directions_bus);
        expect(
          notice.progress,
          const NoticeProgress(
            length: 300,
            progress: 0,
            points: [100, 200],
            tracker: Icons.directions_bus,
            endGlyph: Icons.flag,
          ),
        );
      });
    });

    test('riding: the last stop next, then the walk to the next ride', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(13));
        h.send((stopA2.$1 + 0.001, stopA2.$2), speed: 8);
        expect(h.go.stopsLeft, 1);
        final notice = h.last!;
        expect(notice.title, 'Get off in 1 stop · B');
        expect(notice.detail, 'Next: B, then walk 3 min to the 8');
        expect(notice.chip, 'Next', reason: 'the approach alert stands');
        expect(notice.progress?.progress, 200);
      });
    });

    test('transferring between rides: both the walk and the vehicle', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.until(at(15));
        h.dismissAll();
        h.getOff(stopB);
        expect(h.go.state, GoState.transferring);
        expect(h.go.ride, 1);
        expect(h.last!.title, '8 leaves in 4 min');
        expect(h.last!.text, 'Walk 3 min to C · 1 min to spare');
        expect(h.last!.badge, const NoticeBadge('8'));
      });
    });

    test('the last walk: the minutes to arrive, toward a flag', () {
      fakeAsync((async, h) {
        h.rideFromA(goTrip(secondRide: false));
        h.until(at(15));
        h.dismissAll();
        h.getOff(stopB);
        expect(h.go.state, GoState.transferring);
        expect(h.go.ride, isNull);
        // The arrival is the walk left from now, so the two agree.
        expect(h.last!.title, 'Arrive in 3 min');
        expect(h.last!.text, 'Walk 3 min to Destination');
        expect(h.last!.chipGlyph, Icons.flag);
        expect(h.last!.badge, isNull);
      });
    });

    test('arrived: no chip, so an ordinary notification', () {
      fakeAsync((async, h) {
        h.rideFromA(goTrip(secondRide: false, egress: false));
        h.until(at(15));
        h.dismissAll();
        h.getOff(stopB);
        expect(h.go.state, GoState.arrived);
        expect(h.last!.title, "You've arrived");
        expect(h.last!.text, 'Destination');
        expect(h.last!.chip, isNull);
        expect(h.last!.progress, isNull);
      });
    });

    test('a departure that left: the next of its line counted, near the stop '
        'or far, with no alert', () {
      for (final where in [stopA, east(stopA, 250)]) {
        fakeAsync((async, h) {
          h.waitAtA();
          h.until(at(6, 30));
          h.send(where);
          expect(h.go.notices, isEmpty);
          final notice = h.last!;
          expect(notice.title, 'Next 40 arrives in 6 min');
          expect(notice.text, 'A · ${hm(at(13))}');
          expect(notice.subText, isNull);
          expect(notice.chip, 'in 6 min');
          expect(h.notifier.alerted, isEmpty);
        });
      }
    });

    test(
      'a departure that left on the way to the stop: "Next 40 leaves in"',
      () {
        fakeAsync((async, h) {
          h.start(goTrip(), from: startPoint);
          h.until(at(6, 30));
          // No fix needed: the clock alone says it left.
          expect(h.go.state, GoState.transferring);
          expect(h.last!.title, 'Next 40 leaves in 6 min');
          expect(h.last!.chip, 'in 6 min');
          expect(h.notifier.alerted, isEmpty);
        });
      },
    );

    test(
      'a departure that left with no later one of its line: said plainly',
      () {
        fakeAsync((async, h) {
          h.waitAtA();
          h.until(at(22, 30));
          h.send(stopA);
          // Nothing more on the timetable that day.
          answerNoStopDeparturesNow(h.transit, async.flushMicrotasks);
          final notice = h.last!;
          expect(notice.title, 'No more departures today');
          expect(notice.text, 'A · Left ${hm(at(5))}');
          expect(notice.chip, isNull);
          expect(h.notifier.alerted, isEmpty);
        });
      },
    );

    test('a departure that left whose later ones could not be looked up: only '
        'that it left, nothing about later service', () {
      fakeAsync((async, h) {
        h.waitAtA();
        h.until(at(22, 30));
        h.send(stopA);
        pendingStopDepartures(h.transit).single.answer
            .completeError(Exception('no timetable'));
        async.flushMicrotasks();
        var notice = h.last!;
        expect(notice.title, '40 left at ${hm(at(5))}');
        expect(notice.text, 'A');
        expect(notice.chip, isNull);
        expect(h.notifier.alerted, isEmpty);
        // Asked again on the next refresh, the notification as it was meanwhile.
        async.elapse(refreshEvery);
        expect(pendingStopDepartures(h.transit), hasLength(1));
        expect(h.last!.title, '40 left at ${hm(at(5))}');
        // Its answer, none that day: now it says so.
        answerNoStopDeparturesNow(h.transit, async.flushMicrotasks);
        notice = h.last!;
        expect(notice.title, 'No more departures today');
        expect(notice.text, 'A · Left ${hm(at(5))}');
      });
      fakeAsync((async, h) {
        // On the way to the stop.
        h.start(goTrip(), from: startPoint);
        h.until(at(22, 30));
        expect(h.go.state, GoState.transferring);
        pendingStopDepartures(h.transit).single.answer
            .completeError(Exception('no timetable'));
        async.flushMicrotasks();
        final notice = h.last!;
        expect(notice.title, '40 left at ${hm(at(5))}');
        expect(notice.text, isNot(contains('spare')));
        expect(notice.chip, isNull);
      });
    });
  });

  group('alerts', () {
    /// When to leave for the 40 at minute 15 of [goTrip] with `startMinute` 10.
    final leave = at(15).subtract(const Duration(microseconds: 352941176));

    test('time to leave, once, as the clock reaches it; gone at the stop', () {
      fakeAsync((async, h) {
        h.start(goTrip(startMinute: 10), from: startPoint);
        h.until(leave.subtract(const Duration(seconds: 1)));
        expect(h.notifier.alerted, isEmpty);
        h.until(leave);
        final alert = h.notifier.alerted.single;
        expect(alert.key, 'leave:0:40a:20261130');
        expect(alert.title, 'Time to leave');
        expect(alert.text, 'Walk 3 min to A for the 40 at 9:15');
        expect(alert.badge, const NoticeBadge('40'));
        expect(alert.actions, isEmpty);
        expect(alert.channel, 'Transit alerts');
        expect(alert.quiet, isFalse);
        expect(h.last!.title, '40 leaves in 5 min');
        h.until(at(12));
        expect(h.notifier.alerted, hasLength(1));
        h.send(stopA);
        expect(h.notifier.cancelled, ['leave:0:40a:20261130']);
      });
    });

    test('no time to leave alert reaching the stop early, nor in front', () {
      fakeAsync((async, h) {
        h.start(goTrip(startMinute: 10), from: startPoint);
        h.until(at(3));
        h.send(stopA);
        h.until(at(14));
        expect(h.notifier.alerted, isEmpty);
      });
      fakeAsync((async, h) {
        h.foreground = true;
        h.start(goTrip(startMinute: 10), from: startPoint);
        h.until(leave);
        expect(h.notifier.alerted.single.quiet, isTrue);
      });
    });

    test('the approach alert, once, gone on getting off', () {
      fakeAsync((async, h) {
        h.rideFromA();
        h.dismissAll();
        h.until(at(12).add(alertWithin));
        final alert = h.notifier.alerted.single;
        expect(alert.key, 'approach:0');
        expect(alert.title, 'Get off at B in 3 min');
        expect(alert.text, 'North · the stop after A2');
        expect(alert.actions, isEmpty);
        expect(alert.channel, 'Transit alerts');
        expect(h.last!.chip, 'Next');
        h.until(at(13));
        expect(h.notifier.alerted, hasLength(1));
        h.go.gotOff();
        async.flushMicrotasks();
        expect(h.notifier.cancelled, ['approach:0']);
      });
    });

    test('quiet while the app is in front, alerting in the background', () {
      fakeAsync((async, h) {
        h.foreground = true;
        h.rideFromA();
        h.dismissAll();
        h.until(at(12).add(alertWithin));
        final alert = h.notifier.alerted.single;
        expect(alert.key, 'approach:0');
        expect(alert.quiet, isTrue);
        expect(alert.toMap()['quiet'], isTrue);
        // Still updating quietly: the ongoing notification goes on as ever.
        expect(h.last!.chip, 'Next');
        // An alert alerts once, as it's posted: going to the background doesn't
        // post it again to buzz late for what the rider saw in the app.
        h.foreground = false;
        h.until(at(13));
        expect(h.notifier.alerted, hasLength(1));
        expect(h.notifier.cancelled, isEmpty);
      });
      fakeAsync((async, h) {
        h.rideFromA();
        h.dismissAll();
        h.until(at(12).add(alertWithin));
        expect(h.notifier.alerted.single.quiet, isFalse);
      });
    });

    test('"Still on the 40?": I got off, and I\'m on it', () {
      void rideOnPast(Harness h) {
        h.rideFromA();
        h.until(at(15));
        h.dismissAll();
        h.getOff(stopB);
        for (final m in const [0.0, 220.0, 280.0, 340.0]) {
          h.past(stopB, m);
        }
      }

      fakeAsync((async, h) {
        rideOnPast(h);
        final alert = h.notifier.alerted.last;
        expect(alert.title, 'Still on the 40?');
        expect(alert.text, 'Your stop was B');
        expect(alert.actions, const [
          AlertAction("I'm on it", GoAnswer.stillOn),
          AlertAction('I got off', GoAnswer.gotOff),
        ]);
        h.notifier.answer!(alert.key, GoAnswer.gotOff);
        expect(h.go.notices.whereType<RodePastPrompt>(), isEmpty);
        expect(h.notifier.cancelled, contains(alert.key));
      });
      fakeAsync((async, h) {
        rideOnPast(h);
        final alert = h.notifier.alerted.last;
        h.notifier.answer!(alert.key, GoAnswer.stillOn);
        async.flushMicrotasks();
        expect(h.go.state, GoState.riding);
        expect(h.go.ride, 0);
      });
    });
  });

  group('who keeps the service', () {
    test('go mode holds it from Go until it ends', () {
      fakeAsync((async, h) {
        expect(h.fixes.background.value, isFalse);
        h.start(goTrip(), from: startPoint);
        expect(h.fixes.background.value, isTrue);
        expect(h.notifier.showing, isTrue);
        // Changing activity, walking to waiting, never lets go of it.
        h.until(at(4));
        h.send(stopA);
        expect(h.notifier.hidden, 0);
        unawaited(h.go.end());
        async.flushMicrotasks();
        expect(h.fixes.background.value, isFalse);
        expect(h.notifier.hidden, 1);
        expect(h.notifier.showing, isFalse);
      });
    });

    test("turn-by-turn inside go mode: its maneuver, go mode's state as the "
        'subtext; ending it keeps the service for go mode', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.navigate();
        final shown = h.last!;
        final alone = navigationNoticeOf(
          h.navigation,
          words: words,
          units: .metric,
        )!;
        expect(shown.title, alone.title);
        expect(shown.text, alone.text);
        expect(shown.subText, '40 leaves in 5 min');
        expect(shown.chip, 'in 5 min');
        expect(shown.end, 'End trip');
        expect(shown.open, NavigationNotice.openGo);
        expect(shown.turnByTurn, isTrue);

        unawaited(h.navigation.end());
        async.flushMicrotasks();
        expect(h.notifier.hidden, 0);
        expect(h.fixes.background.value, isTrue);
        expect(h.last, h.notice);
        expect(h.last!.turnByTurn, isFalse);
        expect(h.last!.title, '40 leaves in 5 min');

        unawaited(h.go.end());
        async.flushMicrotasks();
        expect(h.notifier.hidden, 1);
      });
    });

    test('go mode ending under turn-by-turn leaves it with turn-by-turn', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.navigate();
        unawaited(h.go.end());
        async.flushMicrotasks();
        expect(h.notifier.hidden, 0);
        expect(h.last!.subText, isNull);
        expect(h.last!.end, 'End');
        unawaited(h.navigation.end());
        async.flushMicrotasks();
        expect(h.notifier.hidden, 1);
      });
    });

    test('free drive takes fixes without it', () {
      fakeAsync((async, h) {
        h.navigation.setFreeDrive(true);
        async.flushMicrotasks();
        expect(h.source.listening, isTrue);
        expect(h.fixes.background.value, isFalse);
        expect(h.notifier.shown, isEmpty);
        h.navigation.setFreeDrive(false);
      });
    });

    test('End on the notification ends both', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        h.navigate();
        h.notifier.end!();
        async.flushMicrotasks();
        expect(h.go.state, GoState.idle);
        expect(h.navigation.state, NavigationState.idle);
        expect(h.notifier.hidden, 1);
      });
    });

    test('Directions while on a leg on the streets, and not otherwise', () {
      fakeAsync((async, h) {
        h.start(goTrip(), from: startPoint);
        expect(h.last!.directions, 'Directions');
        h.until(at(4));
        h.send(stopA);
        expect(h.go.state, GoState.waiting);
        expect(h.last!.directions, isNull);
      });
    });

    test(
      'its Directions opens turn-by-turn for the leg while go mode runs',
      () {
        fakeAsync((async, h) {
          var asked = 0;
          h.notification.onDirections = () => asked++;
          h.notifier.open!(NavigationNotice.openDirections);
          expect(asked, 0);
          h.start(goTrip(), from: startPoint);
          h.notifier.open!(NavigationNotice.openDirections);
          expect(asked, 1);
        });
      },
    );

    test("a tap opens go mode's screen while go mode runs", () {
      fakeAsync((async, h) {
        var opened = 0;
        h.notification.onOpenGo = () => opened++;
        h.notifier.open!(NavigationNotice.openGo);
        expect(opened, 0);
        h.start(goTrip(), from: startPoint);
        h.notifier.open!(NavigationNotice.openGo);
        expect(opened, 1);
      });
    });
  });
}
