import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/paywall.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/premium/revenuecat.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

const month = {'unit': 'MONTH', 'value': 1, 'iso8601': 'P1M'};
const week = {'unit': 'WEEK', 'value': 1, 'iso8601': 'P1W'};
const year = {'unit': 'YEAR', 'value': 1, 'iso8601': 'P1Y'};
const quarter = {'unit': 'MONTH', 'value': 3, 'iso8601': 'P3M'};
const renewal = {
  'billingPeriod': month,
  'recurrenceMode': 1,
  'billingCycleCount': 0,
  'price': {
    'formatted': '4,99 €',
    'amountMicros': 4990000,
    'currencyCode': 'EUR',
  },
};
const trial = {
  'billingPeriod': week,
  'recurrenceMode': 2,
  'billingCycleCount': 2,
  'price': {'formatted': '0,00 €', 'amountMicros': 0, 'currencyCode': 'EUR'},
  'offerPaymentMode': 'FREE_TRIAL',
};
const intro = {
  'billingPeriod': month,
  'recurrenceMode': 2,
  'billingCycleCount': 1,
  'price': {
    'formatted': '1,99 €',
    'amountMicros': 1990000,
    'currencyCode': 'EUR',
  },
  'offerPaymentMode': 'DISCOUNTED_RECURRING_PAYMENT',
};

