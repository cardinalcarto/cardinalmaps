import 'dart:async';

import 'package:cardinal/directions/connections.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/directions/transit_details.dart';
import 'package:cardinal/directions/transit_sheet.dart' show liveColor;
import 'package:cardinal/go/go_controller.dart';
import 'package:cardinal/go/go_directions.dart';
import 'package:cardinal/go/go_page.dart';
import 'package:cardinal/go/go_hero.dart';
import 'package:cardinal/go/go_prompts.dart';
import 'package:cardinal/go/go_scope.dart';
import 'package:cardinal/go/go_signals.dart' show freshFix;
import 'package:cardinal/l10n/app_localizations.dart';
import 'package:cardinal/map/route_layer.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_page.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart' show LngLat;
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoButton;
import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_routes.dart';
import 'go_fakes.dart';
import 'go_journey.dart';
import 'go_page_harness.dart';

/// The system text sizes go mode's screen is built at, from the default to the
/// largest accessibility size.
const _scales = [1.0, 1.3, 1.5, 2.0, 3.1];

/// Fails if any text of go mode's top is cut off: taller than the box that holds it,
/// running past its lines where it has no ellipsis to say so, or wider than its line.
void _expectNoTextCutOff(WidgetTester tester, String state) {
  final paragraphs = find.descendant(of: hero, matching: find.byType(RichText));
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
    expect(
      paragraph.size.height,
      lessThanOrEqualTo(paragraph.constraints.maxHeight + 0.5),
      reason: 'the box of $what',
    );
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
  }
}

/// Change line in the Change line sheet, not on the ride's row.
Finder get _sheetChangeLine => find.descendant(
  of: find.byType(ChangeLineSheet),
  matching: find.text('Change line'),
);

/// The 7's tile among the first ride's departures.
Finder _tile(String trip) => find.byWidgetPredicate(
  (w) => w is ConnectionTile && w.departure.tripId == trip,
);

/// Taps [finder] in the itinerary, the sheet up and the row in the middle of it,
/// clear of the hero held over the top.
Future<void> _tap(WidgetTester tester, Finder finder) async {
  SheetScaffold.controllerOf(tester.element(hero))
      .animateTo(const SheetAnchor.full());
  await tester.pumpAndSettle();
  // Rows far down are built once scrolled near.
  for (var i = 0; i < 20 && finder.evaluate().isEmpty; i++) {
    // Up the window, under the hero held at the top.
    await tester.dragFrom(const Offset(200, 600), const Offset(0, -150));
    await tester.pumpAndSettle();
  }
  await Scrollable.ensureVisible(tester.element(finder), alignment: 0.5);
  await tester.pumpAndSettle();
  await tester.tap(finder);
  await tester.pumpAndSettle();
}

