import 'dart:io';

import 'package:cardinal/developer/developer_mode.dart';
import 'package:cardinal/developer/session_logs.dart';
import 'package:cardinal/developer/session_logs_page.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/routes.dart' show settingsRoute;
import 'package:cardinal/settings/settings_page.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/adaptive.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:package_info_plus/package_info_plus.dart';

import '../fakes/fake_app.dart';

/// A sharer that's never asked: these tests don't share.
class _NoSharer implements SessionLogSharer {
  @override
  Future<void> share(String path, {Rect? origin}) async =>
      throw StateError('not shared here');
}

void main() {
  setUp(
    () => PackageInfo.setMockInitialValues(
      appName: 'Cardinal Maps',
      packageName: 'com.cardinalcarto.cardinal',
      version: '0.2.0',
      buildNumber: '2',
      buildSignature: '',
    ),
  );

  /// Settings, pushed over a blank page as the app pushes it, with [store]'s settings
  /// and no session logs.
  Future<GoRouter> pumpSettings(
    WidgetTester tester,
    Store store, {
    TargetPlatform? platform,
  }) async {
    // Tall enough for every section.
    tester.view
      ..physicalSize = const Size(400, 1400) * 2
      ..devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    final router = GoRouter(
      routes: [
        GoRoute(path: '/', builder: (context, state) => const SizedBox()),
        settingsRoute(),
      ],
    );
    addTearDown(router.dispose);
    await tester.pumpWidget(
      PremiumScope(
        entitlements: Entitlements(const NoPurchases()),
        child: OfflineModeScope(
          mode: OfflineMode.fixed(false),
          child: StoreScope(
            store: store,
            child: SessionLogsScope(
              logs: SessionLogs(
                directory: () async => Directory('/logs'),
                sharer: _NoSharer(),
                lister: (_) async => const [],
              ),
              child: MaterialApp.router(
                theme: platform == null
                    ? null
                    : appTheme(Brightness.light, platform: platform),
                routerConfig: router,
              ),
            ),
          ),
        ),
      ),
    );
    router.push(settingsLocation);
    await tester.pumpAndSettle();
    return router;
  }

  /// Lets the last toast go by itself.
  Future<void> toastsGone(WidgetTester tester) async {
    await tester.pump(const Duration(seconds: 5));
    await tester.pumpAndSettle();
  }

  Finder row(String title) => find.widgetWithText(AppListTile, title);

  Future<void> tapVersion(WidgetTester tester) async {
    await tester.tap(find.text('Version'));
    await tester.pump();
  }

  final countdown = find.textContaining('to turn on developer mode');

  for (final platform in [null, TargetPlatform.iOS]) {
    final on = platform == TargetPlatform.iOS ? 'iOS' : 'Android';
    final header = platform == TargetPlatform.iOS ? 'DEVELOPER' : 'Developer';

    group('on $on', () {
      testWidgets('seven taps of the version turn developer mode on', (
        tester,
      ) async {
        final store = fakeStore();
        await pumpSettings(tester, store, platform: platform);
        expect(find.text(header), findsNothing);
        for (var tap = 1; tap <= 3; tap++) {
          await tapVersion(tester);
          expect(countdown, findsNothing, reason: 'tap $tap');
        }
        for (final message in [
          '3 more taps to turn on developer mode',
          '2 more taps to turn on developer mode',
          '1 more tap to turn on developer mode',
        ]) {
          await tapVersion(tester);
          expect(find.text(message), findsOneWidget);
          expect(countdown, findsOneWidget);
        }
        await tester.pumpAndSettle();
        expect(await store.settings.get(developerMode), isFalse);
        expect(find.text(header), findsNothing);

        await tapVersion(tester);
        expect(find.text('Developer mode is on'), findsOneWidget);
        expect(countdown, findsNothing);
        await tester.pumpAndSettle();
        expect(await store.settings.get(developerMode), isTrue);
        // The last section, below About, with its rows in order.
        expect(find.text(header), findsOneWidget);
        double top(Finder f) => tester.getTopLeft(f).dy;
        expect(top(find.text(header)), greaterThan(top(row('Source code'))));
        expect(top(row('Developer mode')), greaterThan(top(find.text(header))));
        expect(
          top(row('Session logs kept')),
          greaterThan(top(row('Developer mode'))),
        );
        expect(
          top(row('Session logs')),
          greaterThan(top(row('Session logs kept'))),
        );
        expect(
          top(row('Experimental off-route detection')),
          greaterThan(top(row('Session logs'))),
        );
        await toastsGone(tester);
      });

      testWidgets('with developer mode on, the version says so', (
        tester,
      ) async {
        final store = fakeStore();
        await store.settings.set(developerMode, true);
        await pumpSettings(tester, store, platform: platform);
        expect(find.text(header), findsOneWidget);
        await tapVersion(tester);
        expect(find.text('Developer mode is already on'), findsOneWidget);
        await toastsGone(tester);
        expect(await store.settings.get(developerMode), isTrue);
      });

      testWidgets('the version row looks as it did', (tester) async {
        final store = fakeStore();
        await pumpSettings(tester, store, platform: platform);
        final before = tester.getRect(row('Version'));
        expect(
          find.descendant(of: row('Version'), matching: find.byType(Icon)),
          findsNothing,
        );
        await store.settings.set(developerMode, true);
        await tester.pumpAndSettle();
        expect(tester.getRect(row('Version')), before);
      });

      testWidgets('its switch turns developer mode off', (tester) async {
        final store = fakeStore();
        await store.settings.set(developerMode, true);
        await pumpSettings(tester, store, platform: platform);
        await tester.tap(
          find.descendant(
            of: row('Developer mode'),
            matching: find.byType(AppSwitch),
          ),
        );
        await tester.pump();
        expect(find.text('Developer mode is off'), findsOneWidget);
        await tester.pumpAndSettle();
        expect(await store.settings.get(developerMode), isFalse);
        expect(find.text(header), findsNothing);
        expect(find.text('Session logs kept'), findsNothing);
        await toastsGone(tester);
      });

      testWidgets('session logs kept shows the choice, and changes it', (
        tester,
      ) async {
        final store = fakeStore();
        await store.settings.set(developerMode, true);
        await store.settings.set(sessionLogWindow, 10);
        await pumpSettings(tester, store, platform: platform);
        Finder shown(String text) => find.descendant(
          of: row('Session logs kept'),
          matching: find.text(text),
        );
        expect(shown('10'), findsOneWidget);
        await tester.tap(row('Session logs kept'));
        await tester.pumpAndSettle();
        for (final option in ['3', '30', '100']) {
          expect(find.text(option), findsOneWidget);
        }
        await tester.tap(find.text('30'));
        await tester.pumpAndSettle();
        expect(await store.settings.get(sessionLogWindow), 30);
        expect(shown('30'), findsOneWidget);
        expect(find.text('100'), findsNothing);
      });

      testWidgets(
        'experimental off-route detection\'s switch turns it on and off',
        (tester) async {
          final store = fakeStore();
          await store.settings.set(developerMode, true);
          await pumpSettings(tester, store, platform: platform);
          final detection = row('Experimental off-route detection');
          expect(
            find.descendant(
              of: detection,
              matching: find.text(
                'Reroute using the new probability-based detector. When off, '
                'its estimates are only saved to the navigation log.',
              ),
            ),
            findsOneWidget,
          );
          final toggle = find.descendant(
            of: detection,
            matching: find.byType(AppSwitch),
          );
          expect(tester.widget<AppSwitch>(toggle).value, isFalse);
          await tester.tap(toggle);
          await tester.pumpAndSettle();
          expect(
            await store.settings.get(experimentalOffRouteDetection),
            isTrue,
          );
          expect(tester.widget<AppSwitch>(toggle).value, isTrue);
          // The row flips it too.
          await tester.tap(detection);
          await tester.pumpAndSettle();
          expect(
            await store.settings.get(experimentalOffRouteDetection),
            isFalse,
          );
          expect(tester.widget<AppSwitch>(toggle).value, isFalse);
        },
      );

      testWidgets('session logs opens their page over settings', (
        tester,
      ) async {
        final store = fakeStore();
        await store.settings.set(developerMode, true);
        final router = await pumpSettings(tester, store, platform: platform);
        await tester.tap(row('Session logs'));
        await tester.pumpAndSettle();
        expect(find.byType(SessionLogsPage), findsOneWidget);
        expect(find.text('No session logs yet'), findsOneWidget);
        // Over the one settings page, not another.
        expect(find.byType(SettingsPage, skipOffstage: false), findsOneWidget);
        router.pop();
        await tester.pumpAndSettle();
        expect(find.byType(SessionLogsPage), findsNothing);
        expect(find.text(header), findsOneWidget);
      });
    });
  }

  testWidgets('leaving settings starts the count again', (tester) async {
    final store = fakeStore();
    final router = await pumpSettings(tester, store);
    for (var tap = 1; tap <= 4; tap++) {
      await tapVersion(tester);
    }
    expect(find.text('3 more taps to turn on developer mode'), findsOneWidget);
    router.pop();
    await tester.pumpAndSettle();
    expect(find.byType(SettingsPage), findsNothing);
    router.push(settingsLocation);
    await tester.pumpAndSettle();
    for (var tap = 1; tap <= 6; tap++) {
      await tapVersion(tester);
    }
    expect(find.text('1 more tap to turn on developer mode'), findsOneWidget);
    await tester.pumpAndSettle();
    expect(await store.settings.get(developerMode), isFalse);
    expect(find.text('Developer'), findsNothing);
    await toastsGone(tester);
  });
}
