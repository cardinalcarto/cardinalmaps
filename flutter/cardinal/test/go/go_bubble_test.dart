import 'dart:async';

import 'package:cardinal/directions/connections.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_details.dart'
    show RouteBadge, riderColor;
import 'package:cardinal/directions/transit_sheet.dart' show liveColor;
import 'package:cardinal/directions/transit_plan.dart' show TransitAccess;
import 'package:cardinal/go/go_bubble.dart';
import 'package:cardinal/go/go_controller.dart';
import 'package:cardinal/go/go_hero.dart';
import 'package:cardinal/go/go_page.dart';
import 'package:cardinal/go/go_start.dart';
import 'package:cardinal/go/go_track.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_page.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/units.dart';
import 'package:flutter/gestures.dart' show kLongPressTimeout;
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_routes.dart';
import 'go_journey.dart';
import 'go_page_harness.dart';

const _scales = [1.0, 1.3, 1.5, 2.0, 3.1];

Finder get _bubble => find.byKey(goBubbleKey);
Finder get _peek => find.byKey(goPeekKey);
Finder get _tip => find.text('Tap to return. Hold to peek.');
Finder get _ring => find.byType(GoBubbleRing);

/// [text] in the bubble.
Finder _inBubble(String text) =>
    find.descendant(of: _bubble, matching: find.textContaining(text));

/// Starts go mode on [trip] and leaves its screen for search, where the bubble shows.
Future<GoScreen> _openAway(
  WidgetTester tester,
  GoTrip trip, {
  (double, double)? from = startPoint,
  double scale = 1,
  TargetPlatform? platform,
  Brightness brightness = Brightness.light,
}) async {
  final screen = GoScreen();
  await screen.open(
    tester,
    trip,
    from: from,
    scale: scale,
    platform: platform,
    brightness: brightness,
    size: const Size(390, 844),
  );
  screen.router.go('/');
  await tester.pumpAndSettle();
  return screen;
}

/// Starts go mode again on [screen]'s trip, after it ended.
void _restart(GoScreen screen) => screen.controller.start(
  ConnectionChain(screen.trip.journey),
  destination: screen.trip.destination,
  access: TransitAccess.walking,
  at: screen.fix(startPoint),
  startName: 'Maple Court',
  destinationName: 'Linden Books',
);

/// The ring's progress, null with none.
double? _progress(WidgetTester tester) =>
    tester.widget<GoBubbleRing>(_ring).progress;

/// What the bar on go mode's screen would show now.
GoTrack _track(WidgetTester tester, GoScreen screen) => GoView.of(
  tester.element(_bubble),
  screen.controller,
  now: screen.now,
  units: UnitSystem.metric,
).track!;

SettingsStore _settings(WidgetTester tester) =>
    StoreScope.of(tester.element(_bubble)).settings;

/// Drags the bubble by [by] slowly, and lets go of it still.
Future<void> _drop(WidgetTester tester, Offset by) async {
  final gesture = await tester.startGesture(tester.getCenter(_bubble));
  const steps = 10;
  for (var i = 0; i < steps; i++) {
    await gesture.moveBy(by / steps.toDouble());
    await tester.pump(const Duration(milliseconds: 16));
  }
  // Still for a while before letting go: no speed to carry it on.
  await tester.pump(const Duration(milliseconds: 300));
  await gesture.up();
  await tester.pumpAndSettle();
}

