import 'dart:ui' show SemanticsAction;

import 'package:cardinal/directions/trip_card.dart';
import 'package:cardinal/home/navigation_bar.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/ui/glass.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoSearchTextField;
import 'package:flutter/services.dart' show EventChannel;
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:liquid_glass_renderer/liquid_glass_renderer.dart';
import 'package:material_ui/material_ui.dart';

import '../directions/directions_page_test.dart' show best, destination, here;
import '../fakes/fake_app.dart';
import '../fakes/fake_location.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_transit.dart';

/// A VoiceOver activation, which bypasses pointer hit testing.
void _button(WidgetTester tester, String label, {bool activate = false}) {
  final finder = find.bySemanticsLabel(label);
  final node = tester.getSemantics(finder);
  expect(node.flagsCollection.isButton, isTrue, reason: label);
  expect(
    node.getSemanticsData().hasAction(SemanticsAction.tap),
    isTrue,
    reason: label,
  );
  if (activate) node.owner!.performAction(node.id, SemanticsAction.tap);
}

Future<GoRouter> _openPlace(
  WidgetTester tester, {
  Size size = appScreen,
}) async {
  final store = fakeStore();
  await store.places.put(destination);
  return pumpFakeApp(
    tester,
    platform: TargetPlatform.iOS,
    store: store,
    size: size,
    location: placeLocation(destination.id),
    locationSource: FakeLocation(now: here),
    routes: FakeRoutes(immediately: [best]),
    transit: FakeTransit(immediately: fakePlan(journeys: 2)),
  );
}

void main() {
  testWidgets(
    'Reduce Transparency changes live, independently of high contrast',
    (tester) async {
      const channel = EventChannel('cardinal/display/reduceTransparency');
      final messenger = tester.binding.defaultBinaryMessenger;
      late MockStreamHandlerEventSink settings;
      messenger.setMockStreamHandler(
        channel,
        MockStreamHandler.inline(
          onListen: (_, events) {
            settings = events;
          },
        ),
      );
      addTearDown(() => messenger.setMockStreamHandler(channel, null));
      Future<void> show({bool highContrast = false}) => tester.pumpWidget(
        GlassPreferences(
          child: MaterialApp(
            theme: appTheme(Brightness.light, platform: TargetPlatform.iOS),
            home: MediaQuery(
              data: MediaQueryData(highContrast: highContrast),
              child: const GlassSurface(child: SizedBox.square(dimension: 44)),
            ),
          ),
        ),
      );

      await show();
      expect(find.byType(LiquidGlass), findsNothing);
      settings.success(false);
      await tester.pumpAndSettle();
      expect(find.byType(LiquidGlass), findsOneWidget);
      settings.success(true);
      await tester.pumpAndSettle();
      expect(find.byType(LiquidGlass), findsNothing);
      await show(highContrast: true);
      settings.success(false);
      await tester.pumpAndSettle();
      expect(find.byType(LiquidGlass), findsNothing);
      await show();
      await tester.pumpAndSettle();
      expect(find.byType(LiquidGlass), findsOneWidget);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.iOS),
  );

  testWidgets('Swap has no semantic action with a missing endpoint', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        theme: appTheme(Brightness.light, platform: TargetPlatform.iOS),
        home: Scaffold(
          body: TripCard(
            from: null,
            to: null,
            onEdit: (_) {},
            onClose: () {},
            onSwap: null,
          ),
        ),
      ),
    );
    final swap = tester.getSemantics(
      find.bySemanticsLabel('Swap start and destination'),
    );
    expect(swap.getSemanticsData().hasAction(SemanticsAction.tap), isFalse);
  });

  testWidgets('iOS map controls and page tabs are actionable', (tester) async {
    final router = await pumpFakeApp(
      tester,
      platform: TargetPlatform.iOS,
      mapButtons: true,
      settingsButton: true,
    );
    for (final label in [
      'Settings',
      'Map layers',
      'My location',
      'Offline',
      'Transit',
    ]) {
      _button(tester, label);
    }
    final search = find.descendant(
      of: find.byType(AppNavigationBar),
      matching: find.bySemanticsLabel('Search'),
    );
    expect(
      tester
          .getSemantics(search)
          .getSemanticsData()
          .hasAction(SemanticsAction.tap),
      isTrue,
    );
    _button(tester, 'My Maps', activate: true);
    await tester.pumpAndSettle();
    expect(router.state.uri.path, '/saved');
    _button(tester, 'More options');
  });

  testWidgets('VoiceOver can open directions and end a trip on iOS', (
    tester,
  ) async {
    final router = await _openPlace(tester);
    _button(tester, 'Save');
    _button(tester, 'Close');
    _button(tester, 'Directions', activate: true);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 500));
    await tester.pumpAndSettle();
    _button(tester, 'Close');
    _button(tester, 'Swap start and destination');
    await tester.tap(find.text('Start'));
    await tester.pumpAndSettle();
    _button(tester, 'Mute');
    _button(tester, 'End', activate: true);
    await tester.pumpAndSettle();
    expect(router.state.uri.toString(), placeLocation(destination.id));
  });

  for (final endpoint in [false, true]) {
    testWidgets(
      '${endpoint ? 'Endpoint' : 'Home'} search fits a line of Dynamic Type with the keyboard up',
      (tester) async {
        addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
        const size = Size(320, 640);
        final field = find.byType(CupertinoSearchTextField);
        if (endpoint) {
          await _openPlace(tester, size: size);
          await tester.tap(find.text('Directions'));
          await tester.pumpAndSettle();
          await tester.tap(find.text(destination.name!).last);
          await tester.pumpAndSettle();
        } else {
          await pumpFakeApp(tester, platform: TargetPlatform.iOS, size: size);
        }
        tester.platformDispatcher.textScaleFactorTestValue = 53 / 17;
        await tester.pumpAndSettle();
        await tester.tap(field);
        tester.view.viewInsets = const FakeViewPadding(bottom: 450);
        await tester.pumpAndSettle();
        await tester.enterText(field, 'Seattle');
        await tester.pumpAndSettle();
        final editable = tester
            .state<EditableTextState>(find.byType(EditableText))
            .renderEditable;
        expect(
          editable.size.height,
          greaterThanOrEqualTo(editable.preferredLineHeight),
        );
        expect(editable.size.width, greaterThan(editable.preferredLineHeight));
        _button(tester, 'Clear', activate: true);
        await tester.pumpAndSettle();
        expect(find.text('Seattle'), findsNothing);
        await tester.tap(find.text('Cancel'));
        await tester.pumpAndSettle();
        expect(find.text('Cancel'), findsNothing);
      },
    );
  }
}
