/// What the app needs of a store, behind an interface so tests can fake it; RevenueCat's
/// is `revenuecat.dart`. See `docs/premium.md`.
library;

import 'package:flutter/foundation.dart';

/// The RevenueCat entitlement that unlocks every premium feature.
const premiumEntitlement = 'premium';

/// Counts each copy of a place across the whole shared map.
const freeSharedMapPlaces = 10;

/// The features `premium` unlocks.
enum PremiumFeature {
  /// The Cardinal Topo map style.
  topo('Unlock the Topo map, with contours and trails.'),

  /// The Satellite map style: imagery straight from the provider (Stadia Maps today,
  /// `CARDINAL_SATELLITE_TILEJSON`) under our own roads and labels. Its row in the layer
  /// picker gates on it as Topo's does; it also needs the network ([online]). The gate
  /// is the app's only: the provider's key ships in the app, so nothing on a server
  /// checks the entitlement.
  satellite('Unlock satellite imagery, with roads and labels on top.'),

  /// Nearby Transit from somewhere other than where you are (a stub for now). Nearby
  /// Transit from your location is free.
  nearbyElsewhere('Unlock Nearby Transit anywhere, not just where you are.'),

  /// Historical traffic is free outside offline mode.
  offlineHistoricalTraffic('Unlock historical traffic in offline mode.'),

  /// Voices of the user's own for navigation, made from recordings: adding one, and
  /// navigation speaking in one already made. The built-in voices and the system voice
  /// are free.
  userVoices(
    'Unlock personal and shared voices for English guidance only. '
    'Other languages use the system voice.',
  ),

  sharedMaps(
    'Unlock editing on shared maps with more than $freeSharedMapPlaces places '
    'and give others Editor access.',
  );

  const PremiumFeature(this.pitch);

  /// The paywall's line about it, when it's what was tapped.
  final String pitch;

  /// Whether it's used on demand over the network, so offline mode turns it off (see
  /// `docs/offline-mode.md`).
  bool get online => this == satellite;
}

/// Where a build's purchases go.
enum PremiumStore {
  googlePlay('Google Play'),
  appStore('the App Store'),

  /// Stripe through RevenueCat Web Billing, for sideloaded APKs: bought in the browser
  /// and redeemed into the install by a link (`sideload.dart`, [WebCheckout]).
  webBilling('your browser');

  const PremiumStore(this.label);

  /// How the paywall's renewal note names it.
  final String label;
}

/// What the store says of the customer.
@immutable
class PremiumInfo {
  const PremiumInfo({required this.active, this.manageUrl});

  /// Whether [premiumEntitlement] is active.
  final bool active;

  /// Where the customer manages their subscription, if they have one to manage.
  final Uri? manageUrl;

  @override
  bool operator ==(Object other) =>
      other is PremiumInfo &&
      other.active == active &&
      other.manageUrl == manageUrl;

  @override
  int get hashCode => Object.hash(active, manageUrl);

  @override
  String toString() => 'PremiumInfo(active: $active, manageUrl: $manageUrl)';
}

/// A trial's length or the time covered by one payment.
@immutable
class BillingPeriod {
  const BillingPeriod(this.count, this.unit);

  /// A store period in ISO 8601, for example P2W or P1M.
  static BillingPeriod? tryParse(Object? iso) {
    if (iso is! String) return null;
    final match = RegExp(r'^P(\d+)([DWMY])$').firstMatch(iso);
    if (match == null) return null;
    final count = int.tryParse(match[1]!);
    if (count == null || count < 1) return null;
    return BillingPeriod(count, switch (match[2]!) {
      'D' => BillingUnit.day,
      'W' => BillingUnit.week,
      'M' => BillingUnit.month,
      _ => BillingUnit.year,
    });
  }

  final int count;
  final BillingUnit unit;

  /// As the paywall says it: "1 week", "7 days".
  String get label => '$count ${count == 1 ? unit.name : '${unit.name}s'}';

  String get interval => count == 1 ? 'each ${unit.name}' : 'every $label';

  BillingPeriod times(int cycles) => BillingPeriod(count * cycles, unit);

  @override
  bool operator ==(Object other) =>
      other is BillingPeriod && other.count == count && other.unit == unit;

  @override
  int get hashCode => Object.hash(count, unit);
}

enum BillingUnit { day, week, month, year }

typedef IntroductoryCharge = ({String price, BillingPeriod period, int cycles});