/// Fails if any text of the bubble is cut off.
void _expectNoTextCutOff(WidgetTester tester, String state) {
  final paragraphs = find.descendant(
    of: _bubble,
    matching: find.byType(RichText),
  );
  expect(paragraphs, findsWidgets);
  for (final element in paragraphs.evaluate()) {
    final widget = element.widget as RichText;
    final paragraph = element.renderObject! as RenderParagraph;
    final what = '"${widget.text.toPlainText()}" ($state)';
    expect(
      paragraph.textSize.height,
      lessThanOrEqualTo(paragraph.size.height + 0.5),
      reason: 'the height of $what',
    );
    // Too wide, it may end in an ellipsis, which says so.
    if (widget.overflow != TextOverflow.ellipsis) {
      expect(
        paragraph.didExceedMaxLines,
        isFalse,
        reason: 'the lines of $what',
      );
      expect(
        paragraph.textSize.width,
        lessThanOrEqualTo(paragraph.size.width + 0.5),
        reason: 'the width of $what',
      );
    }
    // Inside the bubble.
    final box = tester.getRect(_bubble);
    final rect = paragraph.localToGlobal(Offset.zero) & paragraph.size;
    expect(
      box.inflate(0.5).contains(rect.topLeft) &&
          box.inflate(0.5).contains(rect.bottomRight),
      isTrue,
      reason: 'the box of $what',
    );
  }
}

