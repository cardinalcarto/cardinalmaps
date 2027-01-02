import 'dart:async';
import 'dart:convert';

import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/premium/sideload.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

// Responses in the shape RevenueCat's REST API gives, with made-up values.

final asked = DateTime.utc(2026, 12, 8, 7);

Map<String, Object?> subscriber({
  DateTime? expires,
  bool entitled = true,
  DateTime? at,
  Object? manage = '',
}) => {
  'request_date': (at ?? asked).toIso8601String(),
  'subscriber': {
    'entitlements': {
      if (entitled)
        'premium': {
          'expires_date': expires?.toIso8601String(),
          'product_identifier': 'price_test',
        },
    },
    'management_url': manage,
  },
};

const offerings = {
  'current_offering_id': 'default',
  'offerings': [
    {
      'identifier': 'other',
      'packages': [
        {
          'identifier': r'$rc_annual',
          'platform_product_identifier': 'price_other',
        },
      ],
    },
    {
      'identifier': 'default',
      'packages': [
        {
          'identifier': r'$rc_monthly',
          'platform_product_identifier': 'price_test',
        },
      ],
    },
  ],
};

Map<String, Object?> products({Object? trial = 'P2W'}) => {
  'product_details': [
    {
      'identifier': 'price_test',
      'default_purchase_option_id': 'base_option',
      'purchase_options': {
        'base_option': {
          'base': {
            'period_duration': 'P1M',
            'price': {'amount_micros': 2990000, 'currency': 'USD'},
          },
          'trial': trial == null
              ? null
              : {'period_duration': trial, 'price': null},
        },
      },
    },
  ],
};

