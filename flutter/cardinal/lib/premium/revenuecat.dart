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
    return PremiumOffer(
      price: package.storeProduct.priceString,
      trial: await _trial(package.storeProduct),
      handle: package,
    );
  });

  /// The free trial [product] offers this customer, if any. Google Play's default
  /// option already leaves out offers the customer isn't eligible for; the App Store's
  /// introductory offer has to be asked about.
  Future<TrialPeriod?> _trial(StoreProduct product) async {
    switch (store) {
      case PremiumStore.googlePlay:
        final free = product.defaultOption?.freePhase?.billingPeriod;
        return free == null ? null : _period(free.value, free.unit);
      case PremiumStore.appStore:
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
        return _period(
          intro.periodNumberOfUnits * intro.cycles,
          intro.periodUnit,
        );
      case PremiumStore.webBilling:
        return null;
    }
  }

  static TrialPeriod? _period(int count, PeriodUnit unit) => switch (unit) {
    PeriodUnit.day => TrialPeriod(count, TrialUnit.day),
    PeriodUnit.week => TrialPeriod(count, TrialUnit.week),
    PeriodUnit.month => TrialPeriod(count, TrialUnit.month),
    PeriodUnit.year => TrialPeriod(count, TrialUnit.year),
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