/// The subscription as the store sells it to this customer.
@immutable
class PremiumOffer {
  const PremiumOffer({
    required this.price,
    this.period = const BillingPeriod(1, BillingUnit.month),
    this.trial,
    this.introductoryPrices = const [],
    this.prepaid = false,
    this.installments,
    this.handle,
  });

  /// The regular price, formatted by the store in its currency: "$4.99".
  final String price;
  final BillingPeriod period;

  /// The free trial this customer is eligible for, if any.
  final BillingPeriod? trial;

  /// Paid phases after any trial and before regular billing, in store order.
  final List<IntroductoryCharge> introductoryPrices;

  /// Prepaid subscriptions expire without renewing.
  final bool prepaid;

  /// Required payments at signup and on renewal. Zero on renewal means the
  /// customer can cancel after the initial commitment with no further term.
  final ({int initial, int renewal})? installments;

  /// What the service buys it by (RevenueCat's `Package`); opaque to the app.
  final Object? handle;
}

/// Why a purchase or restore didn't unlock [premiumEntitlement].
enum PurchaseFailureKind {
  /// The customer backed out of the store's sheet.
  cancelled,

  /// The store accepted it, but the payment hasn't gone through yet.
  pending,

  /// The store already has this subscription for the customer: restore instead.
  alreadyOwned,

  /// The store or RevenueCat couldn't be reached.
  network,

  /// Purchases aren't allowed on this device or account.
  notAllowed,

  /// Anything else.
  other,
}

class PurchaseFailure implements Exception {
  const PurchaseFailure(this.kind, [this.detail]);

  final PurchaseFailureKind kind;

  /// The store's own words, for logs.
  final String? detail;

  @override
  String toString() => 'PurchaseFailure(${kind.name}: $detail)';
}

/// A store, as the app uses it. Each call throws [PurchaseFailure] when it fails.
abstract interface class PurchasesService {
  /// Where this build buys, or null if it can't use a store at all: no key was built in,
  /// or the platform has none. A null store is never started.
  PremiumStore? get store;

  /// Sets the store up, anonymously. Called once, before anything else.
  Future<void> start();

  /// What the store says now: from its cache if it has one, else asked.
  Future<PremiumInfo> info();

  /// What the store says whenever it changes on its own: renewals, expiry, refunds, a
  /// pending payment going through, the app coming back to the front.
  Stream<PremiumInfo> get updates;

  /// The monthly subscription in the current offering, or null if there isn't one.
  Future<PremiumOffer?> offer();

  /// Buys [offer] through the store's own sheet.
  Future<PremiumInfo> purchase(PremiumOffer offer);

  /// Asks the store for purchases this customer already made.
  Future<PremiumInfo> restore();
}

/// A store whose purchases are made in the browser and reach the install as
/// redemption links: the sideload flavor's. See `docs/premium.md`.
abstract interface class WebCheckout implements PurchasesService {
  /// Opens checkout in the browser. Throws [PurchaseFailure] if nothing opened it.
  Future<void> openCheckout();

  /// Redeems the purchase [token] stands for into this install. Throws
  /// [RedemptionFailure] if it can't.
  Future<PremiumInfo> redeem(String token);
}

/// Why a redemption link didn't redeem.
enum RedemptionFailureKind {
  /// Older than its 60 minutes, or used: the store emails a new one.
  expired,

  /// Used, with no new one said to be coming.
  alreadyRedeemed,

  /// Not a link the store knows.
  invalid,

  /// The store couldn't be reached, or anything else.
  network,
}

class RedemptionFailure implements Exception {
  const RedemptionFailure(this.kind, {this.email, this.detail});

  final RedemptionFailureKind kind;

  /// Where the new link was sent, as the store masks it, when [kind] is
  /// [RedemptionFailureKind.expired] and it said.
  final String? email;

  /// The store's own words, for logs.
  final String? detail;

  @override
  String toString() => 'RedemptionFailure(${kind.name}: $detail)';
}

/// The service of a build without a store.
class NoPurchases implements PurchasesService {
  const NoPurchases();

  @override
  PremiumStore? get store => null;

  @override
  Future<void> start() async {}

  @override
  Future<PremiumInfo> info() async => const PremiumInfo(active: false);

  @override
  Stream<PremiumInfo> get updates => const Stream.empty();

  @override
  Future<PremiumOffer?> offer() async => null;

  @override
  Future<PremiumInfo> purchase(PremiumOffer offer) =>
      throw const PurchaseFailure(PurchaseFailureKind.notAllowed);

  @override
  Future<PremiumInfo> restore() =>
      throw const PurchaseFailure(PurchaseFailureKind.notAllowed);
}
