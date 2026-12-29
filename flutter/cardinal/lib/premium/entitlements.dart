/// Whether `premium` is active, as the app follows it; the states and what each gated
/// surface does in each are in `docs/premium.md`.
library;

import 'dart:async';

import 'package:flutter/widgets.dart';

import 'purchases.dart';

/// What's known of [premiumEntitlement].
enum EntitlementState {
  /// This build has no store: never changes.
  unavailable,

  /// Waiting for the store's first answer.
  loading,

  active,

  /// Not active, or no answer and asking failed.
  inactive,
}

@immutable
class EntitlementStatus {
  const EntitlementStatus(this.state, {this.offline = false, this.manageUrl});

  static const unavailable = EntitlementStatus(EntitlementState.unavailable);
  static const loading = EntitlementStatus(EntitlementState.loading);

  final EntitlementState state;

  /// The last ask failed, so this is what the store last said (its cache), or
  /// [EntitlementState.inactive] if it never said anything. It's trusted all the same.
  final bool offline;

  /// Where the customer manages their subscription, if the store gave one.
  final Uri? manageUrl;

  bool get unlocked => state == EntitlementState.active;

  /// Whether the store has answered, or never will.
  bool get settled => state != EntitlementState.loading;

  /// Whether a locked feature's badge shows: it's hidden while the answer is coming, in
  /// its slot, so a subscriber never sees it flash.
  bool get showsBadge => settled && !unlocked;

  @override
  bool operator ==(Object other) =>
      other is EntitlementStatus &&
      other.state == state &&
      other.offline == offline &&
      other.manageUrl == manageUrl;

  @override
  int get hashCode => Object.hash(state, offline, manageUrl);

  @override
  String toString() =>
      'EntitlementStatus(${state.name}${offline ? ', offline' : ''})';
}

/// Follows [premiumEntitlement] through [service]. Tells its listeners when the status
/// changes. Nothing here changes what the app shows: each gated surface decides, as
/// `docs/premium.md` says (a lapse never changes the map mid-session).
class Entitlements extends ChangeNotifier {
  Entitlements(this.service)
    : _status = service.store == null
          ? EntitlementStatus.unavailable
          : EntitlementStatus.loading;

  final PurchasesService service;

  EntitlementStatus _status;
  EntitlementStatus get status => _status;

  StreamSubscription<PremiumInfo>? _updates;
  Future<void>? _starting;
  int _lookup = 0;

  /// Starts the store and asks it once. Safe to call again: it starts only once, every
  /// call waits for that, and a start that failed is tried again by the next call.
  Future<void> start() {
    final starting = _starting;
    if (starting != null) return starting;
    late final Future<void> mine;
    mine = _start().then((started) {
      if (!started && identical(_starting, mine)) _starting = null;
    });
    return _starting = mine;
  }

  /// Whether the store started.
  Future<bool> _start() async {
    if (service.store == null) return true;
    // First, so nothing the store says on its own is missed, even if it starts badly.
    _updates ??= service.updates.listen(apply);
    try {
      await service.start();
    } on Object catch (e) {
      debugPrint('premium: starting the store: $e');
      // What's known stands, as when asking fails.
      _set(
        EntitlementStatus(
          _status.settled ? _status.state : EntitlementState.inactive,
          offline: true,
          manageUrl: _status.manageUrl,
        ),
      );
      return false;
    }
    await refresh();
    return true;
  }

  /// Asks the store again.
  Future<void> refresh() async {
    if (service.store == null) return;
    final lookup = ++_lookup;
    try {
      final info = await service.info();
      if (lookup == _lookup) apply(info);
    } on Object catch (e) {
      if (lookup != _lookup) return;
      debugPrint('premium: asking the store: $e');
      _set(
        EntitlementStatus(
          _status.settled ? _status.state : EntitlementState.inactive,
          offline: true,
          manageUrl: _status.manageUrl,
        ),
      );
    }
  }

  /// Takes what the store said, from a purchase, a restore or an update.
  void apply(PremiumInfo info) {
    // A cached lookup started before a purchase, restore or store update
    // must not overwrite that newer answer when it eventually completes.
    _lookup++;
    _set(
      EntitlementStatus(
        info.active ? EntitlementState.active : EntitlementState.inactive,
        manageUrl: info.manageUrl,
      ),
    );
  }

  /// Asks the store for purchases this customer already made, taking what it says.
  /// Throws [PurchaseFailure] if it can't.
  Future<PremiumInfo> restore() async {
    final info = await service.restore();
    apply(info);
    return info;
  }

  void _set(EntitlementStatus status) {
    if (status == _status || service.store == null) return;
    _status = status;
    notifyListeners();
  }

  /// Whether [feature] may be used now.
  bool allows(PremiumFeature feature) => _status.unlocked;

  /// The status once the store has answered, or as it is after [timeout].
  Future<EntitlementStatus> settled({
    Duration timeout = const Duration(seconds: 2),
  }) {
    if (_status.settled) return Future.value(_status);
    final answer = Completer<EntitlementStatus>();
    void listener() {
      if (_status.settled && !answer.isCompleted) answer.complete(_status);
    }

    addListener(listener);
    final timer = Timer(timeout, () {
      if (!answer.isCompleted) answer.complete(_status);
    });
    return answer.future.whenComplete(() {
      timer.cancel();
      removeListener(listener);
    });
  }

  @override
  void dispose() {
    _updates?.cancel();
    super.dispose();
  }
}

/// Provides the app's [Entitlements] to the widgets below it, rebuilding those that
/// depend on it when the status changes.
class PremiumScope extends InheritedNotifier<Entitlements> {
  const PremiumScope({
    super.key,
    required Entitlements entitlements,
    required super.child,
  }) : super(notifier: entitlements);

  /// The entitlements, depending on their status.
  static Entitlements of(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<PremiumScope>()!.notifier!;

  /// The entitlements, without rebuilding when they change.
  static Entitlements read(BuildContext context) =>
      context.getInheritedWidgetOfExactType<PremiumScope>()!.notifier!;
}