void main() {
  group('shows and hides', () {
    testWidgets('over the app\'s pages while go mode runs, never over its '
        'screen, and not once it ends', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      expect(goPage, findsOneWidget);
      expect(_bubble, findsNothing);

      screen.router.go('/');
      await tester.pumpAndSettle();
      expect(_bubble, findsOneWidget);
      screen.router.go('/transit');
      await tester.pumpAndSettle();
      expect(_bubble, findsOneWidget);
      unawaited(screen.router.push(goLocation));
      await tester.pumpAndSettle();
      expect(goPage, findsOneWidget);
      expect(_bubble, findsNothing);

      screen.router.go('/');
      await tester.pumpAndSettle();
      expect(_bubble, findsOneWidget);
      unawaited(screen.controller.end());
      await tester.pumpAndSettle();
      expect(_bubble, findsNothing);
    });

    testWidgets('not while go mode is idle', (tester) async {
      await pumpFakeApp(tester);
      expect(_bubble, findsNothing);
    });

    testWidgets('over turn-by-turn, and a tap goes back to go mode\'s screen, '
        'turn-by-turn going on', (tester) async {
      final screen = GoScreen();
      screen.routes.immediatelyBy[TravelMode.walking] = [
        fakeRoute(const [
          [-122.330, 47.600],
          [-122.330, 47.602],
        ]),
      ];
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.send(tester, startPoint);
      expect(_bubble, findsNothing);
      await tester.tap(find.text('Directions').first);
      await tester.pumpAndSettle();
      expect(find.byType(NavigationPage), findsOneWidget);
      expect(_bubble, findsOneWidget);

      await tester.tap(_bubble);
      await tester.pumpAndSettle();
      expect(find.byType(NavigationPage), findsNothing);
      expect(goPage, findsOneWidget);
      expect(_bubble, findsNothing);
      expect(screen.navigation.state, isNot(NavigationState.idle));
      unawaited(screen.navigation.end());
      await screen.finish(tester);
    });

    testWidgets('a tap opens go mode\'s screen over the page', (tester) async {
      final screen = await _openAway(tester, goTrip());
      screen.router.go('/transit');
      await tester.pumpAndSettle();
      await tester.tap(_bubble);
      await tester.pumpAndSettle();
      expect(goPage, findsOneWidget);
      expect(_bubble, findsNothing);
      // Back: the page it was opened over, with the bubble.
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(goPage, findsNothing);
      expect(screen.router.state.uri.path, '/transit');
      expect(_bubble, findsOneWidget);
      await screen.finish(tester);
    });
  });

  group('a tap never stacks a second go screen', () {
    testWidgets(
      'from a page pushed over go mode\'s screen, back to that screen',
      (tester) async {
        final screen = GoScreen();
        await screen.open(tester, goTrip(), from: startPoint);
        unawaited(screen.router.push('/saved'));
        await tester.pumpAndSettle();
        expect(_bubble, findsOneWidget);
        await tester.tap(_bubble);
        await tester.pumpAndSettle();
        expect(goPage, findsOneWidget);
        expect(find.byType(GoPage, skipOffstage: false), findsOneWidget);
        expect(screen.router.state.uri.path, goLocation);
        // Back: what go mode's screen was opened over, not another go screen.
        await tester.binding.handlePopRoute();
        await tester.pumpAndSettle();
        expect(find.byType(GoPage, skipOffstage: false), findsNothing);
        expect(screen.router.state.uri.path, '/');
        await screen.finish(tester);
      },
    );

    testWidgets('from two pages over it, back past both', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      unawaited(screen.router.push('/saved'));
      await tester.pumpAndSettle();
      unawaited(screen.router.push('/offline/download'));
      await tester.pumpAndSettle();
      await tester.tap(_bubble);
      await tester.pumpAndSettle();
      expect(find.byType(GoPage, skipOffstage: false), findsOneWidget);
      expect(screen.router.state.uri.path, goLocation);
      await screen.finish(tester);
    });

    testWidgets('showGoScreen with none in the stack pushes one', (
      tester,
    ) async {
      final screen = await _openAway(tester, goTrip());
      showGoScreen(screen.router);
      await tester.pumpAndSettle();
      expect(find.byType(GoPage, skipOffstage: false), findsOneWidget);
      showGoScreen(screen.router);
      await tester.pumpAndSettle();
      expect(find.byType(GoPage, skipOffstage: false), findsOneWidget);
      await screen.finish(tester);
    });
  });

  group('the Live Activity\'s link', () {
    /// The platform opening the app with [link], as a tap on the Live Activity does.
    Future<void> openLink(WidgetTester tester, String link) async {
      await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
        'flutter/navigation',
        SystemChannels.navigation.codec.encodeMethodCall(
          MethodCall('pushRouteInformation', {'location': link}),
        ),
        (_) {},
      );
      await tester.pumpAndSettle();
    }

    testWidgets('back to go mode\'s screen under the page showing', (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      unawaited(screen.router.push('/saved'));
      await tester.pumpAndSettle();
      // Simulate the URL sent by the installed GoActivity extension.
      await openLink(
        tester,
        appFlavor == 'beta' ? 'cardinal-beta:///go' : 'cardinal:///go',
      );
      expect(find.byType(GoPage, skipOffstage: false), findsOneWidget);
      expect(screen.router.state.uri.path, goLocation);
      // Back: what go mode's screen was opened over.
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(screen.router.state.uri.path, '/');
      await screen.finish(tester);
    });

    testWidgets('go mode\'s screen over the page, with none in the stack', (
      tester,
    ) async {
      final screen = await _openAway(tester, goTrip());
      screen.router.go('/transit');
      await tester.pumpAndSettle();
      await openLink(tester, goLink);
      expect(goPage, findsOneWidget);
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(screen.router.state.uri.path, '/transit');
      await screen.finish(tester);
    });

    testWidgets('nothing while go mode is idle', (tester) async {
      final router = await pumpFakeApp(tester, location: '/transit');
      await openLink(tester, goLink);
      expect(find.byType(GoPage, skipOffstage: false), findsNothing);
      expect(router.state.uri.path, '/transit');
    });
  });

  group('each state', () {
    testWidgets('waiting to leave: the time to leave over the ride and when it '
        'leaves, the ring the time to leave, as tall as on the way', (
      tester,
    ) async {
      final screen = await _openAway(tester, goTrip(startMinute: 10));
      expect(screen.state, GoState.waitingToLeave);
      expect(_inBubble('Leave'), findsOneWidget);
      expect(_inBubble('10 min'), findsOneWidget);
      expect(_inBubble('15 min'), findsOneWidget);
      expect(
        find.descendant(of: _bubble, matching: find.text('40')),
        findsOneWidget,
      );
      final leave = tester.getRect(_inBubble('10 min'));
      final leaves = tester.getRect(_inBubble('15 min'));
      expect(leave.bottom, lessThanOrEqualTo(leaves.top));
      // 9 min 7 s to the time to leave, of the ten the ring spans.
      expect(_progress(tester), closeTo(1 - 547.06 / 600, 0.001));
      expect(_progress(tester), _track(tester, screen).progress);
      final waiting = tester.getSize(_bubble);
      // The time to leave: on the way, the bubble as tall.
      await screen.until(
        tester,
        at(15).subtract(const Duration(microseconds: 352941176)),
      );
      await tester.pumpAndSettle();
      expect(screen.state, GoState.transferring);
      expect(_inBubble('Leave'), findsNothing);
      expect(tester.getSize(_bubble).height, waiting.height);
      await screen.finish(tester);
    });

    testWidgets('transferring: the walk left over the ride and when it '
        'leaves, two lines centred, the ring the walk done along its line', (
      tester,
    ) async {
      final screen = await _openAway(tester, goTrip(walkPath: true));
      expect(screen.state, GoState.transferring);
      expect(_inBubble('3 min'), findsOneWidget);
      expect(_inBubble('5 min'), findsOneWidget);
      expect(
        find.descendant(
          of: _bubble,
          matching: find.byIcon(Icons.directions_walk),
        ),
        findsOneWidget,
      );
      expect(
        find.descendant(of: _bubble, matching: find.text('40')),
        findsOneWidget,
      );
      final walk = tester.getRect(_inBubble('3 min'));
      final leaves = tester.getRect(_inBubble('5 min'));
      expect(walk.bottom, lessThanOrEqualTo(leaves.top));
      // Each line centred in the bubble.
      final middle = tester.getCenter(_bubble).dx;
      final rows = find
          .descendant(of: _bubble, matching: find.byType(Row))
          .evaluate()
          .where((e) => e.findAncestorWidgetOfExactType<RouteBadge>() == null);
      expect(rows, hasLength(2));
      for (final row in rows) {
        final box = row.renderObject! as RenderBox;
        final center = box.localToGlobal(box.size.center(Offset.zero)).dx;
        expect(center, closeTo(middle, 0.5));
      }
      // At the walk's start: none of it done, whatever the time to spare.
      expect(_progress(tester), 0);
      // Halfway along the walk's line to stop A.
      await screen.send(tester, (47.601, -122.330));
      await tester.pumpAndSettle();
      expect(_progress(tester), closeTo(0.5, 0.01));
      expect(_progress(tester), _track(tester, screen).progress);
      expect(
        tester.widget<GoBubbleRing>(_ring).color,
        riderColor(Theme.of(tester.element(_bubble)).brightness),
      );
      await screen.finish(tester);
    });

    testWidgets('cycling: the bike', (tester) async {
      final screen = await _openAway(tester, goTrip(streetMode: 'cycling'));
      expect(
        find.descendant(
          of: _bubble,
          matching: find.byIcon(Icons.directions_bike),
        ),
        findsOneWidget,
      );
      await screen.finish(tester);
    });

    testWidgets('real-time: the minutes until it leaves in the live color', (
      tester,
    ) async {
      final screen = await _openAway(tester, goTrip(firstRideDelay: 60));
      // The 40 a minute late puts the time to leave 7 s after Go: on the way after.
      await screen.until(tester, screen.controller.leaveAt!);
      await tester.pumpAndSettle();
      expect(screen.state, GoState.transferring);
      // The minutes until it leaves, on the second line, after the badge.
      final leaves = tester.widget<RichText>(
        find.descendant(of: _bubble, matching: find.byType(RichText)).last,
      );
      expect(leaves.text.toPlainText(), endsWith('min'));
      final theme = Theme.of(tester.element(_bubble));
      expect(leaves.text.style?.color, liveColor(theme));
      await screen.finish(tester);
    });

    testWidgets('waiting: the badge and the minutes, one line, the ring the '
        'vehicle\'s way', (tester) async {
      final screen = await _openAway(tester, goTrip());
      final twoLines = tester.getSize(_bubble).height;
      await screen.waitAtA(tester);
      await tester.pumpAndSettle();
      expect(_inBubble('1 min'), findsOneWidget);
      expect(
        find.descendant(of: _bubble, matching: find.text('40')),
        findsOneWidget,
      );
      expect(tester.getSize(_bubble).height, lessThan(twoLines));
      // A minute away, of the ten the bar spans.
      expect(_progress(tester), closeTo(0.9, 0.01));
      expect(_progress(tester), _track(tester, screen).progress);
      await screen.finish(tester);
    });

    testWidgets('a departure that left: Next, the badge, the minutes to the '
        'next of its line', (tester) async {
      final screen = await _openAway(tester, goTrip());
      await screen.waitAtA(tester);
      await screen.until(tester, at(6, 30));
      await screen.send(tester, (stopA.$1, stopA.$2 + 0.0006));
      await tester.pumpAndSettle();
      expect(screen.controller.left, isNotNull);
      expect(_inBubble('Next'), findsOneWidget);
      expect(_inBubble('6 min'), findsOneWidget);
      expect(
        find.descendant(of: _bubble, matching: find.text('40')),
        findsOneWidget,
      );
      expect(_inBubble('Answer'), findsNothing);
      await screen.finish(tester);
    });

    testWidgets('a question: Answer, filled, no ring', (tester) async {
      final screen = await _openAway(tester, goTrip(), from: stopA);
      await screen.until(tester, at(5));
      await screen.board(tester, stopA);
      // Off at B, then on along the 40's line well past it.
      await screen.until(tester, at(15));
      await screen.send(tester, (stopB.$1 - 22 / 111195, stopB.$2), speed: 4);
      for (final m in const [0.0, 220.0, 280.0, 340.0]) {
        await screen.wait(tester, const Duration(seconds: 1));
        await screen.send(tester, (stopB.$1 + m / 111195, stopB.$2), speed: 10);
      }
      await tester.pumpAndSettle();
      expect(
        screen.controller.notices.whereType<RodePastPrompt>(),
        hasLength(1),
      );
      expect(_inBubble('Answer'), findsOneWidget);
      expect(_progress(tester), isNull);
      final ring = tester.widget<GoBubbleRing>(_ring);
      expect(ring.fill, Theme.of(tester.element(_bubble)).colorScheme.primary);
      await screen.finish(tester);
    });

    testWidgets('riding: the stops left, then Next stop, the ring the way '
        'along', (tester) async {
      final screen = await _openAway(tester, goTrip(), from: stopA);
      await screen.until(tester, at(5));
      screen.controller.onBoard();
      await tester.pumpAndSettle();
      expect(screen.state, GoState.riding);
      expect(_inBubble('3 stops'), findsOneWidget);
      // At the boarding stop as the vehicle leaves it: the start of the bar.
      expect(_progress(tester), closeTo(0, 0.01));
      expect(_progress(tester), _track(tester, screen).progress);
      await screen.until(tester, at(12, 1));
      await tester.pumpAndSettle();
      expect(_inBubble('Next stop'), findsOneWidget);
      // As of go mode's last word to its listeners, a few seconds at most behind the
      // clock the bar is read at here.
      expect(_progress(tester), closeTo(_track(tester, screen).progress, 0.01));
      await screen.finish(tester);
    });

    testWidgets('the last walk: the minutes to arrival and a flag, one line', (
      tester,
    ) async {
      final screen = await _openAway(
        tester,
        goTrip(secondRide: false),
        from: stopA,
      );
      await screen.until(tester, at(5));
      screen.controller.onBoard();
      await screen.until(tester, at(15));
      screen.controller.gotOff();
      await tester.pumpAndSettle();
      expect(screen.state, GoState.transferring);
      expect(screen.controller.ride, isNull);
      expect(
        find.descendant(of: _bubble, matching: find.byIcon(Icons.flag)),
        findsOneWidget,
      );
      expect(_inBubble('3 min'), findsOneWidget);
      expect(
        find.descendant(of: _bubble, matching: find.byType(Column)),
        findsNothing,
      );
      expect(_progress(tester), _track(tester, screen).progress);
      await screen.finish(tester);
    });

    testWidgets('arrived: none', (tester) async {
      final screen = await _openAway(
        tester,
        goTrip(secondRide: false, egress: false),
        from: stopA,
      );
      await screen.until(tester, at(5));
      screen.controller.onBoard();
      await tester.pumpAndSettle();
      expect(_bubble, findsOneWidget);
      await screen.until(tester, at(15));
      screen.controller.gotOff();
      await tester.pumpAndSettle();
      expect(screen.state, GoState.arrived);
      expect(_bubble, findsNothing);
      await screen.finish(tester);
    });
  });

  group('hold to peek', () {
    testWidgets('go mode\'s top over the bubble, the bubble under the finger, '
        'until it lifts', (tester) async {
      final screen = await _openAway(tester, goTrip());
      final before = tester.getCenter(_bubble);
      final gesture = await tester.startGesture(before);
      await tester.pump(kLongPressTimeout + const Duration(milliseconds: 50));
      await tester.pumpAndSettle();
      expect(_peek, findsOneWidget);
      expect(
        find.descendant(of: _peek, matching: find.byType(GoHero)),
        findsOneWidget,
      );
      expect(
        find.descendant(of: _peek, matching: find.textContaining('Walk to A')),
        findsOneWidget,
      );
      // Over the bubble, lined up with its side.
      final peek = tester.getRect(_peek);
      final bubble = tester.getRect(_bubble);
      expect(peek.bottom, lessThanOrEqualTo(bubble.top));
      expect(peek.right, 390 - GoBubbleLayer.inset);
      expect(tester.getCenter(_bubble), before);
      // Nothing in it takes a tap.
      expect(
        find.descendant(of: _peek, matching: find.text('End')).hitTestable(),
        findsNothing,
      );
      await gesture.up();
      await tester.pumpAndSettle();
      expect(_peek, findsNothing);
      expect(goPage, findsNothing);
      await screen.finish(tester);
    });

    testWidgets('under the bubble with no room over it', (tester) async {
      final screen = await _openAway(tester, goTrip());
      await _drop(tester, const Offset(0, -1000));
      final gesture = await tester.startGesture(tester.getCenter(_bubble));
      await tester.pump(kLongPressTimeout + const Duration(milliseconds: 50));
      await tester.pumpAndSettle();
      expect(
        tester.getRect(_peek).top,
        greaterThanOrEqualTo(tester.getRect(_bubble).bottom),
      );
      await gesture.up();
      await tester.pumpAndSettle();
      expect(_peek, findsNothing);
      await screen.finish(tester);
    });
  });

  group('drag', () {
    testWidgets('dropped mid-screen, it stays; dropped near a side, it eases '
        'to it, inset; where it rests lasts across trips', (tester) async {
      final screen = await _openAway(tester, goTrip());
      // At first on the right, inset.
      expect(tester.getRect(_bubble).right, 390 - GoBubbleLayer.inset);

      final start = tester.getCenter(_bubble);
      await _drop(tester, const Offset(-120, 100));
      final mid = tester.getCenter(_bubble);
      expect(mid.dx, closeTo(start.dx - 120, 1));
      expect(mid.dy, closeTo(start.dy + 100, 1));
      var stored = await _settings(tester).get(goBubblePlace);
      expect(stored.side, GoBubbleSide.free);

      // Left with its edge inside the band: eases to the side.
      final left = tester.getRect(_bubble).left;
      await _drop(tester, Offset(-(left - 50), 0));
      expect(tester.getRect(_bubble).left, GoBubbleLayer.inset);
      expect(tester.getCenter(_bubble).dy, closeTo(mid.dy, 1));
      stored = await _settings(tester).get(goBubblePlace);
      expect(stored.side, GoBubbleSide.left);
      final rested = tester.getRect(_bubble);

      // Another trip: where it was left.
      unawaited(screen.controller.end());
      await tester.pumpAndSettle();
      expect(_bubble, findsNothing);
      _restart(screen);
      await tester.pumpAndSettle();
      expect(tester.getRect(_bubble), rested);
      await screen.finish(tester);
    });

    testWidgets('flung, it carries on to the side', (tester) async {
      final screen = await _openAway(tester, goTrip());
      await _drop(tester, const Offset(-100, 0));
      expect(
        (await _settings(tester).get(goBubblePlace)).side,
        GoBubbleSide.free,
      );
      await tester.fling(_bubble, const Offset(60, 0), 1500);
      await tester.pumpAndSettle();
      expect(tester.getRect(_bubble).right, 390 - GoBubbleLayer.inset);
      await screen.finish(tester);
    });

    testWidgets('never over the system bars or the navigation bar', (
      tester,
    ) async {
      final screen = await _openAway(tester, goTrip());
      await _drop(tester, const Offset(-100, 2000));
      final bottom =
          844 - appNavigationBar - appBarHeight - GoBubbleLayer.inset;
      expect(tester.getRect(_bubble).bottom, closeTo(bottom, 0.5));
      await _drop(tester, const Offset(0, -3000));
      expect(tester.getRect(_bubble).top, closeTo(GoBubbleLayer.inset, 0.5));
      await screen.finish(tester);
    });
  });

  group('the tooltip', () {
    testWidgets('the first time the bubble shows, until touched; never again', (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      expect(_tip, findsNothing);
      screen.router.go('/');
      await tester.pumpAndSettle();
      expect(_tip, findsOneWidget);
      expect(
        tester.getRect(_tip).bottom,
        lessThanOrEqualTo(tester.getRect(_bubble).top),
      );
      // A touch anywhere.
      await tester.tapAt(const Offset(100, 100));
      await tester.pumpAndSettle();
      expect(_tip, findsNothing);
      expect(await _settings(tester).get(goBubbleTipShown), isTrue);

      unawaited(screen.router.push(goLocation));
      await tester.pumpAndSettle();
      screen.router.go('/');
      await tester.pumpAndSettle();
      expect(_bubble, findsOneWidget);
      expect(_tip, findsNothing);
      await screen.finish(tester);
    });

    testWidgets('gone after a while', (tester) async {
      final screen = await _openAway(tester, goTrip());
      expect(_tip, findsOneWidget);
      await tester.pump(GoBubbleLayer.tipFor);
      await tester.pumpAndSettle();
      expect(_tip, findsNothing);
      await screen.finish(tester);
    });
  });

  group('text scales', () {
    for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
      for (final scale in _scales) {
        testWidgets('nothing cut off, growing with the text, at $scale× on '
            '${platform.name}', (tester) async {
          final screen = await _openAway(
            tester,
            goTrip(),
            scale: scale,
            platform: platform,
          );
          _expectNoTextCutOff(tester, 'transferring');
          final twoLines = tester.getSize(_bubble).height;
          final textScale = scale.clamp(1.0, GoBubbleView.maxTextScale);
          expect(twoLines, greaterThanOrEqualTo(60 * textScale));
          await screen.waitAtA(tester);
          await tester.pumpAndSettle();
          _expectNoTextCutOff(tester, 'waiting');
          expect(
            tester.getSize(_bubble).height,
            greaterThanOrEqualTo(
              46 * textScale + 2 * GoBubbleView.ringWidth - 0.5,
            ),
          );
          await screen.until(tester, at(6, 30));
          await screen.send(tester, (stopA.$1, stopA.$2 + 0.0006));
          await tester.pumpAndSettle();
          _expectNoTextCutOff(tester, 'left');
          screen.controller.onBoard();
          await tester.pumpAndSettle();
          _expectNoTextCutOff(tester, 'riding');
          await screen.finish(tester);
        });
      }
    }
  });

  group('themes', () {
    for (final brightness in Brightness.values) {
      for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
        testWidgets('${brightness.name} on ${platform.name}', (tester) async {
          final screen = await _openAway(
            tester,
            goTrip(),
            platform: platform,
            brightness: brightness,
          );
          final theme = Theme.of(tester.element(_bubble));
          expect(theme.brightness, brightness);
          final ring = tester.widget<GoBubbleRing>(_ring);
          final dark = brightness == Brightness.dark;
          expect(
            ring.fill,
            platform == TargetPlatform.iOS
                ? (dark ? const Color(0xff2c2c2e) : const Color(0xfff2f2f7))
                : theme.colorScheme.surfaceContainerHighest,
          );
          expect(ring.color, riderColor(brightness));
          await screen.finish(tester);
        });
      }
    }
  });
}
