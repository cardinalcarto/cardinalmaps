/// Redemption links, the sideload flavor's way of getting a web purchase into an
/// install: the link checkout ends on, and the one in a receipt email on a new install.
/// They arrive from Android (`RedemptionLinks.kt`) whatever the app is showing, and
/// their results are toasts. See `docs/premium.md` (Redemption links).
library;

import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../ui/toast.dart';
import 'entitlements.dart';
import 'purchases.dart';

/// What [link] asks of the app, if its scheme is [scheme], the store's links'.
///
/// A redemption link is `<scheme>://redeem_web_purchase?redemption_token=…`. Checkout's
/// own return link, `<scheme>://purchased`, carries one as `redeem_url` when the
/// purchase can be redeemed.
({String? token})? redemptionIn(Uri link, String scheme) {
  if (scheme.isEmpty || link.scheme != scheme.toLowerCase()) return null;
  if (link.host == 'redeem_web_purchase') {
    final token = link.queryParameters['redemption_token'];
    return (token: token == null || token.isEmpty ? null : token);
  }
  final inner = Uri.tryParse(link.queryParameters['redeem_url'] ?? '');
  if (inner != null && inner.host == 'redeem_web_purchase') {
    // One of another scheme isn't this store's: the link still asks again.
    return redemptionIn(inner, scheme) ?? (token: null);
  }
  return (token: null);
}

/// What a link that redeemed says.
String redeemedMessage(PremiumInfo info) =>
    info.active ? 'Cardinal Premium unlocked.' : 'That subscription has ended.';

/// What a link that didn't redeem says.
String redemptionFailureMessage(RedemptionFailure failure) =>
    switch (failure.kind) {
      RedemptionFailureKind.expired =>
        'That link has expired. A new one is on its way to '
            '${failure.email ?? 'your email'}.',
      RedemptionFailureKind.alreadyRedeemed =>
        'That link has been used. Check your email for a new one.',
      RedemptionFailureKind.invalid =>
        "That link didn't work. Use the newest one in your email.",
      RedemptionFailureKind.network =>
        "Couldn't reach the store. Tap the link again when you're online.",
    };

/// Takes the links Android hands the app and redeems them.
class RedemptionLinks {
  RedemptionLinks({
    required this.entitlements,
    required this.scheme,
    required this.say,
  });

  final Entitlements entitlements;

  /// The scheme of the store's links (`rc-…`).
  final String scheme;

  /// Shows a toast.
  final void Function(String message) say;

  static const _channel = MethodChannel('cardinal/redemption');

  /// The tokens being redeemed: a link that arrives twice, from a second tap, has
  /// one turn.
  final _redeeming = <String, Future<void>>{};

  /// Starts listening, taking the links the app was opened with, if it was. Does
  /// nothing for a store that doesn't redeem links.
  Future<void> start() async {
    if (entitlements.service is! WebCheckout) return;
    _channel.setMethodCallHandler((call) async {
      if (call.method == 'link' && call.arguments is String) {
        unawaited(handle(call.arguments as String));
      }
    });
    List<String>? waiting;
    try {
      waiting = await _channel.invokeListMethod<String>('take');
    } on MissingPluginException {
      // Not the sideload flavor's activity.
    } on Object catch (e) {
      debugPrint('premium: taking the links: $e');
    }
    for (final link in waiting ?? const <String>[]) {
      try {
        await handle(link);
      } on Object catch (e) {
        // The next link still has its turn.
        debugPrint('premium: a link: $e');
      }
    }
  }

  /// Redeems [link], or, for checkout's return link without a purchase to redeem,
  /// asks the store again.
  Future<void> handle(String link) async {
    final service = entitlements.service;
    final uri = Uri.tryParse(link);
    if (service is! WebCheckout || uri == null) return;
    final found = redemptionIn(uri, scheme);
    if (found == null) return;
    // The store may not have started yet when the link opened the app. Nothing here
    // waits for its first answer: redeeming and asking find the customer themselves.
    unawaited(entitlements.start());
    final token = found.token;
    if (token == null) {
      await _held();
      return;
    }
    await (_redeeming[token] ??= _redeem(service, token).whenComplete(() {
      // Not returned: whenComplete would wait for it, and it's this very future.
      _redeeming.remove(token);
    }));
  }

  Future<void> _redeem(WebCheckout service, String token) async {
    say('Unlocking Cardinal Premium…');
    try {
      final info = await service.redeem(token);
      entitlements.apply(info);
      say(redeemedMessage(info));
    } on RedemptionFailure catch (e) {
      debugPrint('premium: redeeming: $e');
      // The link may have been redeemed into this install already: by an answer
      // that never arrived, or by an earlier tap. Then there's nothing to put right.
      final already = e.kind != RedemptionFailureKind.invalid && await _held();
      say(
        already
            ? redeemedMessage(const PremiumInfo(active: true))
            : redemptionFailureMessage(e),
      );
    }
  }

  /// Asks the store again; whether this install has `premium`.
  Future<bool> _held() async {
    try {
      return (await entitlements.restore()).active;
    } on Object catch (e) {
      debugPrint('premium: asking after a link: $e');
      return false;
    }
  }
}

/// A [RedemptionLinks.say] that toasts over [navigator]'s pages. A link that opened
/// the app can have something to say before there's a page to say it over: that
/// waits for one, in order, the last of them left showing.
void Function(String message) toastOver(GlobalKey<NavigatorState> navigator) {
  final waiting = <String>[];
  void show() {
    final state = navigator.currentState;
    final overlay = state?.overlay;
    if (state == null || overlay == null) {
      WidgetsBinding.instance.addPostFrameCallback((_) => show());
      return;
    }
    for (final message in waiting) {
      showToast(state.context, message, overlay: overlay);
    }
    waiting.clear();
  }

  return (message) {
    final idle = waiting.isEmpty;
    waiting.add(message);
    if (idle) show();
  };
}
