import 'dart:async';

import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/routes.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import 'fakes/fake_navigation.dart';
import 'fakes/fake_routes.dart';

void main() {
  testWidgets(
    'a drive from the car opens on the next phone frame only if still active',
    (tester) async {
      final router = GoRouter(
        routes: [
          GoRoute(path: '/', builder: (_, _) => const Text('home')),
          GoRoute(
            path: carNavigationLocation,
            builder: (_, _) => const Text('driving'),
          ),
        ],
      );
      addTearDown(router.dispose);
      final controller = fakeNavigationController();
      addTearDown(controller.dispose);
      await tester.pumpWidget(MaterialApp.router(routerConfig: router));
      void drive() {
        controller.start(
          route: fakeRoute([
            [1.5, 42.5],
            [1.6, 42.5],
          ]),
          mode: TravelMode.driving,
          wheelchair: false,
        );
        showCarNavigation(router, controller);
      }

      drive();
      unawaited(controller.end());
      await tester.pumpAndSettle();
      expect(find.text('home'), findsOneWidget);
      drive();
      await tester.pumpAndSettle();
      expect(find.text('driving'), findsOneWidget);
      openPlaceFromMap(router, 'poi:1');
      await tester.pumpAndSettle();
      expect(find.text('driving'), findsOneWidget);
      unawaited(controller.end());
      await tester.pumpAndSettle();
    },
  );

  testWidgets('tapping places on the map keeps one card, and back goes home', (
    tester,
  ) async {
    final shown = <String>[];
    final router = GoRouter(
      routes: [
        GoRoute(
          path: '/',
          builder: (context, state) => const Text('home'),
          routes: [
            GoRoute(
              path: 'place/:id',
              builder: (context, state) {
                shown.add(state.pathParameters['id']!);
                return Text(state.pathParameters['id']!);
              },
            ),
          ],
        ),
      ],
    );
    addTearDown(router.dispose);
    await tester.pumpWidget(MaterialApp.router(routerConfig: router));

    openPlaceFromMap(router, 'poi:1');
    await tester.pumpAndSettle();
    expect(find.text('poi:1'), findsOneWidget);

    openPlaceFromMap(router, 'poi:2');
    await tester.pumpAndSettle();
    expect(find.text('poi:2'), findsOneWidget);
    expect(find.text('poi:1'), findsNothing);

    // The one showing, again: nothing changes.
    openPlaceFromMap(router, 'poi:2');
    await tester.pumpAndSettle();
    expect(find.text('poi:2'), findsOneWidget);

    router.pop();
    await tester.pumpAndSettle();
    expect(find.text('home'), findsOneWidget);
    expect(router.canPop(), isFalse);
  });

  for (final id in [
    'poi:97175',
    'wof:101730401',
    'osm:way/12903132',
    'local:7083948262915487',
  ]) {
    testWidgets('the place route gets back $id', (tester) async {
      String? routed;
      final router = GoRouter(
        routes: [
          GoRoute(path: '/', builder: (context, state) => const SizedBox()),
          GoRoute(
            path: '/place/:id',
            builder: (context, state) {
              routed = state.pathParameters['id'];
              return const SizedBox();
            },
          ),
        ],
      );
      addTearDown(router.dispose);
      await tester.pumpWidget(MaterialApp.router(routerConfig: router));
      router.push(placeLocation(id));
      await tester.pumpAndSettle();
      expect(routed, id);
    });
  }
}
