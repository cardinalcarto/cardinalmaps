import 'dart:async';

import 'package:cardinal/directions/connections.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/go/go_controller.dart';
import 'package:cardinal/go/go_outside.dart';
import 'package:cardinal/go/live_activity.dart';
import 'package:cardinal/go/trip_live_activity.dart';
import 'package:cardinal/navigation/navigation_notification.dart';
import 'package:cardinal/navigation/shared_fixes.dart';
import 'package:cardinal/store/store.dart';
import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart';

import '../fakes/fake_go_live_activity.dart';
import '../fakes/fake_navigation.dart';
import '../fakes/fake_transit.dart';
import 'go_fakes.dart';
import 'go_journey.dart';
import 'go_notification_test.dart' show clock, words;

/// Go mode with its Live Activity over a fake, the clock minute 0 of the journeys
/// ([at]) plus the fake time elapsed.
class Harness {
  Harness(this.async) {
    go = GoController(
      location: SharedFixes(source),
      planner: FakePlanner(),
      source: transit,
      clock: now,
    );
    trip = TripLiveActivity(
      go: go,
      activity: activity,
      settings: settings,
      words: () => words,
      clock: clock,
      now: now,
      foreground: () => foreground,
    )..start();
    async.flushMicrotasks();
  }

  final FakeAsync async;
  final source = FakeNavigationLocation();
  final transit = FakeTransit();
  final activity = FakeGoLiveActivity();
  final settings = SettingsStore.inMemory();
  late final GoController go;
  late final TripLiveActivity trip;

  /// Whether the app is taken to be in front.
  bool foreground = false;

  DateTime now() => at(0).add(async.elapsed);

  /// The calls made to the activity, by method.
  List<String> get methods => [for (final c in activity.calls) c.method];

  /// What go mode's Android notification says now.
  NavigationNotice get notice =>
      goNoticeOf(go, words: words, now: now(), clock: clock)!;

  void start(GoTrip trip, {Point? from}) {
    go.start(
      ConnectionChain(trip.journey),
      destination: trip.destination,
      access: TransitAccess.walking,
    );
    async.flushMicrotasks();
    if (from != null) send(from);
  }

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

  void waitAtA() {
    start(goTrip(), from: startPoint);
    until(at(4));
    send(stopA);
    expect(go.state, GoState.waiting);
  }

  void rideFromA() {
    waitAtA();
    until(at(5));
    go.onBoard();
    async.flushMicrotasks();
    expect(go.state, GoState.riding);
  }

  void dismissAll() {
    for (final notice in go.notices) {
      go.dismiss(notice);
    }
  }
}

void fakeAsync(void Function(FakeAsync async, Harness h) body) {
  FakeAsync().run((async) {
    final h = Harness(async);
    body(async, h);
    unawaited(h.go.end());
    async.flushMicrotasks();
    h.trip.dispose();
    async.flushTimers();
  });
}

/// The words of [content]'s headline and what's under it, as one list.
List<String?> wordsOf(GoActivityContent content) => [
  content.headline.sentence,
  for (final span in content.headline.detail) span.text,
  for (final span in content.trackStart) span.text,
  content.compact.text,
];

