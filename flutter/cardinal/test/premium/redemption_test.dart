import 'dart:async';

import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/premium/redemption.dart';
import 'package:flutter_test/flutter_test.dart';

import '../fakes/fake_purchases.dart';

const scheme = 'rc-test';

void main() {
  group('what a link asks', () {
    test('a redemption link gives its token', () {
      expect(
        redemptionIn(
          Uri.parse('rc-test://redeem_web_purchase?redemption_token=abc.def'),
          scheme,
        ),
        (token: 'abc.def'),
      );
    });

    test('checkout\'s return link gives the one it carries', () {
      final inner = Uri.encodeComponent(
        'rc-test://redeem_web_purchase?redemption_token=abc',
      );
      expect(
        redemptionIn(
          Uri.parse('rc-test://purchased?app_user_id=x&redeem_url=$inner'),
          scheme,
        ),
        (token: 'abc'),
      );
      // One of another store's scheme isn't redeemed; the link still asks again.
      final other = Uri.encodeComponent(
        'rc-other://redeem_web_purchase?redemption_token=abc',
      );
      expect(
        redemptionIn(
          Uri.parse('rc-test://purchased?redeem_url=$other'),
          scheme,
        ),
        (token: null),
      );
      // Without one, it only asks again.
      expect(redemptionIn(Uri.parse('rc-test://purchased'), scheme), (
        token: null,
      ));
    });

    test('other links are none of its business', () {
      expect(
        redemptionIn(
          Uri.parse('rc-other://redeem_web_purchase?redemption_token=abc'),
          scheme,
        ),
        isNull,
      );
      expect(redemptionIn(Uri.parse('https://example.org/'), scheme), isNull);
      expect(redemptionIn(Uri.parse('rc-test://purchased'), ''), isNull);
    });
  });

  group('a link arriving', () {
    Future<(RedemptionLinks, FakeWebPurchases, Entitlements, List<String>)>
    open() async {
      final store = FakeWebPurchases();
      final entitlements = Entitlements(store);
      addTearDown(entitlements.dispose);
      final said = <String>[];
      return (
        RedemptionLinks(
          entitlements: entitlements,
          scheme: scheme,
          say: said.add,
        ),
        store,
        entitlements,
        said,
      );
    }

    const link = 'rc-test://redeem_web_purchase?redemption_token=abc';

    test('redeems, unlocking, even before the store had started', () async {
      final (links, store, entitlements, said) = await open();
      await links.handle(link);
      expect(store.starts, 1);
      expect(store.redeemed, ['abc']);
      expect(entitlements.status.unlocked, isTrue);
      expect(said, [
        'Unlocking Cardinal Premium…',
        'Cardinal Premium unlocked.',
      ]);
    });

    test('for a lapsed subscription says it has ended', () async {
      final (links, store, entitlements, said) = await open();
      store.redeems = const PremiumInfo(active: false);
      await links.handle(link);
      expect(entitlements.status.unlocked, isFalse);
      expect(said.last, 'That subscription has ended.');
    });

    test('says what each failure needs', () async {
      Future<String> saidFor(RedemptionFailure failure) async {
        final (links, store, entitlements, said) = await open();
        store.restoreAnswers = const PremiumInfo(active: false);
        store.redeems = failure;
        await links.handle(link);
        expect(entitlements.status.unlocked, isFalse);
        return said.last;
      }

      expect(
        await saidFor(
          const RedemptionFailure(
            RedemptionFailureKind.expired,
            email: 't•••@e•••.com',
          ),
        ),
        'That link has expired. A new one is on its way to t•••@e•••.com.',
      );
      expect(
        await saidFor(const RedemptionFailure(RedemptionFailureKind.expired)),
        'That link has expired. A new one is on its way to your email.',
      );
      expect(
        await saidFor(
          const RedemptionFailure(RedemptionFailureKind.alreadyRedeemed),
        ),
        'That link has been used. Check your email for a new one.',
      );
      expect(
        await saidFor(const RedemptionFailure(RedemptionFailureKind.invalid)),
        "That link didn't work. Use the newest one in your email.",
      );
      expect(
        await saidFor(const RedemptionFailure(RedemptionFailureKind.network)),
        "Couldn't reach the store. Tap the link again when you're online.",
      );
    });

    test('a link that arrives twice at once has one turn', () async {
      final (links, store, entitlements, said) = await open();
      store.redeeming = Completer<void>();
      final first = links.handle(link);
      final second = links.handle(link);
      await pumpEventQueue();
      store.redeeming!.complete();
      await Future.wait([first, second]);
      expect(store.redeemed, ['abc']);
      expect(said, [
        'Unlocking Cardinal Premium…',
        'Cardinal Premium unlocked.',
      ]);
      expect(entitlements.status.unlocked, isTrue);
      // Later, it has its turn again, as any link does.
      await links.handle(link);
      expect(store.redeemed, ['abc', 'abc']);
    });

    test('says it is unlocking before anything is waited for', () async {
      final (links, _, _, said) = await open();
      final handled = links.handle(link);
      expect(said, ['Unlocking Cardinal Premium…']);
      await handled;
    });

    test(
      'a failure with the subscription already here says unlocked',
      () async {
        // The answer to an earlier redemption was lost, or the link was tapped twice.
        for (final kind in [
          RedemptionFailureKind.network,
          RedemptionFailureKind.expired,
          RedemptionFailureKind.alreadyRedeemed,
        ]) {
          final (links, store, entitlements, said) = await open();
          store.restoreAnswers = const PremiumInfo(active: true);
          store.redeems = RedemptionFailure(kind);
          await links.handle(link);
          expect(entitlements.status.unlocked, isTrue, reason: kind.name);
          expect(said.last, 'Cardinal Premium unlocked.', reason: kind.name);
        }
      },
    );

    test('a link the store doesn\'t know isn\'t asked about again', () async {
      final (links, store, _, _) = await open();
      store.restoreAnswers = const PremiumInfo(active: false);
      store.redeems = const RedemptionFailure(RedemptionFailureKind.invalid);
      await links.handle(link);
      // Only the store's own first ask, at start.
      expect(store.restores, 0);
    });

    test('checkout\'s return link without a purchase asks again', () async {
      final (links, store, _, said) = await open();
      final handled = links.handle('rc-test://purchased');
      await pumpEventQueue();
      expect(store.restores, 1);
      store.restoreFinds(const PremiumInfo(active: true));
      await handled;
      expect(store.redeemed, isEmpty);
      expect(said, isEmpty);
    });

    test('a link that isn\'t the store\'s is left alone', () async {
      final (links, store, _, said) = await open();
      await links.handle('https://example.org/');
      expect(store.starts, 0);
      expect(said, isEmpty);
    });
  });
}
