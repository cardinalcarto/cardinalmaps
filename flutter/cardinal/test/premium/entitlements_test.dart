import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/premium/revenuecat.dart';
import 'package:cardinal/store/store.dart';
import 'package:fake_async/fake_async.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';

import '../fakes/fake_purchases.dart';

void main() {
  group('a build without a store', () {
    test('is unavailable, locked, and never starts a store', () async {
      final service = _CountingNoPurchases();
      final entitlements = Entitlements(service);
      expect(entitlements.status, EntitlementStatus.unavailable);
      await entitlements.start();
      await entitlements.refresh();
      expect(service.calls, 0);
      expect(entitlements.status, EntitlementStatus.unavailable);
      expect(entitlements.allows(PremiumFeature.topo), isFalse);
      expect(entitlements.status.settled, isTrue);
      expect(entitlements.status.showsBadge, isTrue);
    });
  });

  group('with a store', () {
    test('is loading until the first answer, with no badge', () {
      final entitlements = Entitlements(FakePurchases(holdInfo: true));
      expect(entitlements.status.state, EntitlementState.loading);
      expect(entitlements.status.settled, isFalse);
      expect(entitlements.status.showsBadge, isFalse);
      for (final feature in PremiumFeature.values) {
        expect(entitlements.allows(feature), isFalse);
      }
    });

    test('loading to active', () async {
      final service = FakePurchases(holdInfo: true);
      final entitlements = Entitlements(service);
      final starting = entitlements.start();
      await pumpEventQueue();
      expect(service.starts, 1);
      service.answerInfo(const PremiumInfo(active: true));
      await starting;
      expect(entitlements.status.state, EntitlementState.active);
      expect(entitlements.status.offline, isFalse);
      expect(entitlements.status.showsBadge, isFalse);
      for (final feature in PremiumFeature.values) {
        expect(entitlements.allows(feature), isTrue);
      }
    });

    test('loading to inactive', () async {
      final entitlements = await fakeEntitlements();
      expect(entitlements.status.state, EntitlementState.inactive);
      expect(entitlements.status.showsBadge, isTrue);
      expect(entitlements.allows(PremiumFeature.topo), isFalse);
    });

    test('loading, offline with no cache: inactive and offline', () async {
      final service = FakePurchases(holdInfo: true);
      final entitlements = Entitlements(service);
      final starting = entitlements.start();
      await pumpEventQueue();
      service.failInfo();
      await starting;
      expect(
        entitlements.status,
        const EntitlementStatus(EntitlementState.inactive, offline: true),
      );
      expect(entitlements.allows(PremiumFeature.topo), isFalse);
    });

    test('offline with a cached active answer stays unlocked', () async {
      final service = FakePurchases(current: const PremiumInfo(active: true));
      final entitlements = await fakeEntitlements(service);
      service.holdInfo = true;
      final refreshing = entitlements.refresh();
      await pumpEventQueue();
      service.failInfo();
      await refreshing;
      expect(
        entitlements.status,
        const EntitlementStatus(EntitlementState.active, offline: true),
      );
      expect(entitlements.allows(PremiumFeature.topo), isTrue);
    });

    test(
      'a slow startup lookup cannot undo a restore during checkout',
      () async {
        final service = FakePurchases(holdInfo: true);
        final entitlements = Entitlements(service);
        addTearDown(entitlements.dispose);
        final starting = entitlements.start();
        await pumpEventQueue();
        final restore = entitlements.restore();
        service.restoreFinds(const PremiumInfo(active: true));
        await restore;
        service.answerInfo(const PremiumInfo(active: false));
        await starting;
        expect(entitlements.allows(PremiumFeature.sharedMaps), isTrue);
      },
    );

    test('a previous lookup cannot undo an expiry notification', () async {
      final service = FakePurchases(current: const PremiumInfo(active: true));
      final entitlements = await fakeEntitlements(service);
      addTearDown(entitlements.dispose);
      service.holdInfo = true;
      final refreshing = entitlements.refresh();
      service.update(const PremiumInfo(active: false));
      await pumpEventQueue();
      service.answerInfo(const PremiumInfo(active: true));
      await refreshing;
      expect(entitlements.allows(PremiumFeature.sharedMaps), isFalse);
    });

    test('the next answer clears offline', () async {
      final service = FakePurchases(holdInfo: true);
      final entitlements = Entitlements(service);
      final starting = entitlements.start();
      await pumpEventQueue();
      service.failInfo();
      await starting;
      service.update(const PremiumInfo(active: true));
      await pumpEventQueue();
      expect(
        entitlements.status,
        const EntitlementStatus(EntitlementState.active),
      );
    });

    test('follows the store: inactive to active to inactive', () async {
      final service = FakePurchases();
      final entitlements = await fakeEntitlements(service);
      final seen = <EntitlementState>[];
      entitlements.addListener(() => seen.add(entitlements.status.state));
      final manage = Uri.parse('https://play.google.com/store/account');
      service.update(PremiumInfo(active: true, manageUrl: manage));
      await pumpEventQueue();
      expect(entitlements.status.manageUrl, manage);
      service.update(const PremiumInfo(active: false));
      await pumpEventQueue();
      expect(seen, [EntitlementState.active, EntitlementState.inactive]);
    });

    test('tells listeners only of changes', () async {
      final service = FakePurchases();
      final entitlements = await fakeEntitlements(service);
      var told = 0;
      entitlements.addListener(() => told++);
      service.update(const PremiumInfo(active: false));
      await pumpEventQueue();
      expect(told, 0);
    });

    test('starts once', () async {
      final service = FakePurchases();
      final entitlements = Entitlements(service);
      await Future.wait([entitlements.start(), entitlements.start()]);
      expect(service.starts, 1);
    });
  });

  group('settled', () {
    test('answers at once when settled', () async {
      final entitlements = await fakeEntitlements();
      expect((await entitlements.settled()).state, EntitlementState.inactive);
    });

    test('waits for the first answer', () {
      fakeAsync((async) {
        final service = FakePurchases(holdInfo: true);
        final entitlements = Entitlements(service);
        entitlements.start();
        EntitlementStatus? got;
        entitlements.settled().then((s) => got = s);
        async.elapse(const Duration(milliseconds: 500));
        expect(got, isNull);
        service.answerInfo(const PremiumInfo(active: true));
        async.flushMicrotasks();
        expect(got?.state, EntitlementState.active);
      });
    });

    test('gives up after the timeout, still loading', () {
      fakeAsync((async) {
        final entitlements = Entitlements(FakePurchases(holdInfo: true));
        entitlements.start();
        EntitlementStatus? got;
        entitlements
            .settled(timeout: const Duration(seconds: 2))
            .then((s) => got = s);
        async.elapse(const Duration(seconds: 2));
        expect(got?.state, EntitlementState.loading);
      });
    });
  });

  test(
    'a store that starts badly is still listened to, and started again',
    () async {
      final store = _BadStart();
      final entitlements = Entitlements(store);
      addTearDown(entitlements.dispose);
      await entitlements.start();
      expect(entitlements.status.state, EntitlementState.inactive);
      expect(entitlements.status.offline, isTrue);
      // What it says on its own still counts.
      store.update(const PremiumInfo(active: true));
      await pumpEventQueue();
      expect(entitlements.status.unlocked, isTrue);
      // Starting badly again doesn't take that away.
      await entitlements.start();
      expect(entitlements.status.unlocked, isTrue);
      expect(entitlements.status.offline, isTrue);
      // And the next start tries again.
      store.bad = false;
      await entitlements.start();
      expect(store.starts, 1);
    },
  );

  test(
    'a store that fails to start before it has begun is started again',
    () async {
      final store = _BadStart(sync: true);
      final entitlements = Entitlements(store);
      addTearDown(entitlements.dispose);
      await entitlements.start();
      expect(entitlements.status.offline, isTrue);
      store.bad = false;
      await entitlements.start();
      expect(store.starts, 1);
    },
  );

  group('the store a build buys from', () {
    PremiumStore? store(
      TargetPlatform platform, {
      String? flavor,
      String android = 'goog_play',
      String sideload = 'strp_direct',
      String ios = 'appl_x',
      String link = 'https://pay.example/link',
      String scheme = 'rc-test',
    }) => storeFor(
      platform: platform,
      flavor: flavor,
      androidKey: android,
      sideloadKey: sideload,
      iosKey: ios,
      sideloadPurchaseLink: link,
      sideloadScheme: scheme,
    )?.store;

    test('Android takes it, and its key, from the flavor', () {
      expect(
        store(TargetPlatform.android, flavor: 'play'),
        PremiumStore.googlePlay,
      );
      expect(
        store(TargetPlatform.android, flavor: 'sideload'),
        PremiumStore.webBilling,
      );
      expect(store(TargetPlatform.android), isNull);
      expect(
        store(TargetPlatform.android, flavor: 'play', android: ''),
        isNull,
      );
      expect(
        store(TargetPlatform.android, flavor: 'sideload', sideload: ''),
        isNull,
      );
      // The sideload flavor buys through its link, and is unlocked by links of its
      // scheme: without either it has no store.
      expect(
        store(TargetPlatform.android, flavor: 'sideload', link: ''),
        isNull,
      );
      expect(
        store(TargetPlatform.android, flavor: 'sideload', scheme: ''),
        isNull,
      );
      // A link that isn't a web address is as good as none.
      for (final link in ['pay.example/link', 'https:///link', 'ftp://x/y']) {
        expect(
          store(TargetPlatform.android, flavor: 'sideload', link: link),
          isNull,
          reason: link,
        );
      }
      ({PremiumStore store, String key})? keyed(String flavor) => storeFor(
        platform: TargetPlatform.android,
        flavor: flavor,
        androidKey: 'goog_play',
        sideloadKey: 'strp_direct',
        iosKey: '',
        sideloadPurchaseLink: 'https://pay.example/link',
        sideloadScheme: 'rc-test',
      );
      expect(keyed('play')?.key, 'goog_play');
      expect(keyed('sideload')?.key, 'strp_direct');
    });

    test('iOS has the App Store, with its key', () {
      expect(store(TargetPlatform.iOS), PremiumStore.appStore);
      expect(
        store(TargetPlatform.iOS, flavor: 'Runner'),
        PremiumStore.appStore,
      );
      expect(store(TargetPlatform.iOS, ios: ''), isNull);
    });

    test('iOS beta ignores a production App Store key', () {
      expect(store(TargetPlatform.iOS, flavor: 'beta'), isNull);
    });

    test('desktops have none', () {
      for (final platform in [
        TargetPlatform.linux,
        TargetPlatform.macOS,
        TargetPlatform.windows,
      ]) {
        expect(store(platform, flavor: 'play'), isNull);
      }
    });

    test('a test build has no store', () {
      // `flutter test` builds with no keys.
      expect(purchasesForThisBuild(SettingsStore.inMemory()).store, isNull);
    });
  });

  test('trial lengths read as the paywall says them', () {
    expect(const BillingPeriod(1, BillingUnit.week).label, '1 week');
    expect(const BillingPeriod(7, BillingUnit.day).label, '7 days');
  });
}

class _CountingNoPurchases extends NoPurchases {
  int calls = 0;

  @override
  Future<void> start() async => calls++;

  @override
  Future<PremiumInfo> info() async {
    calls++;
    return const PremiumInfo(active: false);
  }
}

/// A store whose start fails until it's told not to: as a failed future, or, with
/// [sync], by throwing before it returns one.
class _BadStart extends FakePurchases {
  _BadStart({this.sync = false});

  final bool sync;
  bool bad = true;

  @override
  Future<void> start() {
    if (bad && sync) throw StateError('settings');
    if (bad) return Future.error(StateError('settings'));
    return super.start();
  }
}
