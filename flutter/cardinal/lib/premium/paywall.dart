/// The paywall: our own sheet, priced from RevenueCat's Offerings, with Restore and
/// Manage as in Settings. Its states are in `docs/premium.md`.
library;

import 'dart:async';

import 'package:flutter/scheduler.dart';
import 'package:material_ui/material_ui.dart';
import 'package:url_launcher/url_launcher.dart';

import '../config.dart';
import '../offline/offline_mode.dart';
import '../ui/adaptive.dart';
import 'entitlements.dart';
import 'purchases.dart';

/// Whether [feature] may be used, opening the paywall first if it's locked: the gate
/// every premium surface goes through when it's tapped. True once it's unlocked.
///
/// A feature that only works online ([PremiumFeature.online]) can't be used in offline
/// mode: false, without the paywall.
Future<bool> unlockPremium(BuildContext context, PremiumFeature feature) async {
  if (feature.online) {
    final mode = OfflineModeScope.maybeRead(context);
    if (mode != null && await mode.current()) return false;
    if (!context.mounted) return false;
  }
  final entitlements = PremiumScope.read(context);
  if (entitlements.allows(feature)) return true;
  await showPaywall(context, feature);
  return entitlements.allows(feature);
}

/// Shows the paywall for [feature], above the app's sheet. Completes with true if it
/// closed because `premium` became active.
Future<bool> showPaywall(BuildContext context, PremiumFeature feature) async {
  final entitlements = PremiumScope.read(context);
  final unlocked = await showAppSheet<bool>(
    context: context,
    useSafeArea: true,
    builder: (context) =>
        PaywallSheet(entitlements: entitlements, feature: feature),
  );
  return unlocked ?? false;
}

enum PaywallPhase {
  /// This build can't buy: it has no store.
  unavailable,

  /// Asking the store for the offer.
  loading,

  /// The offer couldn't be had: offline, or no current offering.
  offerFailed,

  ready,
  purchasing,

  /// Checkout is open in the browser ([WebCheckout]); the purchase comes back as a
  /// redemption link, whenever it does.
  checkout,
  restoring,

  /// `premium` is active: the sheet closes.
  done,
}

/// What the paywall shows, and what its buttons do.
class PaywallController extends ChangeNotifier {
  PaywallController(this.entitlements) {
    entitlements.addListener(_changed);
    final store = entitlements.service.store;
    if (entitlements.status.unlocked) {
      _phase = PaywallPhase.done;
    } else if (store == null) {
      _phase = PaywallPhase.unavailable;
    } else {
      unawaited(load());
    }
  }

  final Entitlements entitlements;
  PurchasesService get _service => entitlements.service;

  PaywallPhase _phase = PaywallPhase.loading;
  PaywallPhase get phase => _phase;

  PremiumOffer? _offer;

  /// The offer, once the store gave it.
  PremiumOffer? get offer => _offer;

  String? _message;

  /// What the last purchase or restore came to, if it needs saying.
  String? get message => _message;

  /// Whether [message] says what to do next, not what went wrong.
  bool get messageIsHint =>
      _message == _finishInBrowser || _message == restoreFromEmail;

  bool _disposed = false;

  /// Whether the browser is being opened: taps wait for it.
  bool _opening = false;

  void _set(PaywallPhase phase, {String? message}) {
    if (_disposed || _phase == PaywallPhase.done) return;
    _phase = phase;
    _message = message;
    notifyListeners();
  }

  /// Closes the sheet whenever `premium` turns active, however it did.
  void _changed() {
    if (entitlements.status.unlocked) _set(PaywallPhase.done);
  }

  /// Asks the store for the offer.
  Future<void> load() async {
    _set(PaywallPhase.loading);
    try {
      final offer = await _service.offer();
      _offer = offer;
      if (offer == null) {
        _set(PaywallPhase.offerFailed, message: null);
      } else {
        _set(PaywallPhase.ready);
      }
    } on Object catch (e) {
      debugPrint('premium: the offer: $e');
      _set(PaywallPhase.offerFailed);
    }
  }

