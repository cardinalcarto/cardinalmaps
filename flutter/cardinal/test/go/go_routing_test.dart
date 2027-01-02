import 'dart:async';

import 'package:cardinal/directions/directions_page.dart';
import 'package:cardinal/directions/journey_list.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_details.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/directions/trip_details_page.dart';
import 'package:cardinal/go/go_controller.dart';
import 'package:cardinal/go/go_page.dart';
import 'package:cardinal/go/go_start.dart';
import 'package:cardinal/map/route_layer.dart';
import 'package:cardinal/navigation/navigation_scope.dart';
import 'package:cardinal/navigation/shared_fixes.dart';
import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../directions/picker_harness.dart';
import '../fakes/fake_location.dart';
import '../fakes/fake_navigation.dart';
import '../fakes/fake_transit.dart';
import 'go_fakes.dart';

/// Directions over fakes, with go mode on the same transit source.
Picker _picker() {
  final picker = Picker()
    ..transit.immediately = fakePlan(journeys: 3, tags: ['a', 'b', 'c']);
  picker.go = GoController(
    location: SharedFixes(FakeNavigationLocation()),
    planner: FakePlanner(),
    source: picker.transit,
    clock: () => picker.now,
  );
  return picker;
}

Future<GoRouter> _openTransit(WidgetTester tester, Picker picker) async {
  // Before the fake plans' departures.
  picker.now = DateTime.fromMillisecondsSinceEpoch(fakeStart * 1000);
  final router = await picker.open(tester);
  await showMode(tester, TravelMode.transit);
  return router;
}

/// Directions to the place again, from its card, as the rider opens them while go
/// mode runs.
Future<void> _directionsAgain(
  WidgetTester tester,
  Picker picker,
  GoRouter router,
) async {
  unawaited(router.push(directionsLocation(destination.id)));
  await tester.pumpAndSettle();
  await showMode(tester, TravelMode.transit);
}

/// Go on the list: go mode's screen, in place of directions.
Future<void> _goOnList(WidgetTester tester) async {
  await tester.tap(_inFooter('Go'));
  await tester.pumpAndSettle();
  expect(find.byType(GoPage), findsOneWidget);
  expect(find.byType(DirectionsPage), findsNothing);
}

/// The colors of the rides [geojson] draws, a transit layer's.
Set<Object?> _rideColors(Object geojson) => {
  for (final f in ((geojson as Map)['features'] as List).cast<Map>())
    if ((f['properties'] as Map)['role'] == 'ride')
      (f['properties'] as Map)['color'],
};

/// Whether [geojson], a route layer's, has the destination's pin.
bool _hasPin(Object geojson) => ((geojson as Map)['features'] as List)
    .cast<Map>()
    .any((f) => (f['properties'] as Map)['role'] == 'pin');

Finder _inFooter(String label) =>
    find.descendant(of: footer, matching: find.text(label));

Finder get _tripDetailsGo => find.descendant(
  of: find.byType(TripDetailsPage),
  matching: find.text('Go'),
);

/// Selects the [n]th journey of the list, the sheet up so the row is clear of the
/// buttons.
Future<void> _select(WidgetTester tester, int n) async {
  await moveTo(tester, const SheetAnchor.full());
  await tester.tap(find.byType(JourneyRow).at(n).hitTestable());
  await tester.pumpAndSettle();
  await moveTo(tester, headerAnchor);
}

