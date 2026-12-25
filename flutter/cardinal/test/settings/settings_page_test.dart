import 'dart:async';

import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/offline/downloads/database.dart';
import 'package:cardinal/offline/downloads/engine.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/offline/offline_scope.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/paywall.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/settings/accessibility.dart';
import 'package:cardinal/settings/settings_button.dart';
import 'package:cardinal/settings/settings_page.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/speech/navigation_voice.dart';
import 'package:cardinal/speech/navigation_voice_page.dart';
import 'package:cardinal/speech/user_voices.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/adaptive.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:cardinal/units.dart';
import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoIcons, CupertinoNavigationBar;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:package_info_plus/package_info_plus.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_downloads.dart';
import '../fakes/fake_place_store.dart';
import '../fakes/fake_purchases.dart';
import '../fakes/fake_saved_store.dart';
import '../fakes/fake_user_voices.dart';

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
    Brightness brightness = Brightness.light,
    OfflineMode? offlineMode,
    SettingsStore? settings,
    Future<OfflineDownloads?>? downloads,
    UserVoices? voices,
    bool settle = true,
  }) async {
    tester.view
      ..physicalSize = const Size(400, 1400) * 2
      ..devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    final places = FakePlaceStore();
    await tester.pumpWidget(
      PremiumScope(
        entitlements: entitlements,
        child: OfflineModeScope(
          mode: offlineMode ?? OfflineMode.fixed(false),
          child: StoreScope(
            store: Store.withoutDatabase(
              places: places,
              saved: FakeSavedStore(places),
              settings: settings,
            ),
            // A build without downloads, unless the test gives some.
            child: OfflineScope(
              downloads: downloads ?? Future.value(),
              freeBytes: () async => 64 * 1000 * 1000 * 1000,
              child: SpeechScope(
                voices: voices,
                samples: null,
                cloning: null,
                recorder: null,
                child: MaterialApp(
                  theme: platform == null
                      ? null
                      : appTheme(brightness, platform: platform),
                  home: const SettingsPage(),
                ),
              ),
            ),
          ),
        ),
      ),
    );
    if (settle) await tester.pumpAndSettle();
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
      expect(
        find.descendant(
          of: row('Live transit in offline mode'),
          matching: find.byType(Switch),
        ),
        findsOneWidget,
      );
    });
  });

  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    group('General on $platform', () {
      Future<void> tap(WidgetTester tester, String text) async {
        await tester.tap(find.text(text));
        await tester.pumpAndSettle();
      }

      Finder control(String title) => find.descendant(
        of: find.widgetWithText(AppSwitchTile, title),
        matching: find.byType(AppSwitch),
      );

      testWidgets('changes distance units and can follow the device again', (
        tester,
      ) async {
        final settings = SettingsStore.inMemory();
        await pumpSettings(
          tester,
          Entitlements(const NoPurchases()),
          platform: platform,
          settings: settings,
        );
        expect(find.text('Automatic'), findsOneWidget);
        for (final (label, units) in [
          ('Metric', UnitSystem.metric),
          ('Imperial', UnitSystem.imperial),
          ('Automatic', UnitSystem.locale),
        ]) {
          await tap(tester, 'Distance units');
          await tap(tester, label);
          expect(await settings.get(unitSystem), units);
          expect(find.text(label), findsOneWidget);
        }
      });

      testWidgets(
        'wheelchair routing resets transit access to the new default',
        (tester) async {
          final settings = SettingsStore.inMemory();
          await settings.set(lastTransitAccess, TransitAccess.cycling);
          await pumpSettings(
            tester,
            Entitlements(const NoPurchases()),
            platform: platform,
            settings: settings,
          );
          const title = 'Wheelchair routing';
          final toggle = control(title);
          expect(tester.widget<AppSwitch>(toggle).value, isFalse);
          await tap(tester, title);
          expect(await settings.get(wheelchairByDefault), isTrue);
          final access = await settings.get(lastTransitAccess);
          expect(
            transitAccess(access, wheelchair: true),
            TransitAccess.wheelchair,
          );
          expect(tester.widget<AppSwitch>(toggle).value, isTrue);
          await tester.tap(toggle);
          await tester.pumpAndSettle();
          expect(await settings.get(wheelchairByDefault), isFalse);
        },
      );

      testWidgets('only clears recent searches after confirmation', (
        tester,
      ) async {
        final settings = SettingsStore.inMemory();
        await pumpSettings(
          tester,
          Entitlements(const NoPurchases()),
          platform: platform,
          settings: settings,
        );
        final history = StoreScope.of(tester.element(find.byType(SettingsPage)))
            .recentSearches;
        const place = Place(id: 'poi:1', kind: 'poi', center: LngLat(0, 0));
        await history.record(place);
        const title = 'Save search history';
        final toggle = control(title);
        expect(tester.widget<AppSwitch>(toggle).value, isTrue);
        await tester.tap(toggle);
        await tester.pumpAndSettle();
        await tap(tester, 'Cancel');
        expect(await settings.get(saveSearchHistory), isTrue);
        expect((await history.recentTags()).keys, [place.id]);
        await tap(tester, title);
        await tap(tester, 'Turn off and delete');
        expect(await settings.get(saveSearchHistory), isFalse);
        expect(tester.widget<AppSwitch>(toggle).value, isFalse);
        expect(await history.recentTags(), isEmpty);
        await tap(tester, title);
        expect(await settings.get(saveSearchHistory), isTrue);
        expect(await history.recentTags(), isEmpty);
      });
    });
  }

  group('navigation voice', () {
    /// Speech's data, ready, with Kyutai's voices.
    FakeOfflineDownloads ready() => FakeOfflineDownloads()
      ..readySpeechFiles = fakeSpeechFiles(
        voices: ['alba', 'bill_boerst', 'peter_yearsley'],
      )
      ..emit([
        fakeRegion(200, kind: RegionKind.speech, state: RegionState.ready),
      ]);

    /// The line under the row's name.
    String subtitle(WidgetTester tester) => tester
        .widgetList<Text>(
          find.descendant(
            of: row('Navigation voice'),
            matching: find.byType(Text),
          ),
        )
        .map((text) => text.data)
        .whereType<String>()
        .where((text) => text != 'Navigation voice')
        .single;

    testWidgets('is under live transit, with the voice navigation speaks in', (
      tester,
    ) async {
      await pumpSettings(tester, Entitlements(const NoPurchases()));
      expect(
        tester.getTopLeft(find.text('Navigation voice')).dy,
        greaterThan(
          tester.getTopLeft(find.text('Live transit in offline mode')).dy,
        ),
      );
      expect(
        tester.getTopLeft(find.text('Navigation voice')).dy,
        lessThan(tester.getTopLeft(find.text('Cardinal Premium')).dy),
      );
      // Without speech's data, the system's voice speaks.
      expect(find.text('System voice'), findsOneWidget);
    });

    for (final (chosen, shown) in [
      (null, 'Alba'),
      (systemVoice, 'System voice'),
      (builtinVoice('bill_boerst'), 'Bill Boerst'),
      (userVoice('me'), 'Mum'),
      // Gone from the device: the default speaks.
      (userVoice('gone'), 'Alba'),
      (builtinVoice('gone'), 'Alba'),
    ]) {
      testWidgets('with $chosen chosen, says $shown', (tester) async {
        final settings = SettingsStore.inMemory();
        await settings.set(navigationVoice, chosen);
        await pumpSettings(
          tester,
          await activeEntitlements(),
          settings: settings,
          downloads: Future.value(ready()),
          voices: FakeUserVoices({'me': 'Mum'}),
        );
        expect(subtitle(tester), shown);
      });
    }

    // German routes use the system voice, while zh-CN currently falls back
    // to English guidance. The preference is for English in both cases.
    for (final locale in [const Locale('de', 'DE'), const Locale('zh', 'CN')]) {
      testWidgets('Settings qualifies the English voice on $locale', (
        tester,
      ) async {
        tester.platformDispatcher.localeTestValue = locale;
        addTearDown(tester.platformDispatcher.clearLocaleTestValue);
        final settings = SettingsStore.inMemory();
        await settings.set(navigationVoice, userVoice('me'));
        await pumpSettings(
          tester,
          await activeEntitlements(),
          settings: settings,
          downloads: Future.value(ready()),
          voices: FakeUserVoices({'me': 'Mum'}),
        );
        expect(subtitle(tester), 'English guidance · Mum');
        await settings.set(navigationVoice, systemVoice);
        await tester.pumpAndSettle();
        expect(subtitle(tester), 'System voice');
      });
    }

    testWidgets('a voice of mine without premium says the default, and the '
        'voice once premium is back', (tester) async {
      final service = FakePurchases();
      final settings = SettingsStore.inMemory();
      await settings.set(navigationVoice, userVoice('me'));
      await pumpSettings(
        tester,
        await fakeEntitlements(service),
        settings: settings,
        downloads: Future.value(ready()),
        voices: FakeUserVoices({'me': 'Mum'}),
      );
      expect(subtitle(tester), 'Alba');
      service.update(const PremiumInfo(active: true));
      await tester.pumpAndSettle();
      expect(subtitle(tester), 'Mum');
    });

    testWidgets('a voice of mine renamed: the row says its new name, nothing '
        'moving', (tester) async {
      final settings = SettingsStore.inMemory();
      await settings.set(navigationVoice, userVoice('me'));
      final voices = FakeUserVoices({'me': 'Mum'});
      await pumpSettings(
        tester,
        await activeEntitlements(),
        settings: settings,
        downloads: Future.value(ready()),
        voices: voices,
      );
      expect(subtitle(tester), 'Mum');
      Rect at(String label) => tester.getRect(row(label));
      final watched = ['Navigation voice', 'Cardinal Premium', 'Version'];
      final before = [for (final label in watched) at(label)];
      await voices.rename('me', 'Aunt');
      await tester.pumpAndSettle();
      expect(subtitle(tester), 'Aunt');
      expect([for (final label in watched) at(label)], before);
    });

    testWidgets('follows the setting', (tester) async {
      final settings = SettingsStore.inMemory();
      await pumpSettings(
        tester,
        Entitlements(const NoPurchases()),
        settings: settings,
        downloads: Future.value(ready()),
      );
      expect(subtitle(tester), 'Alba');
      await settings.set(navigationVoice, builtinVoice('peter_yearsley'));
      await tester.pumpAndSettle();
      expect(subtitle(tester), 'Peter Yearsley');
    });

    testWidgets('nothing moves as the voice is read', (tester) async {
      final opening = Completer<OfflineDownloads?>();
      await pumpSettings(
        tester,
        Entitlements(const NoPurchases()),
        downloads: opening.future,
        settle: false,
      );
      await tester.pump();
      expect(subtitle(tester), '');
      Rect at(String label) => tester.getRect(row(label));
      final watched = ['Navigation voice', 'Cardinal Premium', 'Version'];
      final before = [for (final label in watched) at(label)];
      opening.complete(ready());
      await tester.pumpAndSettle();
      expect(subtitle(tester), 'Alba');
      expect([for (final label in watched) at(label)], before);
    });

    testWidgets('opens its page', (tester) async {
      await pumpFakeApp(tester, settingsButton: true);
      await tester.tap(find.byTooltip('Settings'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Navigation voice'));
      await tester.pumpAndSettle();
      expect(find.byType(NavigationVoicePage), findsOneWidget);
      await tester.tap(find.byType(BackButton));
      await tester.pumpAndSettle();
      expect(find.byType(NavigationVoicePage), findsNothing);
      expect(find.byType(SettingsPage), findsOneWidget);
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
      expect(find.text('report@cardinalcarto.com'), findsOneWidget);
      await tester.ensureVisible(find.text('Open-source licenses'));
      await tester.pumpAndSettle();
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
    expect(find.text('Subscription'), findsOneWidget);
    expect(find.text('Subscribe'), findsOneWidget);
  });

  testWidgets('the iOS navigation bar stays dark as settings scroll under it', (
    tester,
  ) async {
    await pumpSettings(
      tester,
      Entitlements(const NoPurchases()),
      platform: TargetPlatform.iOS,
      brightness: Brightness.dark,
    );
    tester.view.physicalSize = const Size(780, 800);
    await tester.pumpAndSettle();
    await tester.drag(find.byType(ListView), const Offset(0, -150));
    await tester.pumpAndSettle();

    final bar = find.byType(CupertinoNavigationBar);
    final background = tester.widget<DecoratedBox>(
      find.descendant(of: bar, matching: find.byType(DecoratedBox)).first,
    );
    final color = (background.decoration as BoxDecoration).color!;
    expect(color.a, lessThan(1));
    expect(ThemeData.estimateBrightnessForColor(color), Brightness.dark);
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

    testWidgets('the Android gear opens Settings even outside the disc', (
      tester,
    ) async {
      await pumpFakeApp(tester, settingsButton: true);
      final gear = find.descendant(
        of: find.byTooltip('Settings'),
        matching: find.byIcon(Icons.settings),
      );
      final button = tester.getRect(find.byTooltip('Settings'));
      final center = tester.getCenter(gear);
      expect(center.dx, greaterThan(button.center.dx));
      expect(center.dy, greaterThan(button.center.dy));
      // Tap the lower right of the gear, beyond the circular picture's edge.
      final point = center + const Offset(5, 5);
      expect((point - button.center).distance, greaterThan(button.width / 2));
      await tester.tapAt(point);
      await tester.pumpAndSettle();
      expect(find.byType(SettingsPage), findsOneWidget);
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
      expect(find.byIcon(CupertinoIcons.gear_solid), findsOneWidget);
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
