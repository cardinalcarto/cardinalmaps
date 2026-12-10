import 'dart:async';

import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/paywall.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/settings/settings_button.dart';
import 'package:cardinal/settings/settings_page.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoNavigationBar;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:package_info_plus/package_info_plus.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_purchases.dart';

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

  Future<void> pumpSettings(
    WidgetTester tester,
    Entitlements entitlements, {
    TargetPlatform? platform,
    OfflineMode? offlineMode,
  }) async {
    tester.view
      ..physicalSize = appScreen * 2
      ..devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      PremiumScope(
        entitlements: entitlements,
        child: OfflineModeScope(
          mode: offlineMode ?? OfflineMode.fixed(false),
          child: StoreScope(
            store: fakeStore(),
            child: MaterialApp(
              theme: platform == null
                  ? null
                  : appTheme(Brightness.light, platform: platform),
              home: const SettingsPage(),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
  }

  Finder row(String label) =>
      find.ancestor(of: find.text(label), matching: find.byType(ListTile));

  group('the general section', () {
    testWidgets('comes first, with offline mode, which switches', (
      tester,
    ) async {
      final mode = OfflineMode(SettingsStore.inMemory());
      await pumpSettings(
        tester,
        Entitlements(const NoPurchases()),
        offlineMode: mode,
      );
      expect(find.text('General'), findsOneWidget);
      expect(
        tester.getTopLeft(find.text('Offline mode')).dy,
        lessThan(tester.getTopLeft(find.text('Cardinal Premium')).dy),
      );
      expect(tester.widget<Switch>(find.byType(Switch).first).value, isFalse);
      await tester.tap(find.byType(Switch).first);
      await tester.pumpAndSettle();
      expect(mode.value, isTrue);
      expect(tester.widget<Switch>(find.byType(Switch).first).value, isTrue);
      expect(await mode.current(), isTrue);
    });

    testWidgets('has live transit under offline mode', (tester) async {
      await pumpSettings(
        tester,
        Entitlements(const NoPurchases()),
        offlineMode: OfflineMode.fixed(true),
      );
      expect(
        tester.getTopLeft(find.text('Live transit in offline mode')).dy,
        greaterThan(tester.getTopLeft(find.text('Offline mode')).dy),
      );
      expect(find.byType(Switch), findsNWidgets(2));
    });
  });

  group('the subscription section', () {
    testWidgets('unavailable: says so, and offers nothing', (tester) async {
      await pumpSettings(tester, Entitlements(const NoPurchases()));
      expect(find.text('Cardinal Premium'), findsOneWidget);
      expect(find.text('Not available in this build'), findsOneWidget);
      expect(find.text('Subscribe'), findsNothing);
      expect(find.text('Restore purchases'), findsNothing);
      expect(find.text('Manage subscription'), findsNothing);
    });

    testWidgets('inactive: Subscribe opens the paywall', (tester) async {
      await pumpSettings(tester, await fakeEntitlements());
      expect(find.text('Not subscribed'), findsOneWidget);
      expect(find.text('Restore purchases'), findsOneWidget);
      expect(find.text('Manage subscription'), findsNothing);
      await tester.tap(find.text('Subscribe'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsOneWidget);
      // Topo's line: it's what premium has that's real.
      expect(find.text(PremiumFeature.topo.pitch), findsOneWidget);
      expect(find.textContaining('traffic'), findsNothing);
    });

    testWidgets('inactive: buying in the paywall turns it to Manage', (
      tester,
    ) async {
      final service = FakePurchases();
      await pumpSettings(tester, await fakeEntitlements(service));
      await tester.tap(find.text('Subscribe'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Start free trial'));
      await tester.pump();
      service.purchaseSucceeds();
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsNothing);
      expect(find.text('Subscribed'), findsOneWidget);
      expect(find.text('Manage subscription'), findsOneWidget);
    });

    testWidgets('active: Manage subscription, no Subscribe', (tester) async {
      await pumpSettings(tester, await activeEntitlements());
      expect(find.text('Subscribed'), findsOneWidget);
      expect(find.text('Manage subscription'), findsOneWidget);
      expect(find.text('Subscribe'), findsNothing);
    });

    testWidgets('loading: checking, with its rows there but disabled', (
      tester,
    ) async {
      final entitlements = Entitlements(FakePurchases(holdInfo: true));
      unawaited(entitlements.start());
      await pumpSettings(tester, entitlements);
      expect(find.text('Checking…'), findsOneWidget);
      expect(tester.widget<ListTile>(row('Subscribe')).onTap, isNull);
      expect(tester.widget<ListTile>(row('Restore purchases')).onTap, isNull);
    });

    for (final (name, answer, line) in [
      ('inactive', const PremiumInfo(active: false), 'Not subscribed'),
      ('active', const PremiumInfo(active: true), 'Subscribed'),
    ]) {
      testWidgets('loading to $name: nothing moves', (tester) async {
        final service = FakePurchases(holdInfo: true);
        final entitlements = Entitlements(service);
        final starting = entitlements.start();
        await pumpSettings(tester, entitlements);
        Rect at(Finder f) => tester.getRect(f);
        final watched = [
          row('Cardinal Premium'),
          row('Restore purchases'),
          row('Version'),
          row('Source code'),
        ];
        final before = [for (final f in watched) at(f)];
        final actionRow = at(row('Subscribe'));
        service.answerInfo(answer);
        await starting;
        await tester.pumpAndSettle();
        expect(find.text(line), findsOneWidget);
        expect([for (final f in watched) at(f)], before);
        expect(
          at(row(answer.active ? 'Manage subscription' : 'Subscribe')),
          actionRow,
        );
      });
    }

    testWidgets('restore finding nothing says so, with a spinner meanwhile', (
      tester,
    ) async {
      final service = FakePurchases();
      await pumpSettings(tester, await fakeEntitlements(service));
      final height = tester.getSize(row('Restore purchases')).height;
      await tester.tap(find.text('Restore purchases'));
      await tester.pump();
      expect(find.byType(CircularProgressIndicator), findsOneWidget);
      expect(tester.getSize(row('Restore purchases')).height, height);
      expect(tester.widget<ListTile>(row('Subscribe')).onTap, isNull);
      service.restoreFinds(const PremiumInfo(active: false));
      await tester.pump();
      expect(find.text('No subscription found.'), findsOneWidget);
      expect(find.byType(CircularProgressIndicator), findsNothing);
      // The toast goes by itself.
      await tester.pumpAndSettle(const Duration(seconds: 5));
    });

    testWidgets('restore finding a subscription turns it to Manage', (
      tester,
    ) async {
      final service = FakePurchases();
      await pumpSettings(tester, await fakeEntitlements(service));
      await tester.tap(find.text('Restore purchases'));
      await tester.pump();
      service.restoreFinds(const PremiumInfo(active: true));
      await tester.pumpAndSettle();
      expect(find.text('Subscribed'), findsOneWidget);
      expect(find.text('Manage subscription'), findsOneWidget);
    });
  });

  group('the about section', () {
    testWidgets('has the version, policies, licenses and source', (
      tester,
    ) async {
      await pumpSettings(tester, Entitlements(const NoPurchases()));
      expect(find.text('0.2.0 (2)'), findsOneWidget);
      for (final label in [
        'Privacy policy',
        'Terms of service',
        'Open-source licenses',
        'Source code',
      ]) {
        expect(find.text(label), findsOneWidget);
      }
      await tester.tap(find.text('Open-source licenses'));
      await tester.pumpAndSettle();
      expect(find.byType(LicensePage), findsOneWidget);
    });
  });

  testWidgets('on iOS it is a grouped list under a navigation bar', (
    tester,
  ) async {
    await pumpSettings(
      tester,
      await fakeEntitlements(FakePurchases(store: PremiumStore.appStore)),
      platform: TargetPlatform.iOS,
    );
    expect(find.byType(CupertinoNavigationBar), findsOneWidget);
    expect(find.byType(AppBar), findsNothing);
    expect(find.text('SUBSCRIPTION'), findsOneWidget);
    expect(find.text('Subscribe'), findsOneWidget);
  });

  test('without a management URL, Manage goes to the store', () {
    expect(
      storeSubscriptionsUrl(
        PremiumStore.googlePlay,
        'com.cardinalcarto.cardinal',
      ).toString(),
      'https://play.google.com/store/account/subscriptions'
      '?package=com.cardinalcarto.cardinal',
    );
    expect(
      storeSubscriptionsUrl(PremiumStore.appStore, 'x').toString(),
      'https://apps.apple.com/account/subscriptions',
    );
    expect(storeSubscriptionsUrl(PremiumStore.webBilling, 'x'), isNull);
  });

  group('the settings button', () {
    double opacity(WidgetTester tester) => tester
        .widget<Opacity>(
          find
              .ancestor(of: find.byType(Image), matching: find.byType(Opacity))
              .first,
        )
        .opacity;

    testWidgets('sits at the top start, clear of the status bar', (
      tester,
    ) async {
      await pumpFakeApp(tester, settingsButton: true);
      final at = tester.getTopLeft(find.byTooltip('Settings'));
      // The fake view has no top inset.
      expect(at, const Offset(16, 16));
      expect(tester.getSize(find.byTooltip('Settings')), const Size(48, 48));
    });

    testWidgets('opens Settings, full screen', (tester) async {
      await pumpFakeApp(tester, settingsButton: true);
      await tester.tap(find.byTooltip('Settings'));
      await tester.pumpAndSettle();
      expect(find.byType(SettingsPage), findsOneWidget);
      await tester.tap(find.byType(BackButton));
      await tester.pumpAndSettle();
      expect(find.byType(SettingsPage), findsNothing);
    });

    testWidgets('fades away as the sheet rises, as the map buttons do', (
      tester,
    ) async {
      // A page the sheet can rise to full on.
      await pumpFakeApp(
        tester,
        settingsButton: true,
        store: fakeStore(),
        location: '/saved',
      );
      expect(opacity(tester), 1);
      final sheet = SheetScaffold.controllerOf(
        tester.element(find.byType(SettingsButton)),
      );
      sheet.animateTo(const SheetAnchor.full());
      await tester.pumpAndSettle();
      expect(opacity(tester), 0);
      final ignoring = tester.widget<IgnorePointer>(
        find
            .ancestor(
              of: find.byType(Image),
              matching: find.byType(IgnorePointer),
            )
            .first,
      );
      expect(ignoring.ignoring, isTrue);
    });

    testWidgets('on iOS it is on glass', (tester) async {
      await pumpFakeApp(
        tester,
        settingsButton: true,
        platform: TargetPlatform.iOS,
      );
      expect(find.bySemanticsLabel('Settings'), findsOneWidget);
      expect(
        find.byType(Material).evaluate().where((e) {
          final m = e.widget as Material;
          return m.shape is CircleBorder;
        }),
        isEmpty,
      );
    });
  });
}
