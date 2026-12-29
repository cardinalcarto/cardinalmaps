/// The store through RevenueCat (`purchases_flutter`), with anonymous app user IDs, and
/// which store a build has. The sideload flavor's is `sideload.dart`.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:purchases_flutter/purchases_flutter.dart';

import '../store/store.dart';
import '../user_agent.dart';
import 'purchases.dart';
import 'sideload.dart';

/// RevenueCat's public SDK key for the Play flavor's app (com.cardinalcarto.cardinal):
/// Google Play's (`goog_…`), or the Test Store's (`test_…`) for profile builds against
/// it. Empty means no store in this build.
const revenueCatAndroidKey = String.fromEnvironment(
  'CARDINAL_REVENUECAT_ANDROID_KEY',
);

/// RevenueCat's public key for the sideload flavor's Web Billing app (`strp_…`, or the
/// sandbox's `strp_sb_…`). Empty means no store in this build.
const revenueCatSideloadKey = String.fromEnvironment(
  'CARDINAL_REVENUECAT_SIDELOAD_KEY',
);

/// The sideload flavor's Web Purchase Link, with no customer on it
/// (`https://pay.rev.cat/…`): where its checkout opens. Empty means no store in this
/// build.
const revenueCatSideloadPurchaseLink = String.fromEnvironment(
  'CARDINAL_REVENUECAT_SIDELOAD_PURCHASE_LINK',
);

/// The scheme of the sideload flavor's redemption links (`rc-…`), which
/// `android/app/build.gradle.kts` reads too, for the manifest.
const revenueCatSideloadScheme = String.fromEnvironment(
  'CARDINAL_REVENUECAT_SIDELOAD_SCHEME',
);

/// RevenueCat's public SDK key for the iOS app: the App Store's (`appl_…`), or the Test
/// Store's. Empty means no store in this build.
const revenueCatIosKey = String.fromEnvironment('CARDINAL_REVENUECAT_IOS_KEY');

/// The Android product flavors (`android/app/build.gradle.kts`), as `appFlavor` names them.
const playFlavor = 'play';
const sideloadFlavor = 'sideload';

/// Where a build on [platform], of [flavor], buys, with the key it buys with; null if
/// it has no store. Only the stable iOS app uses the App Store key. Beta has
/// a separate bundle ID and no store yet. Android takes its store from the flavor.
/// Sideload needs its purchase link and scheme as well as its key.
({PremiumStore store, String key})? storeFor({
  required TargetPlatform platform,
  required String? flavor,
  required String androidKey,
  required String sideloadKey,
  required String iosKey,
  String sideloadPurchaseLink = '',
  String sideloadScheme = '',
}) {
  final (store, key) = switch ((platform, flavor)) {
    (TargetPlatform.android, playFlavor) => (
      PremiumStore.googlePlay,
      androidKey,
    ),
    (TargetPlatform.android, sideloadFlavor) => (
      PremiumStore.webBilling,
      purchaseLinkOf(sideloadPurchaseLink) == null || sideloadScheme.isEmpty
          ? ''
          : sideloadKey,
    ),
    // Runner pins its name in Xcode. Without an explicit flavor Flutter uses null.
    (TargetPlatform.iOS, null || 'Runner') => (PremiumStore.appStore, iosKey),
    _ => (null, ''),
  };
  if (store == null || key.isEmpty) return null;
  return (store: store, key: key);
}

/// [link] as a Web Purchase Link, or null if it isn't a web address: a define that's
/// empty or mistyped leaves the build without a store, not unable to start.
Uri? purchaseLinkOf(String link) {
  final uri = Uri.tryParse(link.trim());
  if (uri == null || !uri.isScheme('https') || uri.host.isEmpty) return null;
  return uri;
}

/// This build's store: RevenueCat if it has a key for this platform, else none. The
/// sideload flavor's keeps its customer and its last answer in [settings].
PurchasesService purchasesForThisBuild(SettingsStore settings) {
  if (kIsWeb) return const NoPurchases();
  final found = storeFor(
    platform: defaultTargetPlatform,
    flavor: appFlavor,
    androidKey: revenueCatAndroidKey,
    sideloadKey: revenueCatSideloadKey,
    iosKey: revenueCatIosKey,
    sideloadPurchaseLink: revenueCatSideloadPurchaseLink,
    sideloadScheme: revenueCatSideloadScheme,
  );
  if (found == null) return const NoPurchases();
  if (found.store == PremiumStore.webBilling) {
    return SideloadPurchases(
      apiKey: found.key,
      purchaseLink: purchaseLinkOf(revenueCatSideloadPurchaseLink)!,
      settings: settings,
      client: cardinalHttpClient(),
    );
  }
  return RevenueCatPurchases(store: found.store, apiKey: found.key);
}

/// The Play and App Store flavors' store.
class RevenueCatPurchases implements PurchasesService {
  RevenueCatPurchases({required this.store, required this.apiKey});

  @override
  final PremiumStore store;
  final String apiKey;

  final _updates = StreamController<PremiumInfo>.broadcast();

  @override
  Stream<PremiumInfo> get updates => _updates.stream;

  @override
  Future<void> start() => _guard(() async {
    // No app user ID: RevenueCat makes an anonymous one and keeps it.
    final configuration = PurchasesConfiguration(apiKey)
      // Only used with attribution networks, which the app has none of.
      ..automaticDeviceIdentifierCollectionEnabled = false;
    await Purchases.configure(configuration);
    Purchases.addCustomerInfoUpdateListener(
      (info) => _updates.add(_info(info)),
    );
  });