  /// Buys the offer: through the store's own sheet, or, from a [WebCheckout], by
  /// opening checkout in the browser, again if it's open already.
  Future<void> purchase() async {
    final offer = _offer;
    final service = _service;
    if (service is WebCheckout) {
      if (_opening ||
          offer == null ||
          (_phase != PaywallPhase.ready && _phase != PaywallPhase.checkout)) {
        return;
      }
      _opening = true;
      try {
        await service.openCheckout();
        _set(PaywallPhase.checkout, message: _finishInBrowser);
      } on Object catch (e) {
        debugPrint('premium: checkout: $e');
        _set(_phase, message: "Couldn't open your browser.");
      } finally {
        _opening = false;
      }
      return;
    }
    if (offer == null || _phase != PaywallPhase.ready) return;
    _set(PaywallPhase.purchasing);
    try {
      final info = await _service.purchase(offer);
      entitlements.apply(info);
      if (!info.active) _set(PaywallPhase.ready, message: _didntGoThrough);
    } on PurchaseFailure catch (e) {
      debugPrint('premium: purchase: $e');
      if (e.kind == PurchaseFailureKind.alreadyOwned) {
        _set(PaywallPhase.ready);
        await restore();
        return;
      }
      _set(PaywallPhase.ready, message: failureMessage(e.kind));
    }
  }

  Future<void> restore() async {
    if (_opening) return;
    if (_phase != PaywallPhase.ready &&
        _phase != PaywallPhase.offerFailed &&
        _phase != PaywallPhase.checkout) {
      return;
    }
    final before = _phase;
    _set(PaywallPhase.restoring);
    try {
      final info = await entitlements.restore();
      if (!info.active) _set(before, message: notFoundIn(_service.store));
    } on Object catch (e) {
      debugPrint('premium: restore: $e');
      _set(before, message: failureMessage(failureKind(e)));
    }
  }

  /// The app is back in front. With checkout open, the store is asked again, quietly:
  /// a purchase that got here some other way closes the sheet.
  Future<void> resumed() async {
    if (_phase != PaywallPhase.checkout) return;
    try {
      await entitlements.restore();
    } on Object catch (e) {
      debugPrint('premium: asking after checkout: $e');
    }
  }

  /// The kind of failure [error] is; anything a store didn't name is
  /// [PurchaseFailureKind.other].
  static PurchaseFailureKind failureKind(Object error) =>
      error is PurchaseFailure ? error.kind : PurchaseFailureKind.other;

  static const _didntGoThrough = "The purchase didn't go through.";
  static const _finishInBrowser =
      'Finish in your browser, then come back to Cardinal.';

  /// What a restore that found nothing says.
  static const notFound = 'No subscription found.';

  /// What a restore that found nothing says where purchases are restored by a link.
  static const restoreFromEmail =
      'To restore, open the link in your Cardinal receipt email on this phone.';

  /// What a restore that found nothing says, for [store].
  static String notFoundIn(PremiumStore? store) =>
      store == PremiumStore.webBilling ? restoreFromEmail : notFound;

  /// What a failed purchase or restore says, if anything (a cancel says nothing).
  static String? failureMessage(PurchaseFailureKind kind) => switch (kind) {
    PurchaseFailureKind.cancelled => null,
    PurchaseFailureKind.pending =>
      'Your payment is pending. Premium unlocks when it goes through.',
    PurchaseFailureKind.network => "Couldn't reach the store.",
    PurchaseFailureKind.notAllowed =>
      "Purchases aren't allowed on this device.",
    PurchaseFailureKind.alreadyOwned ||
    PurchaseFailureKind.other => _didntGoThrough,
  };

  @override
  void dispose() {
    _disposed = true;
    entitlements.removeListener(_changed);
    super.dispose();
  }
}

String _priceSchedule(PremiumOffer offer) {
  String rate(String price, BillingPeriod period) => period.count == 1
      ? '$price/${period.unit.name}'
      : '$price every ${period.label}';
  final prices = [
    if (offer.trial case final trial?) 'Free for ${trial.label}',
    for (final intro in offer.introductoryPrices)
      if (intro.cycles == 1)
        '${intro.price} for ${intro.period.label}'
      else
        '${rate(intro.price, intro.period)} for '
            '${intro.period.times(intro.cycles).label}',
    if (offer.prepaid)
      '${offer.price} for ${offer.period.label}'
    else
      rate(offer.price, offer.period),
  ];
  return "${prices.join(', then ')}.";
}