void main() {
  test("a route's badge in text that reads on its color, on the activity and "
      'the notification', () {
    fakeAsync((async, h) {
      h.start(
        goTrip(
          firstRoute: {...route40, 'color': '#F0B840', 'text_color': 'FFFFFF'},
        ),
        from: startPoint,
      );
      final badge = h.activity.shown!.badge;
      expect(badge.color, 'F0B840');
      expect(badge.textColor, '000000');
      expect(
        h.notice.badge,
        const NoticeBadge('40', color: 'F0B840', textColor: '000000'),
      );
    });
  });

  test('starts on Go, worded as the Android notification is, and asks once '
      'to notify', () {
    fakeAsync((async, h) {
      h.start(goTrip(), from: startPoint);
      expect(h.methods.first, 'start');
      expect(h.activity.calls.first.extra, 'Cardinal');
      expect(h.methods, contains('requestNotificationPermission'));
      final content = h.activity.shown!;
      final notice = h.notice;
      expect(content.headline.sentence, notice.title);
      expect(content.headline.sentence, '40 leaves in 5 min');
      expect(content.headline.detail.single.text, notice.text);
      expect(content.compact.text, notice.chip);
      expect(content.badge.glyph, GoGlyph.bus);
      expect(content.badge.name, '40');
      expect(content.headsign, 'North');
      expect(content.minimal, '5');
      expect(content.question, isNull);
      expect(content.attention, isFalse);
    });
    // Asked once ever.
    fakeAsync((async, h) {
      unawaited(h.settings.set(navigationNotificationAsked, true));
      async.flushMicrotasks();
      h.start(goTrip(), from: startPoint);
      expect(h.methods, isNot(contains('requestNotificationPermission')));
    });
  });

  test('updated only as what it shows changes, counting down', () {
    fakeAsync((async, h) {
      h.start(goTrip(), from: startPoint);
      final updates = h.methods.where((m) => m == 'update').length;
      // Nothing changed: no update.
      h.send(startPoint);
      expect(h.methods.where((m) => m == 'update').length, updates);
      h.until(at(2, 30));
      expect(h.activity.shown!.headline.sentence, '40 leaves in 2 min');
      expect(
        h.methods.where((m) => m == 'update').length,
        greaterThan(updates),
      );
    });
  });

  test('every state in the notification\'s words', () {
    fakeAsync((async, h) {
      h.start(goTrip(walkPath: true), from: startPoint);
      expect(wordsOf(h.activity.shown!), [
        h.notice.title,
        h.notice.text,
        h.notice.chip,
      ]);
      // Halfway along the walk: the bar the walk done, as the notification's.
      h.send((47.601, -122.330));
      final walking = h.activity.shown!.track!;
      expect(walking.line, isFalse);
      expect(walking.you, closeTo(0.5, 0.01));

      h.until(at(4));
      h.send(stopA);
      expect(h.go.state, GoState.waiting);
      expect(h.activity.shown!.headline.sentence, h.notice.title);
      expect(h.activity.shown!.track, isNull);

      h.until(at(5));
      h.go.onBoard();
      async.flushMicrotasks();
      h.dismissAll();
      async.flushMicrotasks();
      final riding = h.activity.shown!;
      expect(riding.headline.sentence, 'Get off in 3 stops · B');
      expect(riding.headline.sentence, h.notice.title);
      expect(riding.trackStart.single.text, h.notice.detail);
      expect(riding.compact.text, '3 stops');
      expect(riding.minimal, '3');
      expect(riding.track!.line, isTrue);
      expect(riding.track!.ticks, [closeTo(1 / 3, 1e-9), closeTo(2 / 3, 1e-9)]);
      expect(riding.track!.passed, 0);
    });
  });

  test('the last walk and arriving: the destination\'s flag', () {
    fakeAsync((async, h) {
      h.start(goTrip(secondRide: false, egressPath: true), from: startPoint);
      h.go.onBoard();
      h.go.gotOff();
      async.flushMicrotasks();
      expect(h.go.state, GoState.transferring);
      expect(h.go.ride, isNull);
      final content = h.activity.shown!;
      expect(content.badge.glyph, GoGlyph.destination);
      expect(content.badge.name, isNull);
      expect(content.headsign, isNull);
      expect(content.headline.sentence, h.notice.title);
      // The walk to the destination is dotted as a walk, to its end, with no
      // vehicle to catch.
      final walking = content.track!;
      expect(walking.line, isFalse);
      expect(walking.stop, 1);
      expect(walking.vehicle, isNull);
      expect(walking.toMap()['kind'], 'walk');
      expect(walking.toMap()['vehicle'], isNull);
    });
  });

  test('waiting to leave: the time to leave as a count, the number '
      'prominent', () {
    fakeAsync((async, h) {
      h.start(goTrip(startMinute: 10, walkPath: true), from: startPoint);
      expect(h.go.state, GoState.waitingToLeave);
      final content = h.activity.shown!;
      expect(content.headline.sentence, isNull);
      expect(content.headline.verb, 'Leave in');
      expect(content.headline.value, '10');
      expect(content.headline.unit, 'min');
      expect(
        content.headline.detail.single.text,
        'for the 40 at 9:15 · 3 min walk',
      );
      expect(content.compact.text, '10 min');
      expect(content.minimal, '10');
      expect(content.badge.glyph, GoGlyph.bus);
      expect(content.badge.name, '40');
      // The walk's bar, as on the way: none of it done.
      expect(content.track!.line, isFalse);
      expect(content.track!.you, 0);
      expect(content.trackStart, isEmpty);
      expect(content.trackEnd, isEmpty);
      expect(content.attention, isFalse);
    });
  });

  test('time to leave alerts once, as the clock reaches it', () {
    final leave = at(15).subtract(const Duration(microseconds: 352941176));
    fakeAsync((async, h) {
      h.start(goTrip(startMinute: 10), from: startPoint);
      h.until(leave);
      expect(h.go.state, GoState.transferring);
      final alert = h.activity.calls.singleWhere((c) => c.method == 'alert');
      expect(alert.extra, (
        'leave:0:40a:20261130',
        'Time to leave',
        'Walk 3 min to A for the 40 at 9:15',
        false,
      ));
      expect(alert.content!.attention, isTrue);
      expect(alert.content!.headline.sentence, '40 leaves in 5 min');
      h.until(at(12));
      expect(h.methods.where((m) => m == 'alert'), hasLength(1));
    });
    // In front, quietly.
    fakeAsync((async, h) {
      h.foreground = true;
      h.start(goTrip(startMinute: 10), from: startPoint);
      h.until(leave);
      final alert = h.activity.calls.singleWhere((c) => c.method == 'alert');
      expect((alert.extra! as (String, String, String, bool)).$4, isTrue);
    });
  });

  test('the approach alert alerts once, in the background', () {
    fakeAsync((async, h) {
      h.rideFromA();
      h.dismissAll();
      h.until(at(12).add(alertWithin));
      final alerts = [
        for (final c in h.activity.calls)
          if (c.method == 'alert') c,
      ];
      expect(alerts, hasLength(1));
      expect(alerts.single.extra, (
        'approach:0',
        'Get off at B in 3 min',
        'North · the stop after A2',
        false,
      ));
      expect(alerts.single.content!.attention, isTrue);
      h.until(at(13));
      expect(h.methods.where((m) => m == 'alert'), hasLength(1));
    });
  });

  test('without Live Activities, the approach alert goes the same way, in the '
      'same words, once: the native code posts it as a notification', () {
    fakeAsync((async, h) {
      h.activity.starts = false;
      h.rideFromA();
      h.dismissAll();
      h.until(at(12).add(alertWithin));
      expect(h.activity.running, isFalse);
      final alert = h.activity.calls.singleWhere((c) => c.method == 'alert');
      final worded = goAlertsOf(
        h.go,
        words: words,
        now: h.now(),
        clock: clock,
      ).single;
      // As with an activity, and as Android words it.
      expect(alert.extra, ('approach:0', worded.title, worded.text, false));
      expect(worded.title, 'Get off at B in 3 min');
      h.until(at(13));
      expect(h.methods.where((m) => m == 'alert'), hasLength(1));
    });
  });

  test("a tap on that notification shows go mode's screen, not once go mode "
      'has ended', () {
    fakeAsync((async, h) {
      var shown = 0;
      h.trip.onOpenGo = () => shown++;
      h.activity.starts = false;
      h.rideFromA();
      h.activity.open();
      expect(shown, 1);
      unawaited(h.go.end());
      async.flushMicrotasks();
      h.activity.open();
      expect(shown, 1);
    });
  });

  test('while the app is in front, nothing alerts: updated quietly', () {
    fakeAsync((async, h) {
      h.foreground = true;
      h.rideFromA();
      h.dismissAll();
      h.until(at(12).add(alertWithin));
      final alert = h.activity.calls.lastWhere((c) => c.method == 'alert');
      expect((alert.extra! as (String, String, String, bool)).$4, isTrue);
      expect([
        for (final c in h.activity.calls)
          if (c.method == 'update') c.extra,
      ], everyElement(isTrue));
    });
  });

  test('a departure that left just updates the activity: the next of its line '
      'counted, no question, no alert', () {
    fakeAsync((async, h) {
      h.waitAtA();
      h.until(at(6, 30));
      h.send(stopA);
      expect(h.go.left, isNotNull);
      final shown = h.activity.shown!;
      expect(shown.question, isNull);
      expect(shown.headline.sentence, 'Next 40 arrives in 6 min');
      expect(shown.compact.text, 'in 6 min');
      expect(shown.compact.tone, GoTone.plain);
      expect(h.methods, isNot(contains('alert')));
      expect(h.activity.calls.where((c) => c.method == 'update'), isNotEmpty);
      for (final words in wordsOf(shown)) {
        expect(words ?? '', isNot(contains('Missed')));
      }
    });
  });

  test('a departure that left whose later ones could not be looked up: the '
      'activity says only that it left', () {
    fakeAsync((async, h) {
      h.waitAtA();
      h.until(at(22, 30));
      h.send(stopA);
      pendingStopDepartures(h.transit).single.answer
          .completeError(Exception('no timetable'));
      async.flushMicrotasks();
      expect(h.go.left?.nextUnknown, isTrue);
      final shown = h.activity.shown!;
      expect(shown.question, isNull);
      expect(shown.headline.sentence, h.notice.title);
      expect(shown.headline.sentence, startsWith('40 left at '));
      expect(h.methods, isNot(contains('alert')));
      for (final words in wordsOf(shown)) {
        expect(words ?? '', isNot(contains('No more')));
        expect(words ?? '', isNot(contains('Missed')));
      }
    });
  });

  test('ended at once as go mode ends', () {
    fakeAsync((async, h) {
      h.start(goTrip(), from: startPoint);
      unawaited(h.go.end());
      async.flushMicrotasks();
      final end = h.activity.calls.last;
      expect(end.method, 'end');
      expect(end.extra, GoDismissal.immediate);
      expect(h.activity.running, isFalse);
    });
  });
}
