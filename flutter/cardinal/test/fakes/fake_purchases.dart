import 'dart:async';

import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';

/// A store whose answers the test gives: each call waits on a completer the test
/// completes, or answers at once with what's set.
class FakePurchases implements PurchasesService {
  FakePurchases({
    this.store = PremiumStore.googlePlay,
    this.current = const PremiumInfo(active: false),
    this.holdInfo = false,
    this.holdOffer = false,
    this.offering = fakeOffer,
  });

  @override
  final PremiumStore? store;

  /// What [info] answers.
  PremiumInfo current;

  /// Whether [info] waits for [answerInfo] (or [failInfo]).
  bool holdInfo;

  /// Whether [offer] waits for [answerOffer] (or [failOffer]).
  bool holdOffer;

  /// What [offer] answers.
  PremiumOffer? offering;

  final _updates = StreamController<PremiumInfo>.broadcast();
  int starts = 0;
  int offers = 0;
  final purchases = <PremiumOffer>[];
  int restores = 0;

  Completer<PremiumInfo>? _info;
  Completer<PremiumOffer?>? _pendingOffer;
  Completer<PremiumInfo>? _purchase;
  Completer<PremiumInfo>? _restore;

  @override
  Future<void> start() async => starts++;

  @override
  Future<PremiumInfo> info() {
    if (!holdInfo) return Future.value(current);
    return (_info = Completer()).future;
  }

  void answerInfo(PremiumInfo info) => _info!.complete(current = info);
  void failInfo() =>
      _info!.completeError(const PurchaseFailure(PurchaseFailureKind.network));

  /// The store says [info] on its own (renewal, expiry, a pending payment clearing).
  void update(PremiumInfo info) => _updates.add(current = info);

  @override
  Stream<PremiumInfo> get updates => _updates.stream;

  @override
  Future<PremiumOffer?> offer() {
    offers++;
    if (!holdOffer) return Future.value(offering);
    return (_pendingOffer = Completer()).future;
  }

  void answerOffer(PremiumOffer? offer) =>
      _pendingOffer!.complete(offering = offer);
  void failOffer() => _pendingOffer!.completeError(
    const PurchaseFailure(PurchaseFailureKind.network),
  );

  @override
  Future<PremiumInfo> purchase(PremiumOffer offer) {
    purchases.add(offer);
    return (_purchase = Completer()).future;
  }

  void purchaseSucceeds() =>
      _purchase!.complete(current = const PremiumInfo(active: true));
  void purchaseFails(PurchaseFailureKind kind) =>
      _purchase!.completeError(PurchaseFailure(kind));

  @override
  Future<PremiumInfo> restore() {
    restores++;
    return (_restore = Completer()).future;
  }

  void restoreFinds(PremiumInfo info) => _restore!.complete(current = info);
  void restoreFails(PurchaseFailureKind kind) =>
      _restore!.completeError(PurchaseFailure(kind));
  void restoreThrows(Object error) => _restore!.completeError(error);
}

/// A store whose checkout is in the browser and whose purchases come as links.
class FakeWebPurchases extends FakePurchases implements WebCheckout {
  FakeWebPurchases({super.current}) : super(store: PremiumStore.webBilling);

  int checkouts = 0;

  /// Whether a browser opens.
  bool opens = true;

  /// What redeeming answers, or the failure it throws.
  Object redeems = const PremiumInfo(active: true);
  final redeemed = <String>[];

  /// What [restore] answers at once, if set; else it waits, as [FakePurchases]' does.
  PremiumInfo? restoreAnswers;

  @override
  Future<PremiumInfo> restore() {
    final answer = restoreAnswers;
    if (answer == null) return super.restore();
    restores++;
    return Future.value(current = answer);
  }

  /// What opening the browser waits for, if anything.
  Completer<void>? opening;

  @override
  Future<void> openCheckout() async {
    await opening?.future;
    if (!opens) throw const PurchaseFailure(PurchaseFailureKind.other);
    checkouts++;
  }

  /// What redeeming waits for, if anything.
  Completer<void>? redeeming;

  @override
  Future<PremiumInfo> redeem(String token) async {
    redeemed.add(token);
    await redeeming?.future;
    final redeems = this.redeems;
    if (redeems is PremiumInfo) return current = redeems;
    throw redeems;
  }
}

const fakeOffer = PremiumOffer(
  price: r'$4.99',
  trial: BillingPeriod(1, BillingUnit.week),
);

/// Started entitlements of [service] (an inactive Play store by default), its first
/// answer in.
Future<Entitlements> fakeEntitlements([PurchasesService? service]) async {
  final entitlements = Entitlements(service ?? FakePurchases());
  await entitlements.start();
  return entitlements;
}

/// Entitlements with `premium` active.
Future<Entitlements> activeEntitlements() =>
    fakeEntitlements(FakePurchases(current: const PremiumInfo(active: true)));