String _playTerms(PremiumOffer offer) {
  if (offer.prepaid) return 'Prepaid. Does not renew automatically.';
  final interval = offer.period.interval;
  const cancelTrial =
      'Cancel in Google Play before the trial ends to avoid a charge.';
  if (offer.installments case final payments?) {
    final renewal = payments.renewal == 0
        ? 'Renews automatically $interval after that.'
        : 'Renews automatically for another ${payments.renewal} payments.';
    return [
      if (offer.trial != null)
        'Automatic billing starts after the trial. $cancelTrial',
      '${payments.initial} payments required. $renewal',
      'Cancel in Google Play to stop renewal. Remaining payments are still due.',
    ].join(' ');
  }
  if (offer.introductoryPrices.isNotEmpty) {
    final renewal = 'Renews automatically $interval after the offer.';
    return offer.trial == null
        ? '$renewal Cancel anytime in Google Play.'
        : 'Payments start automatically after the trial. $renewal $cancelTrial';
  }
  return offer.trial == null
      ? 'Renews automatically $interval. Cancel anytime in Google Play.'
      : 'Billed automatically $interval after the trial. $cancelTrial';
}

/// The paywall's sheet, laid out as the app's other asking sheets are (the offline
/// search offer's). Reserve room for the price and message while loading, but let
/// them wrap and the sheet scroll when the text needs more space.
class PaywallSheet extends StatefulWidget {
  const PaywallSheet({
    super.key,
    required this.entitlements,
    required this.feature,
  });

  final Entitlements entitlements;
  final PremiumFeature feature;

  @override
  State<PaywallSheet> createState() => _PaywallSheetState();
}

class _PaywallSheetState extends State<PaywallSheet> {
  late final _controller = PaywallController(widget.entitlements)
    ..addListener(_changed);

  /// Where Manage goes, as it was when the sheet opened: the row doesn't change while
  /// it's open.
  late final Uri? _manage = widget.entitlements.status.manageUrl;

  bool _closing = false;

  late final _lifecycle = AppLifecycleListener(
    onResume: () => unawaited(_controller.resumed()),
  );

  @override
  void initState() {
    super.initState();
    _lifecycle;
    _changed();
  }