  @override
  Future<PremiumInfo> info() =>
      _guard(() async => _info(await Purchases.getCustomerInfo()));

  @override
  Future<PremiumOffer?> offer() => _guard(() async {
    final offering = (await Purchases.getOfferings()).current;
    final package = offering?.monthly;
    if (package == null) return null;
    final product = package.storeProduct;
    if (store == PremiumStore.googlePlay) return _playOffer(package);
    return PremiumOffer(
      price: product.priceString,
      trial: await _appStoreTrial(product),
      handle: package,
    );
  });

  /// Buying the package applies RevenueCat's default option for this customer.
  /// Use its phases to describe the purchase. A product without option details
  /// (including the Test Store) still has a price and can still be purchased.
  static PremiumOffer _playOffer(Package package) {
    final product = package.storeProduct;
    final option = product.defaultOption;
    final phases = option?.pricingPhases ?? const <PricingPhase>[];
    // A partial list ending in a trial or a discount has no renewal price.
    // Use the product price for renewal and keep the introductory terms.
    final last = phases.lastOrNull;
    final hasBase =
        last != null &&
        (last.recurrenceMode == RecurrenceMode.infiniteRecurring ||
            option?.isPrepaid == true ||
            last == option?.fullPricePhase);
    final base = option?.fullPricePhase ?? (hasBase ? last : null);
    final period =
        BillingPeriod.tryParse(base?.billingPeriod?.iso8601) ??
        BillingPeriod.tryParse(option?.billingPeriod?.iso8601) ??
        BillingPeriod.tryParse(product.subscriptionPeriod) ??
        const BillingPeriod(1, BillingUnit.month);
    final installments = option?.installmentsInfo;
    BillingPeriod? trial;
    final intros = <IntroductoryCharge>[];
    // Play returns the introductory phases in order, then the regular price.
    final introductory = phases.isEmpty
        ? [?option?.freePhase, ?option?.introPhase]
        : hasBase
        ? phases.take(phases.length - 1)
        : phases;
    for (final phase in introductory) {
      final interval =
          BillingPeriod.tryParse(phase.billingPeriod?.iso8601) ?? period;
      final cycles = switch (phase.billingCycleCount) {
        final n? when n > 0 => n,
        _ => 1,
      };
      if (phase.price.amountMicros == 0) {
        trial = interval.times(cycles);
      } else {
        intros.add((
          price: phase.price.formatted,
          period: interval,
          cycles: cycles,
        ));
      }
    }
    final price = base?.price.formatted;
    return PremiumOffer(
      price: price == null || price.isEmpty ? product.priceString : price,
      period: period,
      trial: trial,
      introductoryPrices: intros,
      prepaid: option?.isPrepaid ?? false,
      installments: installments == null
          ? null
          : (
              initial: installments.commitmentPaymentsCount,
              renewal: installments.renewalCommitmentPaymentsCount,
            ),
      handle: package,
    );
  }

  Future<BillingPeriod?> _appStoreTrial(StoreProduct product) async {
    final intro = product.introductoryPrice;
    if (intro == null || intro.price != 0) return null;
    final eligibility =
        await Purchases.checkTrialOrIntroductoryPriceEligibility([
          product.identifier,
        ]);
    if (eligibility[product.identifier]?.status !=
        IntroEligibilityStatus.introEligibilityStatusEligible) {
      return null;
    }
    return _period(intro.periodNumberOfUnits * intro.cycles, intro.periodUnit);
  }

  static BillingPeriod? _period(int count, PeriodUnit unit) => switch (unit) {
    PeriodUnit.day => BillingPeriod(count, BillingUnit.day),
    PeriodUnit.week => BillingPeriod(count, BillingUnit.week),
    PeriodUnit.month => BillingPeriod(count, BillingUnit.month),
    PeriodUnit.year => BillingPeriod(count, BillingUnit.year),
    PeriodUnit.unknown => null,
  };

  @override
  Future<PremiumInfo> purchase(PremiumOffer offer) => _guard(() async {
    final result = await Purchases.purchase(
      PurchaseParams.package(offer.handle! as Package),
    );
    return _info(result.customerInfo);
  });

  @override
  Future<PremiumInfo> restore() =>
      _guard(() async => _info(await Purchases.restorePurchases()));

  static PremiumInfo _info(CustomerInfo info) => PremiumInfo(
    active: info.entitlements.active.containsKey(premiumEntitlement),
    manageUrl: switch (info.managementURL) {
      final url? => Uri.tryParse(url),
      null => null,
    },
  );

  /// Runs [call], turning RevenueCat's errors into [PurchaseFailure]s.
  static Future<T> _guard<T>(Future<T> Function() call) async {
    try {
      return await call();
    } on PlatformException catch (e) {
      throw PurchaseFailure(switch (PurchasesErrorHelper.getErrorCode(e)) {
        PurchasesErrorCode.purchaseCancelledError =>
          PurchaseFailureKind.cancelled,
        PurchasesErrorCode.paymentPendingError => PurchaseFailureKind.pending,
        PurchasesErrorCode.productAlreadyPurchasedError =>
          PurchaseFailureKind.alreadyOwned,
        PurchasesErrorCode.networkError ||
        PurchasesErrorCode.offlineConnectionError =>
          PurchaseFailureKind.network,
        PurchasesErrorCode.purchaseNotAllowedError ||
        PurchasesErrorCode.insufficientPermissionsError =>
          PurchaseFailureKind.notAllowed,
        _ => PurchaseFailureKind.other,
      }, '${e.code}: ${e.message}');
    }
  }
}