/// Drive the actual RevenueCat adapter through to the native checkout call.
Future<void> checkOffer(
  WidgetTester tester,
  List<Map<String, Object>>? phases, {
  required String schedule,
  required String action,
  required String terms,
  bool prepaid = false,
  ({int initial, int renewal})? commitment,
  String subscriptionPeriod = 'P1M',
}) async {
  final calls = <MethodCall>[];
  final package = {
    'identifier': r'$rc_monthly',
    'packageType': 'MONTHLY',
    'presentedOfferingContext': {'offeringIdentifier': 'current'},
    'product': {
      'identifier': 'premium:monthly',
      'description': 'Premium',
      'title': 'Premium',
      'price': 4.99,
      'priceString': '4,99 €',
      'currencyCode': 'EUR',
      'subscriptionPeriod': subscriptionPeriod,
      if (phases != null)
        'defaultOption': {
          'id': 'monthly:offer',
          'storeProductId': 'premium:monthly',
          'productId': 'premium',
          'pricingPhases': phases,
          'tags': [],
          'isBasePlan': phases.length == 1,
          'isPrepaid': prepaid,
          if (commitment != null)
            'installmentsInfo': {
              'commitmentPaymentsCount': commitment.initial,
              'renewalCommitmentPaymentsCount': commitment.renewal,
            },
        },
    },
  };
  tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
    const MethodChannel('purchases_flutter'),
    (call) async {
      if (call.method == 'getOfferings') {
        return {
          'all': {},
          'current': {
            'identifier': 'current',
            'serverDescription': '',
            'metadata': {},
            'availablePackages': [package],
            'monthly': package,
          },
        };
      }
      calls.add(call);
      throw PlatformException(code: '1'); // Customer cancels in Play.
    },
  );
  final store = RevenueCatPurchases(
    store: PremiumStore.googlePlay,
    apiKey: 'goog_fake',
  );
  final entitlements = Entitlements(store);
  addTearDown(entitlements.dispose);
  await tester.pumpWidget(
    MaterialApp(
      home: Scaffold(
        body: PaywallSheet(
          entitlements: entitlements,
          feature: PremiumFeature.topo,
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
  expect(find.text(schedule), findsOneWidget);
  expect(find.textContaining(terms), findsOneWidget);
  expect(
    tester.getBottomLeft(find.textContaining(terms)).dy,
    lessThan(tester.getTopLeft(find.text(action)).dy),
  );
  expect(calls, isEmpty);
  await tester.ensureVisible(find.text(action));
  await tester.tap(find.text(action));
  await tester.pumpAndSettle();
  expect(calls.single.method, 'purchasePackage');
  expect(calls.single.arguments['packageIdentifier'], r'$rc_monthly');
  expect(
    calls.single.arguments['presentedOfferingContext']['offeringIdentifier'],
    'current',
  );
  expect(find.text(schedule), findsOneWidget);
  expect(find.text('Try again'), findsNothing);
}

void main() {
  testWidgets('a paid first month keeps the package purchasable', (
    tester,
  ) async {
    await checkOffer(
      tester,
      [intro, renewal],
      schedule: '1,99 € for 1 month, then 4,99 €/month.',
      action: 'Subscribe',
      terms: 'Renews automatically',
    );
  });

  testWidgets('trial, discounted renewals and regular price appear in order', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(320, 568);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await checkOffer(
      tester,
      [
        trial,
        {...intro, 'billingCycleCount': 3},
        renewal,
      ],
      schedule: 'Free for 2 weeks, then 1,99 €/month for 3 months, then 4,99 €/month.',
      action: 'Start free trial',
      terms: 'before the trial ends',
    );
  });

  testWidgets('a one-time introductory charge covers the whole period', (
    tester,
  ) async {
    final upfront = {
      ...intro,
      'billingPeriod': quarter,
      'recurrenceMode': 3,
      'billingCycleCount': 0,
      'offerPaymentMode': 'SINGLE_PAYMENT',
    };
    await checkOffer(
      tester,
      [upfront, renewal],
      schedule: '1,99 € for 3 months, then 4,99 €/month.',
      action: 'Subscribe',
      terms: 'Renews automatically each month after the offer',
    );
  });

  testWidgets('a one-off free trial ends at the actual recurring price', (
    tester,
  ) async {
    final once = {...trial, 'recurrenceMode': 3, 'billingCycleCount': 0};
    final annual = {
      ...renewal,
      'billingPeriod': year,
      'price': {
        'formatted': '39,99 €',
        'amountMicros': 39990000,
        'currencyCode': 'EUR',
      },
    };
    await checkOffer(
      tester,
      [once, annual],
      schedule: 'Free for 1 week, then 39,99 €/year.',
      action: 'Start free trial',
      terms: 'Billed automatically each year after the trial',
    );
  });

  testWidgets('a prepaid plan has no renewal', (tester) async {
    await checkOffer(
      tester,
      [
        {...renewal, 'recurrenceMode': 3},
      ],
      prepaid: true,
      schedule: '4,99 € for 1 month.',
      action: 'Buy prepaid plan',
      terms: 'Does not renew automatically',
    );
    expect(find.textContaining('Cancel anytime'), findsNothing);
  });

  for (final count in [0, 12]) {
    testWidgets('installments with $count payments committed at renewal', (
      tester,
    ) async {
      await checkOffer(
        tester,
        [renewal],
        commitment: (initial: 12, renewal: count),
        schedule: '4,99 €/month.',
        action: 'Subscribe',
        terms: count == 0
            ? '12 payments required. Renews automatically each month after that.'
            : '12 payments required. Renews automatically for another 12 payments.',
      );
      expect(
        find.textContaining('Remaining payments are still due'),
        findsOneWidget,
      );
      expect(find.textContaining('Cancel anytime'), findsNothing);
    });
  }

  testWidgets('the product period survives missing option details', (
    tester,
  ) async {
    await checkOffer(
      tester,
      null,
      subscriptionPeriod: 'P3M',
      schedule: '4,99 € every 3 months.',
      action: 'Subscribe',
      terms: 'Renews automatically every 3 months',
    );
  });

  testWidgets('a trial alone cannot replace the regular product price', (
    tester,
  ) async {
    await checkOffer(
      tester,
      [trial],
      schedule: 'Free for 2 weeks, then 4,99 €/month.',
      action: 'Start free trial',
      terms: 'Billed automatically each month after the trial',
    );
  });

  testWidgets('a paid intro alone cannot replace the regular product price', (
    tester,
  ) async {
    await checkOffer(
      tester,
      [intro],
      schedule: '1,99 € for 1 month, then 4,99 €/month.',
      action: 'Subscribe',
      terms: 'Renews automatically each month after the offer',
    );
  });

  for (final phases in [
    null,
    <Map<String, Object>>[],
    [renewal],
  ]) {
    testWidgets(
      'monthly package with ${phases?.length ?? 'no'} pricing phases',
      (tester) async {
        await checkOffer(
          tester,
          phases,
          schedule: '4,99 €/month.',
          action: 'Subscribe',
          terms: 'Renews automatically each month',
        );
      },
    );
  }
}