  void _changed() {
    if (_controller.phase == PaywallPhase.done) {
      if (_closing) return;
      _closing = true;
      // Not in the middle of a build.
      SchedulerBinding.instance.addPostFrameCallback((_) {
        if (mounted) Navigator.of(context).pop(true);
      });
    } else if (mounted) {
      setState(() {});
    }
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final muted = theme.textTheme.bodyMedium?.copyWith(
      color: colors.onSurfaceVariant,
    );
    final small = theme.textTheme.bodySmall?.copyWith(
      color: colors.onSurfaceVariant,
    );
    final controller = _controller;
    final phase = controller.phase;
    final store = widget.entitlements.service.store;
    final play = store == PremiumStore.googlePlay;
    final title = Text('Cardinal Premium', style: theme.textTheme.titleLarge);
    final header = <Widget>[
      if (play)
        Row(
          children: [
            Expanded(child: title),
            AppCloseButton(
              onPressed: () {
                if (_closing) return;
                _closing = true;
                Navigator.of(context).pop(false);
              },
            ),
          ],
        )
      else
        title,
      const SizedBox(height: 6),
      Text(widget.feature.pitch, style: muted),
      if (play) Text('Basic maps and navigation are free.', style: muted),
      const SizedBox(height: 10),
    ];
    if (phase == PaywallPhase.unavailable) {
      return _frame([
        ...header,
        Text("Subscriptions aren't available in this build.", style: muted),
        const SizedBox(height: 12),
        AppButton(
          kind: AppButtonKind.plain,
          label: 'Close',
          onPressed: () => Navigator.of(context).pop(false),
        ),
      ]);
    }
    final offer = controller.offer;
    final busy =
        phase == PaywallPhase.purchasing || phase == PaywallPhase.restoring;
    final price = switch (phase) {
      PaywallPhase.offerFailed when play => "Couldn't load a monthly offer.",
      PaywallPhase.offerFailed => "Couldn't reach the store.",
      _ when offer == null => '',
      _ => _priceSchedule(offer),
    };
    return _frame([
      ...header,
      _Reserved(
        lines: play ? 1 : 2,
        style: theme.textTheme.bodyLarge,
        alignment: AlignmentDirectional.centerStart,
        child: Text(price, style: theme.textTheme.bodyLarge),
      ),
      // Put the Play terms before the purchase action, including when
      // larger text makes the rest of the sheet scroll.
      if (play)
        _Reserved(
          lines: 3,
          style: muted,
          alignment: AlignmentDirectional.centerStart,
          child: Text(offer == null ? '' : _playTerms(offer), style: muted),
        ),
      const SizedBox(height: 8),
      AppButton(
        label: switch (phase) {
          PaywallPhase.offerFailed => 'Try again',
          PaywallPhase.checkout => 'Open checkout again',
          _ when offer?.prepaid == true => 'Buy prepaid plan',
          _ => offer?.trial != null ? 'Start free trial' : 'Subscribe',
        },
        busy: phase == PaywallPhase.purchasing,
        onPressed: switch (phase) {
          PaywallPhase.ready || PaywallPhase.checkout => controller.purchase,
          PaywallPhase.offerFailed => controller.load,
          _ => null,
        },
      ),
      const SizedBox(height: 4),
      Wrap(
        alignment: WrapAlignment.center,
        children: [
          AppButton(
            kind: AppButtonKind.plain,
            label: 'Restore purchases',
            busy: phase == PaywallPhase.restoring,
            onPressed:
                !busy &&
                    (phase == PaywallPhase.ready ||
                        phase == PaywallPhase.offerFailed ||
                        phase == PaywallPhase.checkout)
                ? controller.restore
                : null,
          ),
          if (_manage case final manage?)
            AppButton(
              kind: AppButtonKind.plain,
              label: 'Manage subscription',
              onPressed: busy
                  ? null
                  : () =>
                        launchUrl(manage, mode: LaunchMode.externalApplication),
            ),
        ],
      ),
      _Reserved(
        lines: 2,
        style: theme.textTheme.bodySmall,
        child: Text(
          controller.message ?? '',
          textAlign: TextAlign.center,
          style: theme.textTheme.bodySmall?.copyWith(
            color: controller.messageIsHint
                ? colors.onSurfaceVariant
                : colors.error,
          ),
        ),
      ),
      if (store != null && !play)
        Text(
          store == PremiumStore.webBilling
              ? 'Checkout opens in your browser. Renews monthly until you cancel.'
              : 'Renews monthly until you cancel. Cancel anytime in ${store.label}.',
          textAlign: TextAlign.center,
          style: small,
        ),
      // The App Store wants these on the purchase screen (guideline 3.1.2).
      const LegalLinks(),
    ]);
  }

  Widget _frame(List<Widget> children) => SafeArea(
    child: SingleChildScrollView(
      padding: const EdgeInsets.fromLTRB(20, 0, 20, 12),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: children,
      ),
    ),
  );
}

/// Give [child] at least [lines] lines of [style] at the device's text size.
class _Reserved extends StatelessWidget {
  const _Reserved({
    required this.lines,
    required this.style,
    required this.child,
    this.alignment = Alignment.center,
  });

  final int lines;
  final TextStyle? style;
  final AlignmentGeometry alignment;
  final Widget child;

  @override
  Widget build(BuildContext context) => Stack(
    alignment: alignment,
    children: [
      Visibility(
        visible: false,
        maintainSize: true,
        maintainAnimation: true,
        maintainState: true,
        child: Text(List.filled(lines, ' ').join('\n'), style: style),
      ),
      child,
    ],
  );
}

/// Privacy policy and Terms of service, side by side, opening in the browser.
class LegalLinks extends StatelessWidget {
  const LegalLinks({super.key});

  @override
  Widget build(BuildContext context) {
    final style = Theme.of(context).textTheme.bodySmall;
    Widget link(String label, String url) => TextButton(
      style: TextButton.styleFrom(
        visualDensity: VisualDensity.compact,
        textStyle: style,
      ),
      onPressed: () =>
          launchUrl(Uri.parse(url), mode: LaunchMode.externalApplication),
      child: Text(label),
    );
    return Wrap(
      alignment: WrapAlignment.center,
      children: [
        link('Privacy policy', privacyPolicyUrl),
        link('Terms of service', termsOfServiceUrl),
      ],
    );
  }
}