Future<void> _end(WidgetTester tester, Picker picker) async {
  unawaited(picker.go!.end());
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('approximate location leaves the timetable open and Go idle', (
    tester,
  ) async {
    final picker = _picker()
      ..now = DateTime.fromMillisecondsSinceEpoch(fakeStart * 1000);
    await picker.open(
      tester,
      location: FakeLocation(now: here, precise: false),
    );
    await showMode(tester, TravelMode.transit);
    await tester.tap(_inFooter('Go'));
    await tester.pumpAndSettle();
    expect(find.text('Precise location needed'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(picker.go!.state, GoState.idle);
    expect(_inFooter('Go'), findsOneWidget);
  });

  testWidgets('Go on the list follows the selected journey, its screen in '
      "place of directions; Back goes to the place's card", (tester) async {
    final picker = _picker();
    await _openTransit(tester, picker);
    await _goOnList(tester);
    final go = picker.go!;
    expect(go.state, isNot(GoState.idle));
    expect(go.follows(picker.transit.immediately!.journeys.first), isTrue);
    expect(go.destinationName, 'Museum of Flight');
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    expect(find.byType(DirectionsPage), findsNothing);
    expect(find.byType(PlacePage), findsOneWidget);
    expect(go.state, isNot(GoState.idle));
    await _end(tester, picker);
  });

  testWidgets(
    'Go on Trip details follows its journey, with its departures, its screen '
    "in place of directions and Trip details; Back goes to the place's card",
    (tester) async {
      final picker = _picker();
      await _openTransit(tester, picker);
      await tester.tap(_inFooter('Trip details'));
      await tester.pumpAndSettle();
      // Another departure of the first ride chosen in Trip details.
      final tiles = find.byType(ConnectionTile);
      await tester.ensureVisible(tiles.at(1));
      await tester.pumpAndSettle();
      await tester.tap(tiles.at(1));
      await tester.pumpAndSettle();
      final chosen = tester
          .widget<JourneyItinerary>(find.byType(JourneyItinerary))
          .chain
          .rides
          .first
          .departure;
      await tester.tap(_tripDetailsGo);
      await tester.pumpAndSettle();
      final go = picker.go!;
      expect(find.byType(GoPage), findsOneWidget);
      expect(find.byType(TripDetailsPage), findsNothing);
      expect(find.byType(DirectionsPage), findsNothing);
      expect(go.chain!.rides.first.departure?.tripId, chosen?.tripId);
      expect(go.chain!.now, isNull);
      // Directions and Trip details leaving after go mode drew leave its drawing be.
      expect(_rideColors(picker.map.geoJson[transitSource]!), isNotEmpty);
      expect(_hasPin(picker.map.geoJson[routeSource]!), isTrue);
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(find.byType(PlacePage), findsOneWidget);
      expect(find.byType(DirectionsPage), findsNothing);
      await _end(tester, picker);
    },
  );

  testWidgets('the map: go mode draws its journey and pin, which directions '
      'leaving after it never clears, and clears them as it closes', (
    tester,
  ) async {
    final picker = _picker();
    await _openTransit(tester, picker);
    await _goOnList(tester);
    final map = picker.map;
    expect(_rideColors(map.geoJson[transitSource]!), isNotEmpty);
    expect(_hasPin(map.geoJson[routeSource]!), isTrue);
    await _end(tester, picker);
    expect(find.byType(GoPage), findsNothing);
    expect(_rideColors(map.geoJson[transitSource]!), isEmpty);
    expect(_hasPin(map.geoJson[routeSource]!), isFalse);
  });

  testWidgets(
    "directions under go mode's screen, as the bubble opens it, never "
    'draws on the map nor plans transit again; back on top, it does',
    (tester) async {
      final picker = _picker();
      final router = await _openTransit(tester, picker);
      await _goOnList(tester);
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      await _directionsAgain(tester, picker, router);
      showGoScreen(router);
      await tester.pumpAndSettle();
      expect(find.byType(GoPage), findsOneWidget);
      final going = _rideColors(picker.map.geoJson[transitSource]!);
      expect(going, isNotEmpty);
      final from = picker.map.written.length;
      // A plan with other lines comes, time goes by, and turn-by-turn shows.
      picker.transit.immediately = TransitPlan.fromJson(connectionsPlanJson());
      final asked = picker.transit.asked.length;
      for (var i = 0; i < 4; i++) {
        picker.now = picker.now.add(transitRefresh);
        await tester.pump(transitRefresh);
      }
      final hide = NavigationScope.of(tester.element(find.byType(GoPage)))
          .screen
          .show();
      await tester.pump();
      final drawn = [
        for (final w in picker.map.written.skip(from))
          if (w.source == transitSource) _rideColors(w.geojson),
      ];
      expect(
        drawn.every((colors) => colors.isNotEmpty && going.containsAll(colors)),
        isTrue,
        reason: "go mode's journey, and only it: $going, drawn $drawn",
      );
      expect(picker.transit.asked, hasLength(asked));
      hide();
      final angles = picker.map.subjectAngles.length;
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(find.byType(DirectionsPage), findsOneWidget);
      // Turn-by-turn left the map to come back flat, on directions' journey.
      expect(
        picker.map.subjectAngles.skip(angles),
        contains((bearing: 0.0, pitch: 0.0)),
      );
      // Its plan two minutes old: planned again at once.
      await tester.pump();
      expect(picker.transit.asked.length, greaterThan(asked));
      await _end(tester, picker);
    },
  );

  testWidgets("go mode's screen over Trip details, as the bubble opens it, "
      'covers directions all the same', (tester) async {
    final picker = _picker();
    final router = await _openTransit(tester, picker);
    await _goOnList(tester);
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    await _directionsAgain(tester, picker, router);
    await tester.tap(_inFooter('Trip details'));
    await tester.pumpAndSettle();
    expect(find.byType(TripDetailsPage), findsOneWidget);
    showGoScreen(router);
    await tester.pumpAndSettle();
    expect(find.byType(GoPage), findsOneWidget);
    final going = _rideColors(picker.map.geoJson[transitSource]!);
    final from = picker.map.written.length;
    final subjects = picker.map.subjectsSet;
    picker.transit.immediately = TransitPlan.fromJson(connectionsPlanJson());
    final asked = picker.transit.asked.length;
    for (var i = 0; i < 4; i++) {
      picker.now = picker.now.add(transitRefresh);
      await tester.pump(transitRefresh);
    }
    final drawn = [
      for (final w in picker.map.written.skip(from))
        if (w.source == transitSource) _rideColors(w.geojson),
    ];
    expect(
      drawn.every((colors) => colors.isNotEmpty && going.containsAll(colors)),
      isTrue,
      reason: "go mode's journey, and only it: $going, drawn $drawn",
    );
    expect(picker.transit.asked, hasLength(asked));
    expect(picker.map.subjectsSet, subjects);
    await _end(tester, picker);
  });

  testWidgets("covered by go mode's screen, directions' callouts go with its "
      'routes, and come back with them', (tester) async {
    final picker = _picker();
    final router = await _openTransit(tester, picker);
    await _goOnList(tester);
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    await _directionsAgain(tester, picker, router);
    await showMode(tester, TravelMode.driving);
    await tester.pumpAndSettle(const Duration(seconds: 1));
    List<Object?> callouts() =>
        ((picker.map.geoJson[routeCalloutSource]! as Map)['features'] as List);
    expect(callouts(), isNotEmpty);
    showGoScreen(router);
    await tester.pumpAndSettle();
    expect(find.byType(GoPage), findsOneWidget);
    expect(callouts(), isEmpty);
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle(const Duration(seconds: 1));
    expect(find.byType(DirectionsPage), findsOneWidget);
    expect(callouts(), isNotEmpty);
    await _end(tester, picker);
  });

  testWidgets("a place over go mode's screen has the map; Go on the journey "
      "followed from its directions goes back to the one go screen", (
    tester,
  ) async {
    final picker = _picker();
    final router = await _openTransit(tester, picker);
    await _goOnList(tester);
    unawaited(router.push(placeLocation(destination.id)));
    await tester.pumpAndSettle();
    expect(_rideColors(picker.map.geoJson[transitSource]!), isEmpty);
    await _directionsAgain(tester, picker, router);
    await tester.tap(_inFooter('Go'));
    await tester.pumpAndSettle();
    expect(find.byType(GoPage, skipOffstage: false), findsOneWidget);
    expect(find.byType(DirectionsPage, skipOffstage: false), findsNothing);
    expect(_rideColors(picker.map.geoJson[transitSource]!), isNotEmpty);
    expect(_hasPin(picker.map.geoJson[routeSource]!), isTrue);
    await _end(tester, picker);
  });

  testWidgets('Trip details of the journey go mode follows opens as any '
      "other's", (tester) async {
    final picker = _picker();
    final router = await _openTransit(tester, picker);
    await _goOnList(tester);
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    await _directionsAgain(tester, picker, router);
    expect(
      picker.go!.follows(picker.transit.immediately!.journeys.first),
      isTrue,
    );
    await tester.tap(_inFooter('Trip details'));
    await tester.pumpAndSettle();
    expect(find.byType(TripDetailsPage), findsOneWidget);
    expect(find.byType(GoPage), findsNothing);
    await _end(tester, picker);
  });

  testWidgets(
    'Go on another journey asks first: Cancel keeps the trip; End and '
    'start follows the other',
    (tester) async {
      final picker = _picker();
      final router = await _openTransit(tester, picker);
      final journeys = picker.transit.immediately!.journeys;
      await _goOnList(tester);
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      await _directionsAgain(tester, picker, router);
      await _select(tester, 1);

      await tester.tap(_inFooter('Go'));
      await tester.pumpAndSettle();
      expect(
        find.text('End your current trip and start this one?'),
        findsOneWidget,
      );
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      final go = picker.go!;
      expect(go.follows(journeys[0]), isTrue);
      expect(find.byType(GoPage), findsNothing);

      await tester.tap(_inFooter('Go'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('End and start'));
      await tester.pumpAndSettle();
      expect(go.follows(journeys[1]), isTrue);
      expect(find.byType(GoPage), findsOneWidget);
      expect(find.byType(DirectionsPage), findsNothing);
      await _end(tester, picker);
    },
  );

  testWidgets('Go on the journey go mode follows opens its screen, asking '
      'nothing', (tester) async {
    final picker = _picker();
    final router = await _openTransit(tester, picker);
    await _goOnList(tester);
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    await _directionsAgain(tester, picker, router);
    await tester.tap(_inFooter('Go'));
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsNothing);
    expect(find.byType(GoPage), findsOneWidget);
    expect(find.byType(DirectionsPage), findsNothing);
    await _end(tester, picker);
  });
}