void main() {
  group('each state', () {
    testWidgets(
      'waiting to leave: the minutes to leave large, for the ride and '
      'its time, the walk, the spare time as on the way, and Directions',
      (tester) async {
        final screen = GoScreen();
        await screen.open(tester, goTrip(startMinute: 10), from: startPoint);
        expect(screen.state, GoState.waitingToLeave);
        expect(inHero('Walk to A'), findsOneWidget);
        expect(inHero('Leave in'), findsOneWidget);
        expect(inHero('leaves in'), findsNothing);
        expect(inHero('10 min'), findsOneWidget);
        expect(inHero('for the '), findsOneWidget);
        expect(inHero(' at 9:15 AM · 3 min walk'), findsOneWidget);
        // To spare as on the way: setting off now, 15 min less the 3 min walk.
        expect(inHero('12 min to spare'), findsOneWidget);
        expect(inHero('Then ride 3 stops to B'), findsOneWidget);
        expect(find.text("I'm on board"), findsOneWidget);
        expect(find.text('Directions'), findsWidgets);
        final height = tester.getSize(hero).height;
        // The time to leave: on the way, the top as tall.
        await screen.until(
          tester,
          at(15).subtract(const Duration(microseconds: 352941176)),
        );
        await tester.pumpAndSettle();
        expect(screen.state, GoState.transferring);
        expect(inHero('leaves in'), findsOneWidget);
        expect(tester.getSize(hero).height, height);
        await screen.finish(tester);
      },
    );

    testWidgets(
      "waiting to leave: the minutes to leave never in the live color, the "
      "vehicle's minutes on the way in it",
      (tester) async {
        Color? bigColor() => tester
            .widget<Text>(
              find
                  .descendant(of: hero, matching: find.byType(Text))
                  .evaluate()
                  .map((e) => find.byWidget(e.widget))
                  .firstWhere(
                    (f) =>
                        tester.widget<Text>(f).style?.fontSize ==
                        GoHeroMetrics.bigStyle.fontSize,
                  ),
            )
            .style
            ?.color;
        final screen = GoScreen();
        await screen.open(
          tester,
          goTrip(startMinute: 10, firstRideDelay: 60),
          from: startPoint,
        );
        expect(screen.state, GoState.waitingToLeave);
        final live = liveColor(Theme.of(tester.element(hero)));
        expect(bigColor(), isNot(live));
        await screen.until(tester, screen.controller.leaveAt!);
        await tester.pumpAndSettle();
        expect(screen.state, GoState.transferring);
        expect(bigColor(), live);
        await screen.finish(tester);
      },
    );

    testWidgets('on the way to the stop: when the ride leaves, the walk left, '
        'the spare time, what follows, and Directions on the walk', (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      expect(screen.state, GoState.transferring);
      expect(inHero('Walk to A'), findsOneWidget);
      expect(inHero('leaves in'), findsOneWidget);
      expect(inHero('5 min'), findsOneWidget);
      expect(inHero('3 min walk'), findsOneWidget);
      expect(inHero('2 min to spare'), findsOneWidget);
      expect(inHero('Then ride 3 stops to B'), findsOneWidget);
      expect(find.text('End'), findsOneWidget);
      // Nothing done yet, so nothing folded.
      expect(find.textContaining('Walked'), findsNothing);
      expect(find.text('Directions'), findsWidgets);
      await screen.finish(tester);
    });

    testWidgets("on the way to the stop: I'm on board, riding the ride ahead", (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      expect(screen.state, GoState.transferring);
      await _tap(tester, find.text("I'm on board"));
      expect(screen.state, GoState.riding);
      expect(screen.controller.ride, 0);
      expect(find.text("I'm on board"), findsNothing);
      expect(find.text('I got off'), findsOneWidget);
      await screen.finish(tester);
    });

    testWidgets('waiting: when the vehicle comes, the walk folded, and I\'m on '
        'board', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      // The top eases to waiting's height.
      await tester.pumpAndSettle();
      expect(inHero('Wait at A'), findsOneWidget);
      expect(inHero('arrives in'), findsOneWidget);
      expect(inHero('1 min'), findsOneWidget);
      // No labels under the bar while waiting: the top is shorter by their line.
      expect(inHero('Your stop'), findsNothing);
      expect(inHero('Not tracked yet'), findsNothing);
      final metrics = GoHeroMetrics.of(tester.element(hero));
      expect(tester.getSize(hero).height, metrics.heightFor(GoState.waiting));
      expect(metrics.heightFor(GoState.waiting), lessThan(metrics.height));
      // The later departures that can be made.
      expect(inHero('or '), findsOneWidget);
      expect(find.text('Walked 3 min · at the stop'), findsOneWidget);
      expect(find.text("I'm on board"), findsOneWidget);
      await screen.finish(tester);
    });

    testWidgets("I'm on board: riding, the stops left, and I got off", (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      await _tap(tester, find.text("I'm on board"));
      expect(screen.state, GoState.riding);
      expect(inHero('Get off at B in'), findsOneWidget);
      expect(inHero('3 stops'), findsOneWidget);
      expect(inHero('Next A1'), findsOneWidget);
      expect(inHero('Then walk 3 min to'), findsOneWidget);
      // The stops left, the next marked.
      expect(find.text('Next'), findsOneWidget);
      expect(find.text('A2'), findsWidgets);
      expect(find.textContaining(RegExp('[Bb]oarded at A')), findsOneWidget);
      expect(find.text("I'm on board"), findsNothing);

      await _tap(tester, find.text('I got off'));
      expect(screen.state, GoState.transferring);
      expect(screen.controller.ride, 1);
      expect(inHero('Walk to C'), findsOneWidget);
      expect(find.textContaining('Rode the 40'), findsOneWidget);
      await screen.finish(tester);
    });

    testWidgets('riding behind the timetable: the stops ahead and the status '
        'as late as the alighting time, from where the rider is', (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      await screen.until(tester, at(5));
      await screen.board(tester, stopA);
      expect(screen.state, GoState.riding);
      // At A1 at 10, timetabled at 8:20: 1:40 behind.
      await screen.until(tester, at(10));
      await screen.send(tester, stopA1);
      await tester.pumpAndSettle();
      expect(screen.controller.measuredDelay?.inSeconds, 100);
      // A2, timetabled at 11:40, at 13:20; B, at 15, at 16:40.
      expect(find.text('9:13 AM'), findsOneWidget);
      expect(find.text('9:11'), findsOneWidget);
      expect(find.text('9:16 AM'), findsWidgets);
      // No real-time data has it: measured, not live.
      expect(find.text('Running 2 min late'), findsOneWidget);
      await screen.finish(tester);
    });

    testWidgets('the next stop is the last: Next stop, and the approach alert '
        "takes the container's tone", (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: stopA);
      await screen.until(tester, at(5));
      screen.controller.onBoard();
      await tester.pumpAndSettle();
      for (final n in screen.controller.notices.toList()) {
        screen.controller.dismiss(n);
      }
      // A2 is due at 11:40; the approach alert at 12, within two checks.
      await screen.until(tester, at(12).add(alertWithin));
      await tester.pumpAndSettle();
      expect(inHero('Next stop'), findsOneWidget);
      expect(inHero('Passed A2'), findsOneWidget);
      final box = tester.widget<AnimatedContainer>(
        // The inner one: the outer only eases the top's height.
        find
            .descendant(of: hero, matching: find.byType(AnimatedContainer))
            .last,
      );
      expect(
        (box.decoration! as BoxDecoration).color,
        Theme.of(tester.element(hero)).colorScheme.primaryContainer,
      );
      await screen.finish(tester);
    });

    testWidgets('arrived: when, against the plan, door to door, when go mode '
        'ends by itself, the journey taken; Done ends it', (tester) async {
      final screen = GoScreen();
      await screen.open(
        tester,
        goTrip(secondRide: false, egress: false),
        from: stopA,
      );
      await screen.until(tester, at(5));
      screen.controller.onBoard();
      await screen.until(tester, at(15));
      await _tap(tester, find.text('I got off'));
      expect(screen.state, GoState.arrived);
      expect(inHero("You've arrived"), findsOneWidget);
      expect(inHero('Linden Books'), findsOneWidget);
      expect(inHero('door to door'), findsOneWidget);
      expect(inHero('Go mode ends by itself at'), findsOneWidget);
      expect(find.byType(JourneySummary), findsOneWidget);
      expect(find.text('Started from Maple Court'), findsOneWidget);
      expect(find.text('Re-plan from here'), findsNothing);

      await tester.tap(find.text('Done'));
      await tester.pumpAndSettle();
      expect(screen.state, GoState.idle);
      expect(goPage, findsNothing);
    });

    testWidgets('End ends go mode with no question, and the screen goes back', (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await tester.tap(find.text('End'));
      await tester.pumpAndSettle();
      expect(screen.state, GoState.idle);
      expect(goPage, findsNothing);
      expect(find.byType(AlertDialog), findsNothing);
    });

    testWidgets('go mode ending by itself takes the screen back', (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(
        tester,
        goTrip(secondRide: false, egress: false),
        from: stopA,
      );
      await screen.until(tester, at(5));
      screen.controller.onBoard();
      screen.controller.gotOff();
      await tester.pumpAndSettle();
      await screen.wait(tester, arrivedTimeout);
      await tester.pumpAndSettle();
      expect(screen.state, GoState.idle);
      expect(goPage, findsNothing);
    });

    testWidgets('the sheet lowered shows the top alone', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      SheetScaffold.controllerOf(tester.element(hero))
          .animateTo(const SheetAnchor.footer());
      await tester.pumpAndSettle();
      expect(inHero('Walk to A').hitTestable(), findsOneWidget);
      expect(find.text("I'm on board").hitTestable(), findsNothing);
      await screen.finish(tester);
    });

    testWidgets('the map draws every ride in its own color at every step, '
        'as directions does', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      List<Object?> colors(String role) => [
        for (final f
            in ((screen.map.geoJson[transitSource]! as Map)['features'] as List)
                .cast<Map>())
          if ((f['properties'] as Map)['role'] == role)
            (f['properties'] as Map)['color'],
      ];
      final journey = journeyGeoJson(goTrip().journey);
      List<Object?> planned(String role) => [
        for (final f in (journey['features']! as List).cast<Map>())
          if ((f['properties'] as Map)['role'] == role)
            (f['properties'] as Map)['color'],
      ];
      void expectAsPlanned() {
        expect(colors('ride'), planned('ride'));
        expect(colors('ride-stop'), planned('ride-stop'));
      }

      // On the way to A, waiting for the 40, and riding it past A1.
      expectAsPlanned();
      expect(screen.map.hasSubject, isTrue);
      await screen.waitAtA(tester);
      expectAsPlanned();
      await screen.until(tester, at(5));
      await screen.board(tester, stopA);
      await screen.until(tester, at(9));
      await screen.send(tester, (stopA1.$1 + 0.0006, stopA1.$2), speed: 8);
      await tester.pump();
      expectAsPlanned();
      await screen.finish(tester);
    });
  });

  testWidgets('states one after another before the rows have settled: each '
      'shows, nothing thrown', (tester) async {
    final screen = GoScreen();
    await screen.open(tester, goTrip(), from: stopA);
    screen.controller.onBoard();
    await tester.pump();
    screen.controller.gotOff();
    await tester.pump();
    await tester.pumpAndSettle();
    expect(screen.state, GoState.transferring);
    expect(inHero('Walk to C'), findsOneWidget);
    await screen.finish(tester);
  });

  group('prompts', () {
    testWidgets(
      'a departure that left: "Left" at the time the rider saw on its '
      'row, the top counting to the next 40, as tall, never Missed',
      (tester) async {
        final screen = GoScreen();
        await screen.open(tester, goTrip(firstRideDelay: 60), from: startPoint);
        await screen.waitAtA(tester);
        await tester.pumpAndSettle();
        final height = tester.getSize(hero).height;
        await screen.until(tester, at(7, 30));
        await screen.send(tester, (stopA.$1, stopA.$2 + 0.0034));
        await tester.pumpAndSettle();
        expect(screen.controller.notices, isEmpty);
        // 9:06 as real-time data had it, not 9:05 as scheduled.
        expect(find.text('Left 9:06 AM'), findsOneWidget);
        expect(tester.widget<ConnectionTile>(_tile('40a')).left, isTrue);
        expect(inHero('Next'), findsOneWidget);
        expect(inHero('arrives in'), findsOneWidget);
        expect(inHero('5 min'), findsOneWidget);
        expect(inHero('9:13 AM'), findsOneWidget);
        expect(find.textContaining('Missed'), findsNothing);
        expect(find.textContaining('leave without you'), findsNothing);
        expect(tester.getSize(hero).height, height);
        expect(screen.chain.rides[0].departureTime, at(6));
        // Boarding, the row is as ever.
        await screen.board(tester, stopA);
        await tester.pumpAndSettle();
        expect(screen.state, GoState.riding);
        expect(find.textContaining('Left 9:'), findsNothing);
        await screen.finish(tester);
      },
    );

    testWidgets('a departure that left with none of its line after it: said '
        'plainly, with Re-plan', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      await screen.until(tester, at(22, 30));
      await screen.send(tester, stopA);
      await tester.pump();
      // While the timetable is looked further ahead, no flash of "No more
      // departures": the top as it was.
      expect(pendingStopDepartures(screen.transit), isNotEmpty);
      expect(find.text('No more departures today'), findsNothing);
      expect(find.textContaining('Left 9:05 AM'), findsNothing);
      // Nothing more on the timetable that day.
      await answerNoStopDepartures(screen.transit, tester.pump);
      await tester.pumpAndSettle();
      expect(inHero('No more departures today'), findsWidgets);
      // On the ride's row, and beside the number in the top.
      expect(inHero('Left 9:05 AM'), findsOneWidget);
      expect(find.text('Left 9:05 AM'), findsNWidgets(2));
      final again = goTrip(access: false);
      screen.planner.answer = again.journey;
      await tester.tap(find.text('Re-plan'));
      await tester.pumpAndSettle();
      expect(screen.planner.fromHereAsked, hasLength(1));
      await screen.finish(tester);
    });

    testWidgets('a departure that left whose later ones could not be looked up: '
        'only that it left, and no Re-plan', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      await screen.until(tester, at(22, 30));
      await screen.send(tester, stopA);
      await tester.pump();
      pendingStopDepartures(screen.transit).single.answer
          .completeError(Exception('no timetable'));
      await tester.pumpAndSettle();
      expect(find.text('No more departures today'), findsNothing);
      expect(inHero('left'), findsOneWidget);
      expect(inHero('Left 9:05 AM'), findsOneWidget);
      expect(inHero('Next'), findsNothing);
      expect(screen.controller.bubble, isNull);
      // No claim in the line under the bar, and nothing to plan again from the
      // itinerary: ending go mode and planning anew is the rider's.
      expect(inHero('Re-plan'), findsNothing);
      expect(find.textContaining('Re-plan'), findsNothing);
      await screen.finish(tester);
    });

    testWidgets('a departure that left with none of its line listed after it: '
        'the next the timetable has later, counted to', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      await screen.until(tester, at(22, 30));
      await screen.send(tester, stopA);
      await tester.pump();
      pendingStopDepartures(screen.transit).single.answer.complete(
        stopDepartures([
          stopDeparture('40d', at(29), route: route40, arrives: at(39)),
        ]),
      );
      await tester.pumpAndSettle();
      expect(inHero('Next'), findsOneWidget);
      expect(find.text('No more departures today'), findsNothing);
      expect(screen.controller.bubble, const GoMinutes(6));
      await screen.finish(tester);
    });

    testWidgets("Still on the 40? answered I'm on it, or I got off", (
      tester,
    ) async {
      for (final answer in ["I'm on it", 'I got off']) {
        final screen = GoScreen();
        await screen.open(tester, goTrip(), from: stopA);
        await screen.until(tester, at(5));
        screen.controller.onBoard();
        await screen.until(tester, at(15));
        // Just before B along the line: off.
        await screen.send(tester, (
          stopB.$1 - 22 / metersPerDegree,
          stopB.$2,
        ), speed: 4);
        expect(screen.state, GoState.transferring);
        // Then on along the 40's line, well past B, like a bus.
        for (var i = 1; i <= 4; i++) {
          await screen.wait(tester, const Duration(seconds: 1));
          await screen.send(tester, (
            stopB.$1 + (230 + 20 * i) / metersPerDegree,
            stopB.$2,
          ), speed: 10);
        }
        await tester.pumpAndSettle();
        expect(inHero('Still on the 40?'), findsOneWidget);
        expect(
          inHero('You passed B, where this trip gets off.'),
          findsOneWidget,
        );
        expect(find.text('Yes'), findsNothing);
        await tester.tap(find.text(answer));
        await tester.pumpAndSettle();
        expect(inHero('Still on the 40?'), findsNothing);
        expect(
          screen.state,
          answer == 'I got off' ? GoState.transferring : GoState.riding,
        );
        await screen.finish(tester);
      }
    });

    testWidgets('On the 40? Change: every line that left, one that goes there '
        're-timed with Undo', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      await screen.until(tester, at(5));
      await screen.board(tester, stopA);
      await tester.pumpAndSettle();
      expect(screen.state, GoState.riding);
      expect(inHero('On the 40?'), findsOneWidget);
      final heroHeight = tester.getSize(hero).height;
      final fold = tester.getRect(
        find.textContaining(RegExp('[Bb]oarded at A')),
      );
      await tester.tap(find.text('Change'));
      await tester.pumpAndSettle();
      expect(find.byType(ChangeLineSheet), findsOneWidget);
      expect(find.text('Which line are you on?'), findsOneWidget);
      expect(find.text('Stops at B'), findsNWidgets(2));
      await tester.tap(find.text('7').last);
      await tester.pumpAndSettle();
      await tester.tap(_sheetChangeLine);
      await tester.pumpAndSettle();
      expect(screen.chain.rides[0].departure!.tripId, '7a');
      expect(inHero('Trip re-timed · arrive'), findsOneWidget);
      // The line under the bar changed in place: nothing under the top moved.
      expect(tester.getSize(hero).height, heroHeight);
      expect(
        tester.getRect(find.textContaining(RegExp('[Bb]oarded at A'))).top,
        fold.top,
      );

      await tester.tap(find.text('Undo'));
      await tester.pumpAndSettle();
      expect(screen.chain.rides[0].departure!.tripId, '40a');
      expect(inHero('Trip re-timed'), findsNothing);
      await screen.finish(tester);
    });

    testWidgets("Change line on the ride's row, for the whole ride: the same "
        'lines and sheet as the card, re-timed with Undo', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      // Said, not noticed: no card asks, but the row offers it.
      await _tap(tester, find.text("I'm on board"));
      expect(screen.state, GoState.riding);
      expect(inHero('On the 40?'), findsNothing);
      // Long into the ride.
      await screen.until(tester, at(12));
      await _tap(tester, find.text('Change line'));
      expect(find.byType(ChangeLineSheet), findsOneWidget);
      expect(find.text('Which line are you on?'), findsOneWidget);
      await tester.tap(find.text('7').last);
      await tester.pumpAndSettle();
      await tester.tap(_sheetChangeLine);
      await tester.pumpAndSettle();
      expect(screen.chain.rides[0].departure!.tripId, '7a');
      expect(inHero('Trip re-timed · arrive'), findsOneWidget);
      await tester.tap(find.text('Undo'));
      await tester.pumpAndSettle();
      expect(screen.chain.rides[0].departure!.tripId, '40a');
      await screen.finish(tester);
    });

    testWidgets('Change line stays on the row once the card has gone', (
      tester,
    ) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.waitAtA(tester);
      await screen.until(tester, at(5));
      await screen.board(tester, stopA);
      await tester.pumpAndSettle();
      expect(inHero('On the 40?'), findsOneWidget);
      screen.controller.dismiss(
        screen.controller.notices.whereType<LineCorrection>().single,
      );
      await tester.pumpAndSettle();
      expect(inHero('On the 40?'), findsNothing);
      await _tap(tester, find.text('Change line'));
      expect(find.byType(ChangeLineSheet), findsOneWidget);
      await screen.finish(tester);
    });

    testWidgets('another departure picked re-times what follows, told with '
        'Undo', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await _tap(tester, _tile('40b'));
      expect(screen.chain.rides[0].departureTime, at(13));
      expect(inHero('Trip re-timed · arrive'), findsOneWidget);
      expect(inHero('13 min'), findsOneWidget);
      await tester.tap(find.text('Undo'));
      await tester.pumpAndSettle();
      expect(screen.chain.rides[0].departureTime, at(5));
      await screen.finish(tester);
    });

    testWidgets('a departure gone is Left, and not picked', (tester) async {
      final screen = GoScreen();
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.until(tester, at(7, 30));
      await tester.pumpAndSettle();
      // The 7 left at 6; the 40 taken stays as it is until a fix says otherwise.
      final seven = tester.widget<ConnectionTile>(_tile('7a'));
      expect(seven.catchable, isFalse);
      expect(seven.left, isTrue);
      expect(find.text('Missed'), findsNothing);
      expect(tester.widget<ConnectionTile>(_tile('40a')).selected, isTrue);
      await screen.finish(tester);
    });

    testWidgets(
      'a plan that comes while a finger is down waits for it to lift',
      (tester) async {
        final screen = GoScreen();
        await screen.open(tester, goTrip(), from: startPoint);
        await screen.send(tester, startPoint);
        final reply = screen.planner.fromHereReply = Completer();
        unawaited(screen.controller.replan());
        await tester.pump();
        final finger = await tester.startGesture(tester.getCenter(hero));
        final again = goTrip(access: false);
        reply.complete(again.journey);
        await tester.pump();
        expect(screen.chain.journey, isNot(same(again.journey)));
        await finger.up();
        await tester.pump();
        expect(screen.chain.journey, same(again.journey));
        await screen.finish(tester);
      },
    );

    testWidgets('Directions opens turn-by-turn for the walk, over the screen', (
      tester,
    ) async {
      final screen = GoScreen();
      screen.routes.immediatelyBy[TravelMode.walking] = [
        fakeRoute(const [
          [-122.330, 47.600],
          [-122.330, 47.602],
        ]),
      ];
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.send(tester, startPoint);
      await tester.tap(find.text('Directions').first);
      await tester.pumpAndSettle();
      expect(screen.navigation.state, isNot(NavigationState.idle));
      expect(find.byType(NavigationPage), findsOneWidget);
      expect(screen.state, GoState.transferring);
      unawaited(screen.navigation.end());
      await tester.pumpAndSettle();
      expect(goPage, findsOneWidget);
      await screen.finish(tester);
    });
  });

  group('turn-by-turn for a leg on the streets', () {
    void walkRoute(GoScreen screen) =>
        screen.routes.immediatelyBy[TravelMode.walking] = [
          fakeRoute(const [
            [-122.330, 47.600],
            [-122.330, 47.602],
          ]),
        ];

    testWidgets(
      "closes as go mode reaches the boarding stop, back to go mode's "
      'screen',
      (tester) async {
        final screen = GoScreen();
        walkRoute(screen);
        await screen.open(tester, goTrip(), from: startPoint);
        await screen.send(tester, startPoint);
        await tester.tap(find.text('Directions').first);
        await tester.pumpAndSettle();
        expect(find.byType(NavigationPage), findsOneWidget);
        // Near the stop, but not at it by go mode's rule: turn-by-turn goes on.
        await screen.send(tester, (stopA.$1 - 100 / metersPerDegree, stopA.$2));
        await tester.pumpAndSettle();
        expect(screen.state, GoState.transferring);
        expect(find.byType(NavigationPage), findsOneWidget);
        await screen.send(tester, stopA);
        await tester.pumpAndSettle();
        expect(screen.state, GoState.waiting);
        expect(screen.navigation.state, NavigationState.idle);
        expect(find.byType(NavigationPage), findsNothing);
        expect(goPage, findsOneWidget);
        await screen.finish(tester);
      },
    );

    testWidgets(
      'for a walk after the ride, only once the rider is on it: none while '
      'riding; then it closes at the next stop',
      (tester) async {
        final screen = GoScreen();
        walkRoute(screen);
        await screen.open(tester, goTrip(), from: startPoint);
        await screen.waitAtA(tester);
        screen.controller.onBoard();
        await tester.pumpAndSettle();
        expect(screen.state, GoState.riding);
        SheetScaffold.controllerOf(tester.element(hero))
            .animateTo(const SheetAnchor.full());
        await tester.pumpAndSettle();
        // The walk to C is listed, without Directions.
        expect(find.text('Walk 3 min'), findsWidgets);
        expect(find.text('Directions'), findsNothing);
        screen.controller.gotOff();
        await tester.pumpAndSettle();
        expect(screen.state, GoState.transferring);
        await _tap(tester, find.text('Directions'));
        expect(screen.navigation.state, isNot(NavigationState.idle));
        expect(find.byType(NavigationPage), findsOneWidget);
        await screen.send(tester, stopC);
        await tester.pumpAndSettle();
        expect(screen.state, GoState.waiting);
        expect(find.byType(NavigationPage), findsNothing);
        expect(goPage, findsOneWidget);
        await screen.finish(tester);
      },
    );

    testWidgets(
      'go mode ended under turn-by-turn that goes on: once it closes, '
      "go mode's screen too",
      (tester) async {
        final screen = GoScreen();
        walkRoute(screen);
        await screen.open(tester, goTrip(), from: startPoint);
        await screen.send(tester, startPoint);
        await tester.tap(find.text('Directions'));
        await tester.pumpAndSettle();
        expect(find.byType(NavigationPage), findsOneWidget);
        // Planned again, turn-by-turn carries on to where it was going.
        screen.planner.answer = goTrip(access: false).journey;
        await screen.controller.replan();
        await tester.pumpAndSettle();
        unawaited(screen.controller.end());
        await tester.pumpAndSettle();
        expect(screen.state, GoState.idle);
        expect(find.byType(NavigationPage), findsOneWidget);
        unawaited(screen.navigation.end());
        await tester.pumpAndSettle();
        expect(find.byType(NavigationPage), findsNothing);
        expect(goPage, findsNothing);
      },
    );

    testWidgets("isn't started for a leg the rider isn't on", (tester) async {
      final screen = GoScreen();
      walkRoute(screen);
      await screen.open(tester, goTrip(), from: startPoint);
      await screen.send(tester, startPoint);
      expect(screen.state, GoState.transferring);
      expect(screen.controller.leg, 0);
      final directions = GoScope.of(tester.element(goPage)).directions;
      final legs = screen.chain.journey.legs;
      // The walk from B to C, after the 40.
      final transfer = legs.indexWhere(
        (l) => l is StreetLeg && l.kind == StreetLegKind.transfer,
      );
      expect(await directions.start(transfer), isFalse);
      expect(await directions.start(legs.length - 1), isFalse);
      expect(screen.routes.asked, isEmpty);
      expect(screen.navigation.state, NavigationState.idle);
      await screen.finish(tester);
    });

    testWidgets(
      "from the leg's start when the rider's last fix is too old to say where "
      'they are',
      (tester) async {
        final screen = GoScreen();
        walkRoute(screen);
        await screen.open(tester, goTrip(), from: startPoint);
        await screen.waitAtA(tester);
        await screen.board(tester, stopA);
        await tester.pumpAndSettle();
        expect(screen.state, GoState.riding);
        screen.controller.gotOff();
        await tester.pumpAndSettle();
        expect(screen.state, GoState.transferring);
        // No fix since boarding, as underground.
        await screen.wait(tester, freshFix * 3);
        await _tap(tester, find.text('Directions'));
        expect(screen.routes.asked.last.from, LngLat(stopB.$2, stopB.$1));
        unawaited(screen.navigation.end());
        await tester.pumpAndSettle();
        // With a fresh fix, from where the rider is.
        final here = (stopB.$1, stopB.$2 + 0.001);
        await screen.send(tester, here);
        await tester.pumpAndSettle();
        await _tap(tester, find.text('Directions'));
        expect(screen.routes.asked.last.from, LngLat(here.$2, here.$1));
        unawaited(screen.navigation.end());
        await tester.pumpAndSettle();
        await screen.finish(tester);
      },
    );

    testWidgets('from outside go mode\'s screen, as the notification\'s '
        'Directions opens it: over go mode\'s screen, once', (tester) async {
      final screen = GoScreen();
      walkRoute(screen);
      await screen.open(tester, goTrip(), from: startPoint);
      screen.router.go('/');
      await tester.pumpAndSettle();
      final directions = GoScope.of(tester.element(find.byType(Scaffold).first))
          .directions;
      openGoDirections(screen.router, directions);
      await tester.pumpAndSettle();
      expect(find.byType(NavigationPage), findsOneWidget);
      expect(directions.leg, 0);
      expect(screen.router.state.uri.path, goNavigationLocation);
      // Asked again while it shows: as it is.
      openGoDirections(screen.router, directions);
      await tester.pumpAndSettle();
      expect(find.byType(NavigationPage, skipOffstage: false), findsOneWidget);
      expect(find.byType(GoPage, skipOffstage: false), findsOneWidget);
      // Back: go mode's screen, turn-by-turn ended as back ends it.
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(goPage, findsOneWidget);
      await screen.finish(tester);
    });
  });

  group('the boarding dialog', () {
    for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
      testWidgets('names the departure assumed, with Change line and Go, and '
          'Not now on iOS alone, on ${platform.name}', (tester) async {
        final trip = goTrip();
        final choice = ConnectionChain(trip.journey).rides.first;
        BoardedAnswer? answer;
        var answered = false;
        await tester.pumpWidget(
          MaterialApp(
            theme: ThemeData(platform: platform),
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            home: Builder(
              builder: (context) => TextButton(
                onPressed: () async {
                  answer = await showBoardedDialog(
                    context,
                    choice: choice,
                    utcOffset: null,
                  );
                  answered = true;
                },
                child: const Text('open'),
              ),
            ),
          ),
        );
        for (final (label, expected) in [
          ('Go', BoardedAnswer.go),
          ('Change line', BoardedAnswer.changeLine),
        ]) {
          answered = false;
          await tester.tap(find.text('open'));
          await tester.pumpAndSettle();
          expect(find.text('Looks like you boarded the 40'), findsOneWidget);
          expect(find.textContaining('To North, from A at'), findsOneWidget);
          await tester.tap(find.text(label));
          await tester.pumpAndSettle();
          expect(answered, isTrue);
          expect(answer, expected);
        }
        if (platform == TargetPlatform.iOS) {
          expect(find.byType(CupertinoButton), findsNothing);
        }
        // Not now, iOS's way to back out, answers nothing; elsewhere there's none.
        answered = false;
        await tester.tap(find.text('open'));
        await tester.pumpAndSettle();
        if (platform == TargetPlatform.iOS) {
          await tester.tap(find.text('Not now'));
          await tester.pumpAndSettle();
          expect(answered, isTrue);
          expect(answer, isNull);
        } else {
          expect(find.text('Not now'), findsNothing);
        }
      });
    }
  });

  group('text scales', () {
    for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
      for (final scale in _scales) {
        testWidgets('nothing cut off, one height in every state but '
            'waiting\'s shorter one, at $scale× on ${platform.name}', (
          tester,
        ) async {
          final screen = GoScreen();
          await screen.open(
            tester,
            goTrip(),
            from: startPoint,
            scale: scale,
            platform: platform,
            size: const Size(390, 844),
          );
          final heights = <double>{};
          void check(String state) {
            _expectNoTextCutOff(tester, state);
            final height = tester.getSize(hero).height;
            final metrics = GoHeroMetrics.of(tester.element(hero));
            expect(
              height,
              metrics.heightFor(screen.state),
              reason: '$state: as tall as its state',
            );
            if (screen.state != GoState.waiting) heights.add(height);
          }

          check('transferring');
          await screen.waitAtA(tester);
          await tester.pumpAndSettle();
          check('waiting');
          await screen.until(tester, at(6, 30));
          await screen.send(tester, (stopA.$1, stopA.$2 + 0.0006));
          await tester.pumpAndSettle();
          check('left');
          screen.controller.onBoard();
          await tester.pumpAndSettle();
          check('riding');
          screen.controller.gotOff();
          await tester.pumpAndSettle();
          check('transferring again');
          expect(heights, hasLength(1));
          expect(heights.single, GoHeroMetrics.of(tester.element(hero)).height);
          await screen.finish(tester);
        });
      }
    }
  });

  group('themes', () {
    for (final brightness in Brightness.values) {
      for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
        testWidgets('${brightness.name} on ${platform.name}', (tester) async {
          final screen = GoScreen();
          await screen.open(
            tester,
            goTrip(),
            from: startPoint,
            platform: platform,
            brightness: brightness,
          );
          expect(Theme.of(tester.element(hero)).brightness, brightness);
          expect(inHero('Walk to A'), findsOneWidget);
          final end = find.ancestor(
            of: find.text('End'),
            matching: find.byWidgetPredicate(
              (w) => w is CupertinoButton || w is OutlinedButton,
            ),
          );
          expect(
            tester.widget(end),
            platform == TargetPlatform.iOS
                ? isA<CupertinoButton>()
                : isA<OutlinedButton>(),
          );
          await screen.finish(tester);
        });
      }
    }
  });
}
