import 'dart:async';

import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/paywall.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_purchases.dart';

void main() {
  group('the paywall controller', () {
    Future<(PaywallController, FakePurchases, Entitlements)> open({
      FakePurchases? service,
    }) async {
      final store = service ?? FakePurchases();
      final entitlements = await fakeEntitlements(store);
      final controller = PaywallController(entitlements);
      await pumpEventQueue();
      addTearDown(controller.dispose);
      return (controller, store, entitlements);
    }

    test('is unavailable in a build without a store', () {
      final controller = PaywallController(Entitlements(const NoPurchases()));
      expect(controller.phase, PaywallPhase.unavailable);
    });

    group('where checkout is in the browser (Web Billing)', () {
      Future<(PaywallController, FakeWebPurchases, Entitlements)>
      openWeb() async {
        final store = FakeWebPurchases();
        final entitlements = await fakeEntitlements(store);
        final controller = PaywallController(entitlements);
        await pumpEventQueue();
        addTearDown(controller.dispose);
        return (controller, store, entitlements);
      }

      test('buying opens checkout and waits there', () async {
        final (controller, store, _) = await openWeb();
        expect(controller.phase, PaywallPhase.ready);
        await controller.purchase();
        expect(store.checkouts, 1);
        expect(store.purchases, isEmpty);
        expect(controller.phase, PaywallPhase.checkout);
        expect(
          controller.message,
          'Finish in your browser, then come back to Cardinal.',
        );
        expect(controller.messageIsHint, isTrue);
        // Open checkout again.
        await controller.purchase();
        expect(store.checkouts, 2);
        expect(controller.phase, PaywallPhase.checkout);
      });

      test('a browser that won\'t open leaves it ready, saying so', () async {
        final (controller, store, _) = await openWeb();
        store.opens = false;
        await controller.purchase();
        expect(controller.phase, PaywallPhase.ready);
        expect(controller.message, "Couldn't open your browser.");
        expect(controller.messageIsHint, isFalse);
      });

      test('taps while the browser is opening wait for it', () async {
        final (controller, store, _) = await openWeb();
        final opening = Completer<void>();
        store.opening = opening;
        final first = controller.purchase();
        await controller.purchase();
        await controller.restore();
        expect(store.restores, 0);
        opening.complete();
        await first;
        expect(store.checkouts, 1);
        expect(controller.phase, PaywallPhase.checkout);
      });

      test('a restore that fails some other way still ends', () async {
        final (controller, store, _) = await openWeb();
        final restoring = controller.restore();
        store.restoreThrows(StateError('settings'));
        await restoring;
        expect(controller.phase, PaywallPhase.ready);
        expect(controller.message, isNotNull);
      });

      test('a redeemed link closes it from checkout', () async {
        final (controller, store, entitlements) = await openWeb();
        await controller.purchase();
        entitlements.apply(await store.redeem('token'));
        expect(controller.phase, PaywallPhase.done);
      });

      test('coming back to the app in checkout asks again', () async {
        final (controller, store, _) = await openWeb();
        await controller.resumed();
        expect(store.restores, 0);
        await controller.purchase();
        final asked = controller.resumed();
        expect(store.restores, 1);
        // Nothing yet: it stays in checkout, saying what it said.
        store.restoreFinds(const PremiumInfo(active: false));
        await asked;
        expect(controller.phase, PaywallPhase.checkout);
        expect(controller.messageIsHint, isTrue);
        final again = controller.resumed();
        store.restoreFinds(const PremiumInfo(active: true));
        await again;
        expect(controller.phase, PaywallPhase.done);
      });

      test('restoring that finds nothing says where the link is', () async {
        final (controller, store, _) = await openWeb();
        final restoring = controller.restore();
        expect(controller.phase, PaywallPhase.restoring);
        store.restoreFinds(const PremiumInfo(active: false));
        await restoring;
        expect(controller.phase, PaywallPhase.ready);
        expect(controller.message, PaywallController.restoreFromEmail);
        expect(controller.messageIsHint, isTrue);
      });

      test('restoring finds a restored backup\'s subscription', () async {
        final (controller, store, _) = await openWeb();
        final restoring = controller.restore();
        store.restoreFinds(const PremiumInfo(active: true));
        await restoring;
        expect(controller.phase, PaywallPhase.done);
      });
    });

    test('loading to ready, with the offer', () async {
      final service = FakePurchases(holdOffer: true);
      final entitlements = await fakeEntitlements(service);
      final controller = PaywallController(entitlements);
      addTearDown(controller.dispose);
      expect(controller.phase, PaywallPhase.loading);
      service.answerOffer(fakeOffer);
      await pumpEventQueue();
      expect(controller.phase, PaywallPhase.ready);
      expect(controller.offer, fakeOffer);
    });

    test('loading to offer failed, then retried to ready', () async {
      final service = FakePurchases(holdOffer: true);
      final entitlements = await fakeEntitlements(service);
      final controller = PaywallController(entitlements);
      addTearDown(controller.dispose);
      service.failOffer();
      await pumpEventQueue();
      expect(controller.phase, PaywallPhase.offerFailed);
      final loading = controller.load();
      expect(controller.phase, PaywallPhase.loading);
      service.answerOffer(fakeOffer);
      await loading;
      expect(controller.phase, PaywallPhase.ready);
    });

    test('no current offering is a failed offer', () async {
      final (controller, _, _) = await open(
        service: FakePurchases(offering: null),
      );
      expect(controller.phase, PaywallPhase.offerFailed);
    });

    test('purchasing to done, unlocking', () async {
      final (controller, store, entitlements) = await open();
      final buying = controller.purchase();
      expect(controller.phase, PaywallPhase.purchasing);
      expect(store.purchases, [fakeOffer]);
      store.purchaseSucceeds();
      await buying;
      expect(controller.phase, PaywallPhase.done);
      expect(entitlements.status.state, EntitlementState.active);
    });

    test('a second tap while purchasing buys nothing more', () async {
      final (controller, store, _) = await open();
      controller.purchase();
      controller.purchase();
      expect(store.purchases, hasLength(1));
    });

    test('cancelled goes back to ready, saying nothing', () async {
      final (controller, store, entitlements) = await open();
      final buying = controller.purchase();
      store.purchaseFails(PurchaseFailureKind.cancelled);
      await buying;
      expect(controller.phase, PaywallPhase.ready);
      expect(controller.message, isNull);
      expect(entitlements.status.state, EntitlementState.inactive);
    });

    for (final (kind, message) in [
      (PurchaseFailureKind.network, "Couldn't reach the store."),
      (
        PurchaseFailureKind.pending,
        'Your payment is pending. Premium unlocks when it goes through.',
      ),
      (PurchaseFailureKind.other, "The purchase didn't go through."),
      (
        PurchaseFailureKind.notAllowed,
        "Purchases aren't allowed on this device.",
      ),
    ]) {
      test('failed (${kind.name}) goes back to ready, saying so', () async {
        final (controller, store, _) = await open();
        final buying = controller.purchase();
        store.purchaseFails(kind);
        await buying;
        expect(controller.phase, PaywallPhase.ready);
        expect(controller.message, message);
      });
    }

    test('a pending payment that clears closes it', () async {
      final (controller, store, _) = await open();
      final buying = controller.purchase();
      store.purchaseFails(PurchaseFailureKind.pending);
      await buying;
      store.update(const PremiumInfo(active: true));
      await pumpEventQueue();
      expect(controller.phase, PaywallPhase.done);
    });

    test('already owned restores', () async {
      final (controller, store, _) = await open();
      final buying = controller.purchase();
      store.purchaseFails(PurchaseFailureKind.alreadyOwned);
      await pumpEventQueue();
      expect(controller.phase, PaywallPhase.restoring);
      store.restoreFinds(const PremiumInfo(active: true));
      await buying;
      expect(controller.phase, PaywallPhase.done);
    });

    test('restoring to done when a subscription is found', () async {
      final (controller, store, entitlements) = await open();
      final restoring = controller.restore();
      expect(controller.phase, PaywallPhase.restoring);
      store.restoreFinds(const PremiumInfo(active: true));
      await restoring;
      expect(controller.phase, PaywallPhase.done);
      expect(entitlements.allows(PremiumFeature.topo), isTrue);
    });

    test('restoring nothing goes back to ready, saying so', () async {
      final (controller, store, _) = await open();
      final restoring = controller.restore();
      store.restoreFinds(const PremiumInfo(active: false));
      await restoring;
      expect(controller.phase, PaywallPhase.ready);
      expect(controller.message, 'No subscription found.');
    });

    test('a failed restore goes back to where it was', () async {
      final (controller, store, _) = await open(
        service: FakePurchases(offering: null),
      );
      expect(controller.phase, PaywallPhase.offerFailed);
      final restoring = controller.restore();
      store.restoreFails(PurchaseFailureKind.network);
      await restoring;
      expect(controller.phase, PaywallPhase.offerFailed);
      expect(controller.message, "Couldn't reach the store.");
    });

    test('a purchase clears the last message', () async {
      final (controller, store, _) = await open();
      final restoring = controller.restore();
      store.restoreFinds(const PremiumInfo(active: false));
      await restoring;
      controller.purchase();
      expect(controller.message, isNull);
    });

    test('premium turning active from elsewhere closes it', () async {
      final (controller, store, _) = await open();
      store.update(const PremiumInfo(active: true));
      await pumpEventQueue();
      expect(controller.phase, PaywallPhase.done);
    });

    test('opened while the answer is coming, active closes it', () async {
      final service = FakePurchases(holdInfo: true);
      final entitlements = Entitlements(service);
      final starting = entitlements.start();
      final controller = PaywallController(entitlements);
      addTearDown(controller.dispose);
      await pumpEventQueue();
      expect(controller.phase, PaywallPhase.ready);
      service.answerInfo(const PremiumInfo(active: true));
      await starting;
      expect(controller.phase, PaywallPhase.done);
    });

    test('opened while active is done at once', () async {
      final controller = PaywallController(await activeEntitlements());
      addTearDown(controller.dispose);
      expect(controller.phase, PaywallPhase.done);
    });
  });

  group('the paywall sheet', () {
    Future<Future<bool>> pumpSheet(
      WidgetTester tester,
      Entitlements entitlements, {
      TargetPlatform? platform,
    }) async {
      late Future<bool> closed;
      await tester.pumpWidget(
        PremiumScope(
          entitlements: entitlements,
          child: MaterialApp(
            theme: platform == null
                ? null
                : appTheme(Brightness.light, platform: platform),
            home: Scaffold(
              body: Builder(
                builder: (context) => TextButton(
                  onPressed: () =>
                      closed = showPaywall(context, PremiumFeature.topo),
                  child: const Text('open'),
                ),
              ),
            ),
          ),
        ),
      );
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();
      return closed;
    }

    testWidgets('shows the price from the offer, with its trial', (
      tester,
    ) async {
      await pumpSheet(tester, await fakeEntitlements());
      expect(find.text('Cardinal Premium'), findsOneWidget);
      expect(find.text(PremiumFeature.topo.pitch), findsOneWidget);
      expect(find.text(r'Free for 1 week, then $4.99/month.'), findsOneWidget);
      expect(find.text('Start free trial'), findsOneWidget);
      expect(find.text('Restore purchases'), findsOneWidget);
      expect(find.text('Manage subscription'), findsNothing);
      // App Store guideline 3.1.2.
      expect(find.text('Privacy policy'), findsOneWidget);
      expect(find.text('Terms of service'), findsOneWidget);
      expect(find.text('Basic maps and navigation are free.'), findsOneWidget);
      final terms = find.textContaining(
        'Billed automatically each month after the trial',
      );
      expect(terms.hitTestable(), findsOneWidget);
      expect(
        find.textContaining('before the trial ends to avoid a charge'),
        findsOneWidget,
      );
      expect(
        tester.getBottomLeft(terms).dy,
        lessThan(tester.getTopLeft(find.text('Start free trial')).dy),
      );
    });

    testWidgets(
      'Play can be dismissed without a trial or purchase on a small phone',
      (tester) async {
        tester.view.physicalSize = const Size(320, 568);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);
        final service = FakePurchases();
        final closed = await pumpSheet(tester, await fakeEntitlements(service));
        expect(
          find.textContaining('before the trial ends').hitTestable(),
          findsOneWidget,
        );
        await tester.tap(find.byTooltip('Close'));
        await tester.pumpAndSettle();
        expect(find.byType(PaywallSheet), findsNothing);
        expect(await closed, isFalse);
        expect(service.purchases, isEmpty);
        expect(service.restores, 0);
      },
    );

    testWidgets('without a trial, it says Subscribe', (tester) async {
      await pumpSheet(
        tester,
        await fakeEntitlements(
          FakePurchases(offering: const PremiumOffer(price: r'$4.99')),
        ),
      );
      expect(find.text(r'$4.99/month.'), findsOneWidget);
      expect(find.textContaining('trial'), findsNothing);
      expect(
        find.text(
          'Renews automatically each month. Cancel anytime in Google Play.',
        ),
        findsOneWidget,
      );
      expect(find.text('Subscribe'), findsOneWidget);
    });

    testWidgets('buying closes it, unlocked', (tester) async {
      final service = FakePurchases();
      final closed = await pumpSheet(tester, await fakeEntitlements(service));
      await tester.tap(find.text('Start free trial'));
      await tester.pump();
      expect(find.byType(CircularProgressIndicator), findsOneWidget);
      service.purchaseSucceeds();
      await tester.pumpAndSettle();
      expect(find.text('Cardinal Premium'), findsNothing);
      expect(await closed, isTrue);
    });

    testWidgets('closing it without buying answers false', (tester) async {
      final closed = await pumpSheet(tester, await fakeEntitlements());
      await tester.tapAt(const Offset(10, 10));
      await tester.pumpAndSettle();
      expect(await closed, isFalse);
    });

    testWidgets('nothing in it moves from loading to ready to a message', (
      tester,
    ) async {
      final service = FakePurchases(holdOffer: true);
      await pumpSheet(tester, await fakeEntitlements(service));
      Rect at(Finder f) => tester.getRect(f);
      final button = find.byType(FilledButton);
      final restore = find.widgetWithText(TextButton, 'Restore purchases');
      final sheet = find.byType(PaywallSheet);
      final loading = [at(sheet), at(button), at(restore)];
      expect(tester.widget<FilledButton>(button).onPressed, isNull);

      service.answerOffer(fakeOffer);
      await tester.pumpAndSettle();
      expect([at(sheet), at(button), at(restore)], loading);

      await tester.tap(button);
      await tester.pump();
      expect([at(sheet), at(button), at(restore)], loading);

      service.purchaseFails(PurchaseFailureKind.network);
      await tester.pumpAndSettle();
      expect(find.text("Couldn't reach the store."), findsOneWidget);
      expect([at(sheet), at(button), at(restore)], loading);
    });

    testWidgets('a failed offer offers to try again, in place', (tester) async {
      final service = FakePurchases(holdOffer: true);
      await pumpSheet(tester, await fakeEntitlements(service));
      final button = find.byType(FilledButton);
      final before = tester.getRect(button);
      service.failOffer();
      await tester.pumpAndSettle();
      expect(find.text("Couldn't load a monthly offer."), findsOneWidget);
      expect(find.text('Try again'), findsOneWidget);
      expect(tester.getRect(button), before);

      await tester.tap(find.text('Try again'));
      await tester.pump();
      service.answerOffer(fakeOffer);
      await tester.pumpAndSettle();
      expect(find.text('Start free trial'), findsOneWidget);
    });

    testWidgets('a missing package leaves restore available without checkout', (
      tester,
    ) async {
      final service = FakePurchases(offering: null);
      await pumpSheet(tester, await fakeEntitlements(service));
      expect(find.text('Subscribe'), findsNothing);
      expect(find.text('Start free trial'), findsNothing);
      await tester.tap(find.text('Restore purchases'));
      await tester.pump();
      expect(service.restores, 1);
      expect(service.purchases, isEmpty);
      service.restoreFinds(const PremiumInfo(active: true));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsNothing);
    });

    testWidgets('restore finding nothing says so', (tester) async {
      final service = FakePurchases();
      await pumpSheet(tester, await fakeEntitlements(service));
      await tester.tap(find.text('Restore purchases'));
      await tester.pump();
      expect(
        tester.widget<FilledButton>(find.byType(FilledButton)).onPressed,
        isNull,
      );
      service.restoreFinds(const PremiumInfo(active: false));
      await tester.pumpAndSettle();
      expect(find.text('No subscription found.'), findsOneWidget);
    });

    testWidgets('a customer with a subscription can manage it', (tester) async {
      await pumpSheet(
        tester,
        await fakeEntitlements(
          FakePurchases(
            current: PremiumInfo(
              active: false,
              manageUrl: Uri.parse('https://play.google.com/store/account'),
            ),
          ),
        ),
      );
      expect(find.text('Manage subscription'), findsOneWidget);
    });

    testWidgets('a build without a store says so', (tester) async {
      final closed = await pumpSheet(tester, Entitlements(const NoPurchases()));
      expect(
        find.text("Subscriptions aren't available in this build."),
        findsOneWidget,
      );
      expect(find.text('Start free trial'), findsNothing);
      await tester.tap(find.text('Close'));
      await tester.pumpAndSettle();
      expect(await closed, isFalse);
    });

    testWidgets('with checkout in the browser: it opens, waits, and a redeemed '
        'link closes it, with nothing moving', (tester) async {
      final store = FakeWebPurchases();
      final entitlements = await fakeEntitlements(store);
      final closed = await pumpSheet(tester, entitlements);
      expect(
        find.text(
          'Checkout opens in your browser. Renews monthly until you cancel.',
        ),
        findsOneWidget,
      );
      final buy = tester.getRect(find.text('Start free trial'));
      final restore = tester.getRect(find.text('Restore purchases'));
      await tester.tap(find.text('Start free trial'));
      await tester.pumpAndSettle();
      expect(store.checkouts, 1);
      expect(
        find.text('Finish in your browser, then come back to Cardinal.'),
        findsOneWidget,
      );
      expect(
        tester.getRect(find.text('Open checkout again')).center,
        buy.center,
      );
      expect(tester.getRect(find.text('Restore purchases')), restore);
      // The link checkout ends on, redeemed.
      entitlements.apply(await store.redeem('token'));
      await tester.pumpAndSettle();
      expect(await closed, isTrue);
    });

    testWidgets('on iOS, it names the App Store', (tester) async {
      await pumpSheet(
        tester,
        await fakeEntitlements(FakePurchases(store: PremiumStore.appStore)),
        platform: TargetPlatform.iOS,
      );
      expect(
        find.text(
          'Renews monthly until you cancel. Cancel anytime in the App Store.',
        ),
        findsOneWidget,
      );
      expect(find.text('Start free trial').hitTestable(), findsOneWidget);
      expect(find.text('Terms of service').hitTestable(), findsOneWidget);
    });

    // Largest accessibility size in portrait and XXXL in landscape.
    for (final (size, scale, insets) in [
      (
        const Size(390, 844),
        53 / 17,
        const FakeViewPadding(top: 47, bottom: 34),
      ),
      (
        const Size(844, 390),
        23 / 17,
        const FakeViewPadding(left: 47, right: 47, bottom: 21),
      ),
    ]) {
      for (final trial in [true, false]) {
        testWidgets(
          'iOS shows the full offer and scrolls to the terms at $size, trial $trial',
          (tester) async {
            tester.view
              ..devicePixelRatio = 1
              ..physicalSize = size
              ..padding = insets
              ..viewPadding = insets;
            addTearDown(tester.view.reset);
            tester.platformDispatcher.textScaleFactorTestValue = scale;
            addTearDown(
              tester.platformDispatcher.clearTextScaleFactorTestValue,
            );
            final store = FakePurchases(
              store: PremiumStore.appStore,
              offering: trial ? fakeOffer : const PremiumOffer(price: r'$4.99'),
            );
            await pumpSheet(
              tester,
              await fakeEntitlements(store),
              platform: TargetPlatform.iOS,
            );
            expect(tester.takeException(), isNull);

            Future<void> reveal(Finder text) async {
              await tester.dragUntilVisible(
                text.hitTestable(),
                find.byType(PaywallSheet),
                Offset(0, -size.height / 3),
              );
              await tester.pumpAndSettle();
              expect(text.hitTestable(), findsOneWidget);
              final paragraph = tester.renderObject<RenderParagraph>(text);
              expect(paragraph.didExceedMaxLines, isFalse);
              expect(
                paragraph.textSize.height,
                lessThanOrEqualTo(paragraph.size.height + 0.5),
              );
            }

            expect(
              tester.getTopLeft(find.text('Cardinal Premium')).dy,
              greaterThanOrEqualTo(insets.top),
            );
            await reveal(
              find.text(
                trial ? r'Free for 1 week, then $4.99/month.' : r'$4.99/month.',
              ),
            );
            final buy = find.text(trial ? 'Start free trial' : 'Subscribe');
            await reveal(buy);
            await tester.tap(buy);
            await tester.pump();
            store.purchaseFails(PurchaseFailureKind.pending);
            await tester.pumpAndSettle();

            await reveal(find.text('Restore purchases'));
            await reveal(
              find.text(
                PaywallController.failureMessage(PurchaseFailureKind.pending)!,
              ),
            );
            await reveal(find.textContaining('Renews monthly'));
            await reveal(find.text('Privacy policy'));
            await reveal(find.text('Terms of service'));
          },
          variant: TargetPlatformVariant.only(TargetPlatform.iOS),
        );
      }
    }
  });

  group('unlockPremium', () {
    testWidgets('answers at once when premium is active', (tester) async {
      final entitlements = await activeEntitlements();
      late Future<bool> unlocked;
      await tester.pumpWidget(
        PremiumScope(
          entitlements: entitlements,
          child: MaterialApp(
            home: Builder(
              builder: (context) => TextButton(
                onPressed: () => unlocked = unlockPremium(
                  context,
                  PremiumFeature.nearbyElsewhere,
                ),
                child: const Text('go'),
              ),
            ),
          ),
        ),
      );
      await tester.tap(find.text('go'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsNothing);
      expect(await unlocked, isTrue);
    });

    test(
      'Premium includes offline historical traffic, live traffic stays free',
      () {
        expect(PremiumFeature.values, [
          PremiumFeature.topo,
          PremiumFeature.satellite,
          PremiumFeature.nearbyElsewhere,
          PremiumFeature.offlineHistoricalTraffic,
          PremiumFeature.userVoices,
          PremiumFeature.sharedMaps,
        ]);
        expect(PremiumFeature.offlineHistoricalTraffic.online, isFalse);
        for (final feature in PremiumFeature.values) {
          expect(feature.pitch, startsWith('Unlock '));
          expect(feature.pitch, isNot(contains('live traffic')));
        }
      },
    );

    testWidgets('opens the paywall for each locked stub feature', (
      tester,
    ) async {
      for (final feature in [
        PremiumFeature.satellite,
        PremiumFeature.nearbyElsewhere,
      ]) {
        final service = FakePurchases();
        late Future<bool> unlocked;
        await tester.pumpWidget(
          PremiumScope(
            entitlements: await fakeEntitlements(service),
            child: MaterialApp(
              key: ValueKey(feature),
              home: Builder(
                builder: (context) => TextButton(
                  onPressed: () => unlocked = unlockPremium(context, feature),
                  child: const Text('go'),
                ),
              ),
            ),
          ),
        );
        await tester.tap(find.text('go'));
        await tester.pumpAndSettle();
        expect(find.text(feature.pitch), findsOneWidget);
        await tester.tap(find.text('Start free trial'));
        await tester.pump();
        service.purchaseSucceeds();
        await tester.pumpAndSettle();
        expect(await unlocked, isTrue);
      }
    });

    testWidgets('satellite is off in offline mode, even with premium, and '
        'needs no paywall', (tester) async {
      for (final active in [true, false]) {
        final entitlements = active
            ? await activeEntitlements()
            : await fakeEntitlements();
        late Future<bool> unlocked;
        await tester.pumpWidget(
          PremiumScope(
            entitlements: entitlements,
            child: OfflineModeScope(
              mode: OfflineMode.fixed(true),
              child: MaterialApp(
                key: ValueKey(active),
                home: Builder(
                  builder: (context) => TextButton(
                    onPressed: () => unlocked = unlockPremium(
                      context,
                      PremiumFeature.satellite,
                    ),
                    child: const Text('go'),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.tap(find.text('go'));
        await tester.pumpAndSettle();
        expect(find.byType(PaywallSheet), findsNothing);
        expect(await unlocked, isFalse);
      }
    });

    testWidgets('offline mode leaves features that work offline alone', (
      tester,
    ) async {
      late Future<bool> unlocked;
      await tester.pumpWidget(
        PremiumScope(
          entitlements: await activeEntitlements(),
          child: OfflineModeScope(
            mode: OfflineMode.fixed(true),
            child: MaterialApp(
              home: Builder(
                builder: (context) => TextButton(
                  onPressed: () =>
                      unlocked = unlockPremium(context, PremiumFeature.topo),
                  child: const Text('go'),
                ),
              ),
            ),
          ),
        ),
      );
      await tester.tap(find.text('go'));
      await tester.pumpAndSettle();
      expect(await unlocked, isTrue);
    });
  });
}