void main() {
  late SettingsStore settings;
  late List<http.Request> sent;
  late DateTime now;
  late http.Response Function(http.Request request) answer;
  Uri? launched;

  /// Answers in its own time, in place of [answer], when set.
  Future<http.Response> Function(http.Request request)? pending;

  // As RevenueCat answers: UTF-8, with no charset named.
  http.Response json(Object? body, [int status = 200]) => http.Response.bytes(
    utf8.encode(jsonEncode(body)),
    status,
    headers: {'content-type': 'application/json'},
  );

  SideloadPurchases service({String key = 'strp_test'}) => SideloadPurchases(
    apiKey: key,
    purchaseLink: Uri.parse('https://pay.example/link'),
    settings: settings,
    client: MockClient((request) async {
      sent.add(request);
      return pending?.call(request) ?? answer(request);
    }),
    launch: (url) async {
      launched = url;
      return true;
    },
    now: () => now,
    locale: () => 'en-US',
  );

  setUp(() {
    settings = SettingsStore.inMemory();
    sent = [];
    now = asked;
    launched = null;
    pending = null;
    answer = (_) => json(subscriber(entitled: false));
  });

  group('the customer', () {
    test('is an anonymous RevenueCat ID, made once and kept', () async {
      await service().start();
      final customer = await settings.get(sideloadCustomer);
      expect(customer, matches(RegExp(r'^\$RCAnonymousID:[0-9a-f]{32}$')));
      await service().start();
      expect(await settings.get(sideloadCustomer), customer);
    });

    test('is asked about by its ID, with the key', () async {
      final store = service(key: 'strp_sb_test');
      await store.start();
      await store.info();
      final customer = await settings.get(sideloadCustomer);
      expect(
        sent.single.url.toString(),
        'https://api.revenuecat.com/v1/subscribers/'
        '${Uri.encodeComponent(customer!)}',
      );
      expect(sent.single.url.toString(), contains('%24RCAnonymousID%3A'));
      expect(sent.single.headers['Authorization'], 'Bearer strp_sb_test');
      expect(sent.single.headers['X-Is-Sandbox'], 'true');
    });

    test('a production key says it is not the sandbox', () async {
      final store = service();
      await store.start();
      await store.info();
      expect(sent.single.headers['X-Is-Sandbox'], 'false');
    });
  });

  group('the entitlement', () {
    test('is active until it expires, by the answer\'s own clock', () async {
      answer = (_) =>
          json(subscriber(expires: asked.add(const Duration(days: 14))));
      final store = service();
      await store.start();
      expect((await store.info()).active, isTrue);
    });

    test('is inactive once expired, or without one', () async {
      answer = (_) =>
          json(subscriber(expires: asked.subtract(const Duration(days: 1))));
      final store = service();
      await store.start();
      expect((await store.info()).active, isFalse);
      answer = (_) => json(subscriber(entitled: false));
      expect((await store.restore()).active, isFalse);
    });

    test('one that never expires is active', () async {
      answer = (_) => json(subscriber());
      final store = service();
      await store.start();
      expect((await store.info()).active, isTrue);
    });

    test('an empty management URL is none', () async {
      final store = service();
      await store.start();
      expect((await store.info()).manageUrl, isNull);
      answer = (_) => json(subscriber(manage: 'https://billing.example/p'));
      expect(
        (await store.restore()).manageUrl,
        Uri.parse('https://billing.example/p'),
      );
    });

    test('the last answer is kept, and trusted offline', () async {
      answer = (_) =>
          json(subscriber(expires: asked.add(const Duration(days: 14))));
      final first = service();
      await first.start();
      await first.info();

      answer = (_) => throw http.ClientException('offline');
      final second = service();
      await second.start();
      now = asked.add(const Duration(days: 10));
      expect((await second.info()).active, isTrue);
      // Past its expiry by the device's clock, with the answer too old to go by.
      now = asked.add(const Duration(days: 15));
      expect((await second.info()).active, isFalse);
    });

    test('a clock set back doesn\'t keep an expired answer alive', () async {
      answer = (_) =>
          json(subscriber(expires: asked.add(const Duration(days: 14))));
      final store = service();
      await store.start();
      await store.info();
      answer = (_) => throw http.ClientException('offline');
      // Within the answer's own three days, either side, its clock is the one.
      now = asked.subtract(const Duration(days: 2));
      expect((await store.info()).active, isTrue);
      now = asked.subtract(const Duration(days: 30));
      expect((await store.info()).active, isFalse);
    });

    test(
      'a device whose clock is wrong isn\'t taken for an old answer',
      () async {
        // A trial RevenueCat says has 14 days left, on phones days behind and a month
        // ahead of RevenueCat's clock.
        for (final skew in [
          const Duration(days: -4),
          const Duration(days: 30),
        ]) {
          settings = SettingsStore.inMemory();
          now = asked.add(skew);
          answer = (_) =>
              json(subscriber(expires: asked.add(const Duration(days: 14))));
          final store = service();
          await store.start();
          expect((await store.info()).active, isTrue, reason: '$skew');
          // Nor is it asked for again as though it were old.
          final asks = sent.length;
          await store.resumed();
          expect(sent, hasLength(asks), reason: '$skew');
          // It still runs out, by the time gone by on the phone's own clock.
          answer = (_) => throw http.ClientException('offline');
          now = now.add(const Duration(days: 13));
          expect((await store.info()).active, isTrue, reason: '$skew');
          now = now.add(const Duration(days: 2));
          expect((await store.info()).active, isFalse, reason: '$skew');
          await pumpEventQueue();
        }
      },
    );

    test('an answer kept before its arrival was noted reads as it did', () {
      final kept = SideloadAnswer.fromJson({
        'asked': asked.toIso8601String(),
        'entitled': true,
        'expires': asked.add(const Duration(days: 14)).toIso8601String(),
      })!;
      expect(kept.received, asked);
      expect(kept.activeAt(asked.add(const Duration(days: 1))), isTrue);
    });

    test('an expiry that can\'t be read isn\'t taken for none', () async {
      final body = subscriber(expires: asked);
      (((body['subscriber']! as Map)['entitlements'] as Map)['premium']
              as Map)['expires_date'] =
          'next Tuesday';
      answer = (_) => json(body);
      final store = service();
      await store.start();
      expect((await store.info()).active, isFalse);
      expect((await settings.get(sideloadAnswer))!.activeAt(now), isFalse);
      expect(
        SideloadAnswer.fromJson({
          'asked': asked.toIso8601String(),
          'entitled': true,
          'expires': 'next Tuesday',
        })!.activeAt(now),
        isFalse,
      );
    });

    test('an answer asked for before a redemption doesn\'t undo it', () async {
      final store = service();
      await store.start();
      // The ask is answered, inactive, only after the link has been redeemed.
      final held = Completer<http.Response>();
      final redeemed = json(
        subscriber(expires: asked.add(const Duration(days: 14))),
      );
      pending = (request) =>
          request.method == 'GET' ? held.future : Future.value(redeemed);
      final updates = <PremiumInfo>[];
      store.updates.listen(updates.add);
      final asking = store.resumed();
      await pumpEventQueue();
      expect((await store.redeem('a-token')).active, isTrue);
      held.complete(json(subscriber(entitled: false)));
      await asking;
      await pumpEventQueue();
      expect(updates.every((info) => info.active), isTrue);
      expect((await settings.get(sideloadAnswer))!.entitled, isTrue);
      pending = null;
      expect((await store.info()).active, isTrue);
    });

    test(
      'nor does one that lands while the redemption is being kept',
      () async {
        final slow = _FailingSettings(settings);
        final held = Completer<http.Response>();
        final store = SideloadPurchases(
          apiKey: 'strp_test',
          purchaseLink: Uri.parse('https://pay.example/link'),
          settings: slow,
          client: MockClient(
            (request) async => request.method == 'GET'
                ? held.future
                : json(
                    subscriber(expires: asked.add(const Duration(days: 14))),
                  ),
          ),
          now: () => now,
        );
        await store.start();
        final asking = store.restore();
        await pumpEventQueue();
        slow.gate = Completer<void>();
        final redeeming = store.redeem('a-token');
        await pumpEventQueue();
        // The ask's answer arrives with the redemption's still being written.
        held.complete(json(subscriber(entitled: false)));
        expect((await asking).active, isTrue);
        slow.gate!.complete();
        expect((await redeeming).active, isTrue);
        expect((await store.info()).active, isTrue);
        expect((await settings.get(sideloadAnswer))!.entitled, isTrue);
      },
    );

    test('nor does the kept answer, read while a link is redeemed', () async {
      // An inactive answer is kept from before.
      final before = service();
      await before.start();
      await before.info();

      final slow = _FailingSettings(settings)..reading = Completer<void>();
      final store = SideloadPurchases(
        apiKey: 'strp_test',
        purchaseLink: Uri.parse('https://pay.example/link'),
        settings: slow,
        client: MockClient(
          (_) async =>
              json(subscriber(expires: asked.add(const Duration(days: 14)))),
        ),
        now: () => now,
      );
      final starting = store.start();
      expect((await store.redeem('a-token')).active, isTrue);
      slow.reading!.complete();
      await starting;
      expect((await store.info()).active, isTrue);
    });

    test('asks at once are one ask', () async {
      final store = service();
      await store.start();
      final held = Completer<http.Response>();
      pending = (_) => held.future;
      final first = store.restore();
      final second = store.restore();
      final third = store.resumed();
      await pumpEventQueue();
      expect(sent, hasLength(1));
      held.complete(json(subscriber()));
      expect((await first).active, isTrue);
      expect((await second).active, isTrue);
      await third;
      pending = null;
      await store.restore();
      expect(sent, hasLength(2));
    });

    test('with no answer kept, failing to ask is a network failure', () async {
      answer = (_) => throw http.ClientException('offline');
      final store = service();
      await store.start();
      await expectLater(
        store.info(),
        throwsA(
          isA<PurchaseFailure>().having(
            (e) => e.kind,
            'kind',
            PurchaseFailureKind.network,
          ),
        ),
      );
    });

    test('a fresh answer isn\'t asked for again; an old one is', () async {
      answer = (_) => json(subscriber(entitled: false));
      final store = service();
      await store.start();
      await store.info();
      expect(sent, hasLength(1));
      now = asked.add(const Duration(minutes: 4));
      await store.info();
      await store.resumed();
      expect(sent, hasLength(1));

      // Old: the kept answer comes back at once, and the new one as an update.
      now = asked.add(const Duration(minutes: 6));
      final later = now;
      answer = (_) => json(
        subscriber(expires: later.add(const Duration(days: 14)), at: later),
      );
      final updates = <PremiumInfo>[];
      store.updates.listen(updates.add);
      expect((await store.info()).active, isFalse);
      await pumpEventQueue();
      expect(sent, hasLength(2));
      expect(updates.single.active, isTrue);
    });

    test('asking again that fails leaves the answer standing', () async {
      final store = service();
      await store.start();
      await store.info();
      now = asked.add(const Duration(hours: 1));
      answer = (_) => http.Response('', 503);
      final updates = <PremiumInfo>[];
      store.updates.listen(updates.add);
      await store.resumed();
      expect(updates, isEmpty);
    });
  });

  group('the offer', () {
    test('is the current offering\'s monthly price and trial', () async {
      answer = (request) => request.url.path.endsWith('/offerings')
          ? json(offerings)
          : json(products());
      final store = service();
      await store.start();
      final offer = await store.offer();
      expect(offer!.price, r'$2.99');
      expect(offer.trial, const BillingPeriod(2, BillingUnit.week));
      expect(sent.last.url.path, endsWith('/products'));
      expect(sent.last.url.path, startsWith('/rcbilling/v1/subscribers/'));
      expect(sent.last.url.queryParameters, {'id': 'price_test'});
    });

    test('has no trial without one', () async {
      answer = (request) => request.url.path.endsWith('/offerings')
          ? json(offerings)
          : json(products(trial: null));
      final store = service();
      await store.start();
      expect((await store.offer())!.trial, isNull);
    });

    test(
      'is none without a monthly package: the price is a month\'s',
      () async {
        answer = (_) => json({
          'current_offering_id': 'default',
          'offerings': [
            {
              'identifier': 'default',
              'packages': [
                {
                  'identifier': r'$rc_annual',
                  'platform_product_identifier': 'price_other',
                },
              ],
            },
          ],
        });
        final store = service();
        await store.start();
        expect(await store.offer(), isNull);
        expect(sent, hasLength(1));
      },
    );

    test('is none without a current offering', () async {
      answer = (_) => json({'current_offering_id': null, 'offerings': []});
      final store = service();
      await store.start();
      expect(await store.offer(), isNull);
      expect(sent, hasLength(1));
    });

    test('periods and prices read as the paywall says them', () {
      expect(
        BillingPeriod.tryParse('P7D'),
        const BillingPeriod(7, BillingUnit.day),
      );
      expect(
        BillingPeriod.tryParse('P1M'),
        const BillingPeriod(1, BillingUnit.month),
      );
      expect(
        BillingPeriod.tryParse('P1Y'),
        const BillingPeriod(1, BillingUnit.year),
      );
      expect(BillingPeriod.tryParse('P1M2D'), isNull);
      expect(BillingPeriod.tryParse(null), isNull);
      expect(formatPrice(2990000, 'USD', 'en-US'), r'$2.99');
      expect(formatPrice(2990000, 'EUR', 'de-DE'), '2,99 €');
      expect(formatPrice(2990000, 'USD', 'not a locale'), r'$2.99');
    });
  });

  group('a settings store that fails', () {
    test('at start: nothing is asked of RevenueCat without a customer, and it '
        'is made once the store works', () async {
      final failing = _FailingSettings(settings)..fails = true;
      final store = SideloadPurchases(
        apiKey: 'strp_test',
        purchaseLink: Uri.parse('https://pay.example/link'),
        settings: failing,
        client: MockClient((request) async {
          sent.add(request);
          return answer(request);
        }),
        now: () => now,
      );
      await expectLater(store.start(), throwsA(isA<PurchaseFailure>()));
      await expectLater(store.restore(), throwsA(isA<PurchaseFailure>()));
      await expectLater(store.resumed(), completes);
      await expectLater(
        store.redeem('a-token'),
        throwsA(isA<RedemptionFailure>()),
      );
      expect(sent, isEmpty);

      failing.fails = false;
      answer = (_) =>
          json(subscriber(expires: asked.add(const Duration(days: 14))));
      expect((await store.redeem('a-token')).active, isTrue);
      expect(
        jsonDecode(sent.single.body)['app_user_id'],
        await settings.get(sideloadCustomer),
      );
    });

    test('keeping an answer: the answer still stands', () async {
      final failing = _FailingSettings(settings);
      final store = SideloadPurchases(
        apiKey: 'strp_test',
        purchaseLink: Uri.parse('https://pay.example/link'),
        settings: failing,
        client: MockClient((_) async => json(subscriber())),
        now: () => now,
      );
      await store.start();
      failing.fails = true;
      expect((await store.restore()).active, isTrue);
    });
  });

  test('checkout opens the purchase link, with no customer on it', () async {
    final store = service();
    await store.start();
    await store.openCheckout();
    expect(launched, Uri.parse('https://pay.example/link'));
  });

  group('redeeming', () {
    test('posts the token for this customer, and takes the answer', () async {
      answer = (_) =>
          json(subscriber(expires: asked.add(const Duration(days: 14))));
      final store = service();
      await store.start();
      final info = await store.redeem('a-token');
      expect(info.active, isTrue);
      final request = sent.single;
      expect(request.method, 'POST');
      expect(request.url.path, '/v1/subscribers/redeem_purchase');
      expect(jsonDecode(request.body), {
        'redemption_token': 'a-token',
        'app_user_id': await settings.get(sideloadCustomer),
      });
      // Kept, as any answer is.
      expect((await settings.get(sideloadAnswer))!.entitled, isTrue);
    });

    test('redeemed with an answer that can\'t be read: the store is asked, '
        'after any ask from before', () async {
      final store = service();
      await store.start();
      final early = Completer<http.Response>();
      var gets = 0;
      pending = (request) {
        if (request.method == 'POST') return Future.value(json({'ok': true}));
        gets++;
        return gets == 1
            ? early.future
            : Future.value(
                json(subscriber(expires: asked.add(const Duration(days: 14)))),
              );
      };
      final asking = store.restore();
      await pumpEventQueue();
      final redeeming = store.redeem('a-token');
      await pumpEventQueue();
      // The ask from before the redemption, inactive, lands; a new one follows it.
      early.complete(json(subscriber(entitled: false)));
      expect((await asking).active, isFalse);
      expect((await redeeming).active, isTrue);
      expect(gets, 2);
      pending = null;
      expect((await store.info()).active, isTrue);
    });

    test('buying isn\'t this store\'s way, and says so as a future', () async {
      final store = service();
      await store.start();
      final buying = store.purchase(const PremiumOffer(price: r'$2.99'));
      await expectLater(buying, throwsA(isA<PurchaseFailure>()));
    });

    Future<RedemptionFailure> failure(http.Response response) async {
      answer = (_) => response;
      final store = service();
      await store.start();
      try {
        await store.redeem('a-token');
      } on RedemptionFailure catch (e) {
        return e;
      }
      fail('redeemed');
    }

    test('an expired or spent link says where the new one went', () async {
      final e = await failure(
        json({
          'code': 7853,
          'message': 'The link has expired.',
          'purchase_redemption_error_info': {
            'obfuscated_email': 't•••@e•••.com',
          },
        }, 403),
      );
      expect(e.kind, RedemptionFailureKind.expired);
      expect(e.email, 't•••@e•••.com');
    });

    test('the other failures', () async {
      expect(
        (await failure(json({'code': 7852}, 403))).kind,
        RedemptionFailureKind.alreadyRedeemed,
      );
      expect(
        (await failure(json({'code': 7849}, 400))).kind,
        RedemptionFailureKind.invalid,
      );
      expect(
        (await failure(http.Response('', 502))).kind,
        RedemptionFailureKind.network,
      );
      answer = (_) => throw http.ClientException('offline');
      final store = service();
      await store.start();
      await expectLater(
        store.redeem('a-token'),
        throwsA(
          isA<RedemptionFailure>().having(
            (e) => e.kind,
            'kind',
            RedemptionFailureKind.network,
          ),
        ),
      );
    });
  });
}

/// A settings store that can be made to fail.
class _FailingSettings implements SettingsStore {
  _FailingSettings(this._inner);

  final SettingsStore _inner;
  bool fails = false;

  /// What writing waits for, if anything.
  Completer<void>? gate;

  /// What reading the kept answer waits for, if anything.
  Completer<void>? reading;

  @override
  Future<T> get<T>(Setting<T> setting) async {
    if (setting.key == sideloadAnswer.key) await reading?.future;
    if (fails) throw StateError('settings');
    return _inner.get(setting);
  }

  @override
  Future<void> set<T>(Setting<T> setting, T value) async {
    await gate?.future;
    if (fails) throw StateError('settings');
    await _inner.set(setting, value);
  }

  @override
  Stream<T> watch<T>(Setting<T> setting) => _inner.watch(setting);
}
