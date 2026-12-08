/// The sideload flavor's store: RevenueCat Web Billing (Stripe) over RevenueCat's REST
/// API, for phones without Google Play, where RevenueCat's SDK has nothing to run on.
/// Purchases are made in the browser, with no customer on them, and redeemed into the
/// install by a link, which is also how a new install restores one. See
/// `docs/premium.md` (The sideload flavor).
library;

import 'dart:async';
import 'dart:convert';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:http/http.dart' as http;
import 'package:intl/intl.dart';
import 'package:url_launcher/url_launcher.dart';

import '../store/store.dart';
import 'purchases.dart';

/// This install's RevenueCat customer: `$RCAnonymousID:` and 32 hex digits, made once.
/// An anonymous ID is what makes a redemption alias the purchase to the install, so
/// every install that redeems it keeps it. It's in the settings store, which Android's
/// backup keeps with the app's data.
final sideloadCustomer = Setting<String?>(
  'premium.sideload.customer',
  null,
  encode: (value) => value,
  decode: (json) => json is String && json.isNotEmpty ? json : null,
);

/// What RevenueCat last said of the customer, trusted while it can't be asked.
final sideloadAnswer = Setting<SideloadAnswer?>(
  'premium.sideload.answer',
  null,
  encode: (value) => value?.toJson(),
  decode: SideloadAnswer.fromJson,
);

/// RevenueCat's answer about a customer, as much of it as the app uses.
@immutable
class SideloadAnswer {
  const SideloadAnswer({
    required this.asked,
    required this.received,
    required this.entitled,
    this.expires,
    this.manageUrl,
  });

  /// When RevenueCat answered, by its clock (`request_date`).
  final DateTime asked;

  /// When the answer came, by the device's clock.
  final DateTime received;

  /// Whether the customer has [premiumEntitlement] at all, expired or not.
  final bool entitled;

  /// When it expires; null if it doesn't.
  final DateTime? expires;

  final Uri? manageUrl;

  /// The answer in a subscriber response ([body], decoded), as `GET
  /// /v1/subscribers/{id}` and a redemption give it, come at [received]; null if it
  /// isn't one.
  static SideloadAnswer? fromResponse(Object? body, DateTime received) {
    if (body is! Map) return null;
    final subscriber = body['subscriber'];
    final asked = DateTime.tryParse('${body['request_date']}');
    if (subscriber is! Map || asked == null) return null;
    final entitlements = subscriber['entitlements'];
    final premium = entitlements is Map
        ? entitlements[premiumEntitlement]
        : null;
    final manage = subscriber['management_url'];
    final (expires, dated) = _expiry(
      premium is Map ? premium['expires_date'] : null,
    );
    return SideloadAnswer(
      asked: asked,
      received: received,
      // An expiry that can't be read isn't taken for none.
      entitled: premium is Map && dated,
      expires: expires,
      // RevenueCat gives an empty string when there's nowhere to manage it.
      manageUrl: manage is String && manage.isNotEmpty
          ? Uri.tryParse(manage)
          : null,
    );
  }

  static SideloadAnswer? fromJson(Object? json) {
    if (json is! Map) return null;
    final asked = DateTime.tryParse('${json['asked']}');
    if (asked == null) return null;
    final (expires, dated) = _expiry(json['expires']);
    final manage = json['manage'];
    return SideloadAnswer(
      asked: asked,
      // Answers kept before this was weren't told apart from RevenueCat's time.
      received: DateTime.tryParse('${json['received']}') ?? asked,
      entitled: json['entitled'] == true && dated,
      expires: expires,
      manageUrl: manage is String ? Uri.tryParse(manage) : null,
    );
  }

  /// An expiry as JSON has it, and whether it could be read: null is no expiry, which
  /// reads; a date that doesn't parse doesn't.
  static (DateTime?, bool) _expiry(Object? json) {
    if (json == null) return (null, true);
    final expires = json is String ? DateTime.tryParse(json) : null;
    return (expires, expires != null);
  }

  Map<String, Object?> toJson() => {
    'asked': asked.toUtc().toIso8601String(),
    'received': received.toUtc().toIso8601String(),
    'entitled': entitled,
    'expires': expires?.toUtc().toIso8601String(),
    'manage': manageUrl?.toString(),
  };

  /// How long an answer is taken as it stands, as RevenueCat's SDKs take theirs.
  static const _trusted = Duration(days: 3);

  /// How long ago the answer came, at [now], by the device's clock alone: the
  /// device's clock and RevenueCat's are never compared, so a device whose clock is
  /// wrong is not taken for one whose answer is old.
  Duration ageAt(DateTime now) => now.difference(received);

  /// Whether `premium` is active at [now]. A recent answer stands as RevenueCat gave
  /// it. An older one has expired once RevenueCat's clock, moved on by the answer's
  /// age, passes its expiry. A device clock well before the answer came can't say how
  /// old the answer is, so an expiry isn't trusted there.
  bool activeAt(DateTime now) {
    if (!entitled) return false;
    final expires = this.expires;
    if (expires == null) return true;
    final age = ageAt(now);
    if (age.abs() < _trusted) return expires.isAfter(asked);
    return !age.isNegative && expires.isAfter(asked.add(age));
  }

  PremiumInfo infoAt(DateTime now) =>
      PremiumInfo(active: activeAt(now), manageUrl: manageUrl);
}

/// A period as RevenueCat writes a trial's (`P2W`, `P7D`), or null if it isn't one
/// unit's worth.
TrialPeriod? trialPeriod(Object? iso) {
  if (iso is! String) return null;
  final match = RegExp(r'^P(\d+)([DWMY])$').firstMatch(iso);
  if (match == null) return null;
  final count = int.parse(match[1]!);
  if (count < 1) return null;
  return TrialPeriod(count, switch (match[2]!) {
    'D' => TrialUnit.day,
    'W' => TrialUnit.week,
    'M' => TrialUnit.month,
    _ => TrialUnit.year,
  });
}

/// [micros] millionths of [currency] as [locale] writes prices: "$2.99".
String formatPrice(int micros, String currency, String locale) {
  NumberFormat format;
  try {
    format = NumberFormat.simpleCurrency(locale: locale, name: currency);
  } on Object {
    format = NumberFormat.simpleCurrency(locale: 'en_US', name: currency);
  }
  return format.format(micros / 1e6);
}

class SideloadPurchases implements WebCheckout {
  SideloadPurchases({
    required this.apiKey,
    required this.purchaseLink,
    required this.settings,
    required this.client,
    Future<bool> Function(Uri url)? launch,
    DateTime Function()? now,
    String Function()? locale,
    Uri? api,
  }) : _launch = launch ?? _launchInBrowser,
       _now = now ?? DateTime.now,
       _locale = locale ?? _deviceLocale,
       _api = api ?? Uri.https('api.revenuecat.com');

  final String apiKey;

  /// The Web Purchase Link, with no customer on it.
  final Uri purchaseLink;
  final SettingsStore settings;

  final http.Client client;
  final Future<bool> Function(Uri url) _launch;
  final DateTime Function() _now;
  final String Function() _locale;
  final Uri _api;

  static Future<bool> _launchInBrowser(Uri url) =>
      launchUrl(url, mode: LaunchMode.externalApplication);

  static String _deviceLocale() =>
      PlatformDispatcher.instance.locale.toLanguageTag();

  /// How old an answer may be before the app asks again when it starts or comes back
  /// to the front.
  static const fresh = Duration(minutes: 5);
  static const _timeout = Duration(seconds: 15);

  @override
  PremiumStore get store => PremiumStore.webBilling;

  final _updates = StreamController<PremiumInfo>.broadcast();

  @override
  Stream<PremiumInfo> get updates => _updates.stream;

  String? _customer;
  Future<String>? _findingCustomer;
  SideloadAnswer? _answer;
  Future<void>? _asking;

  /// How many links have been redeemed: an answer asked for before one was is older
  /// than the redemption's own.
  int _redemptions = 0;

  @override
  Future<void> start() async {
    await _ensureCustomer();
    try {
      // Not over an answer that came while this was being read.
      final kept = await settings.get(sideloadAnswer);
      _answer ??= kept;
    } on Object catch (e) {
      debugPrint('premium: reading the last answer: $e');
    }
  }

  /// This install's customer, read or made once it can be; asked for again after a
  /// failure. Throws [PurchaseFailure] if the settings store can't be read or
  /// written: a customer that isn't kept would lose what's redeemed into it.
  Future<String> _ensureCustomer() async {
    final customer = _customer;
    if (customer != null) return customer;
    return _findingCustomer ??= () async {
      try {
        var customer = await settings.get(sideloadCustomer);
        if (customer == null) {
          final random = Random.secure();
          final hex = [
            for (var i = 0; i < 16; i++)
              random.nextInt(256).toRadixString(16).padLeft(2, '0'),
          ].join();
          customer = '\$RCAnonymousID:$hex';
          await settings.set(sideloadCustomer, customer);
        }
        return _customer = customer;
      } on Object catch (e) {
        throw PurchaseFailure(PurchaseFailureKind.other, 'no customer: $e');
      } finally {
        _findingCustomer = null;
      }
    }();
  }

  /// The last answer if there is one, asking again behind it if it's old; else asked.
  @override
  Future<PremiumInfo> info() async {
    final answer = _answer;
    if (answer == null) return restore();
    unawaited(resumed());
    return answer.infoAt(_now());
  }

  /// Asks again if the last answer is old, telling [updates]; for when the app comes
  /// back to the front. A failure leaves the last answer standing.
  Future<void> resumed() async {
    final answer = _answer;
    if (answer != null && answer.ageAt(_now()).abs() < fresh) return;
    return _asking ??= () async {
      try {
        _updates.add(await restore());
      } on PurchaseFailure catch (e) {
        debugPrint('premium: asking again: $e');
      } finally {
        _asking = null;
      }
    }();
  }

  /// Asks RevenueCat now. A backup's restored customer, or one a link was redeemed
  /// into, has its subscription here.
  @override
  Future<PremiumInfo> restore() =>
      _restoring ??= _restore().whenComplete(() => _restoring = null);

  /// The ask on its way, which every asker shares: two at once could land out of
  /// order.
  Future<PremiumInfo>? _restoring;

  Future<PremiumInfo> _restore() async {
    final redemptions = _redemptions;
    final body = await _get(await _subscriber());
    // A link was redeemed while this was on its way: its answer is the newer one.
    final answer = _answer;
    if (redemptions != _redemptions && answer != null) {
      return answer.infoAt(_now());
    }
    return _take(body);
  }

  @override
  Future<PremiumOffer?> offer() async {
    final offerings = await _get(await _subscriber('/offerings'));
    final product = _monthlyProduct(offerings);
    if (product == null) return null;
    final products = await _get(
      _api.replace(
        path:
            '/rcbilling/v1/subscribers/'
            '${Uri.encodeComponent(await _ensureCustomer())}/products',
        queryParameters: {'id': product},
      ),
    );
    return _offer(products);
  }

  /// The product of the current offering's monthly package; null without one, as the
  /// paywall's price is a month's.
  static String? _monthlyProduct(Object? body) {
    if (body is! Map || body['offerings'] is! List) return null;
    final current = (body['offerings'] as List).whereType<Map>().where(
      (offering) => offering['identifier'] == body['current_offering_id'],
    );
    if (current.isEmpty || current.first['packages'] is! List) return null;
    final packages = (current.first['packages'] as List).whereType<Map>();
    final monthly = packages.where(
      (package) => package['identifier'] == r'$rc_monthly',
    );
    if (monthly.isEmpty) return null;
    final product = monthly.first['platform_product_identifier'];
    return product is String ? product : null;
  }

  PremiumOffer? _offer(Object? body) {
    if (body is! Map || body['product_details'] is! List) return null;
    final details = (body['product_details'] as List).whereType<Map>();
    if (details.isEmpty) return null;
    final options = details.first['purchase_options'];
    final option = options is Map
        ? options[details.first['default_purchase_option_id']]
        : null;
    if (option is! Map) return null;
    final base = option['base'];
    final price = base is Map ? base['price'] : null;
    if (price is! Map ||
        price['amount_micros'] is! int ||
        price['currency'] is! String) {
      return null;
    }
    final trial = option['trial'];
    return PremiumOffer(
      price: formatPrice(
        price['amount_micros'] as int,
        price['currency'] as String,
        _locale(),
      ),
      trial: trial is Map ? trialPeriod(trial['period_duration']) : null,
    );
  }

  /// Not how this store buys: see [openCheckout].
  @override
  Future<PremiumInfo> purchase(PremiumOffer offer) async =>
      throw const PurchaseFailure(PurchaseFailureKind.other, 'web checkout');

  @override
  Future<void> openCheckout() async {
    var opened = false;
    try {
      opened = await _launch(purchaseLink);
    } on Object catch (e) {
      throw PurchaseFailure(PurchaseFailureKind.other, '$e');
    }
    if (!opened) {
      throw const PurchaseFailure(PurchaseFailureKind.other, 'no browser');
    }
  }

  @override
  Future<PremiumInfo> redeem(String token) async {
    final String customer;
    try {
      customer = await _ensureCustomer();
    } on PurchaseFailure catch (e) {
      throw RedemptionFailure(RedemptionFailureKind.network, detail: '$e');
    }
    final http.Response response;
    try {
      response = await client
          .post(
            _api.replace(path: '/v1/subscribers/redeem_purchase'),
            headers: _headers(json: true),
            body: jsonEncode({
              'redemption_token': token,
              'app_user_id': customer,
            }),
          )
          .timeout(_timeout);
    } on Object catch (e) {
      throw RedemptionFailure(RedemptionFailureKind.network, detail: '$e');
    }
    Object? body;
    try {
      body = jsonDecode(utf8.decode(response.bodyBytes));
    } on FormatException {
      body = null;
    }
    if (response.statusCode >= 200 && response.statusCode < 300) {
      final answer = SideloadAnswer.fromResponse(body, _now());
      if (answer != null) {
        // Before anything is waited for: an ask that lands while this is being kept
        // is already the older one.
        _redemptions++;
        return _keep(answer);
      }
      // Redeemed, by the status, with an answer that can't be read: the store is
      // asked what it came to, once any ask from before it is out of the way.
      try {
        await _restoring;
      } on Object {
        // That ask's own askers have its failure.
      }
      try {
        return await restore();
      } on PurchaseFailure catch (e) {
        throw RedemptionFailure(RedemptionFailureKind.network, detail: '$e');
      }
    }
    final code = body is Map ? body['code'] : null;
    final detail =
        '${response.statusCode}: ${body is Map ? body['message'] : ''}';
    final info = body is Map ? body['purchase_redemption_error_info'] : null;
    final email = info is Map ? info['obfuscated_email'] : null;
    throw switch (code) {
      7853 => RedemptionFailure(
        RedemptionFailureKind.expired,
        email: email is String && email.isNotEmpty ? email : null,
        detail: detail,
      ),
      7852 => RedemptionFailure(
        RedemptionFailureKind.alreadyRedeemed,
        detail: detail,
      ),
      7849 => RedemptionFailure(RedemptionFailureKind.invalid, detail: detail),
      _ => RedemptionFailure(RedemptionFailureKind.network, detail: detail),
    };
  }

  /// Keeps the answer in [body], a subscriber response, and says what it comes to.
  Future<PremiumInfo> _take(Object? body) {
    final answer = SideloadAnswer.fromResponse(body, _now());
    if (answer == null) {
      throw const PurchaseFailure(
        PurchaseFailureKind.other,
        'not a subscriber',
      );
    }
    return _keep(answer);
  }

  Future<PremiumInfo> _keep(SideloadAnswer answer) async {
    _answer = answer;
    try {
      await settings.set(sideloadAnswer, answer);
    } on Object catch (e) {
      // Still the answer for this session.
      debugPrint('premium: keeping the answer: $e');
    }
    return answer.infoAt(_now());
  }

  Future<Uri> _subscriber([String rest = '']) async => _api.replace(
    path:
        '/v1/subscribers/'
        '${Uri.encodeComponent(await _ensureCustomer())}$rest',
  );

  Map<String, String> _headers({bool json = false}) => {
    'Authorization': 'Bearer $apiKey',
    'Accept': 'application/json',
    if (json) 'Content-Type': 'application/json',
    // As RevenueCat's web SDK says it, which Web Billing's endpoints expect.
    'X-Platform': 'web',
    'X-Is-Sandbox': '${apiKey.contains('_sb_')}',
  };

  /// The decoded answer to a GET of [url]. Throws [PurchaseFailure].
  Future<Object?> _get(Uri url) async {
    final http.Response response;
    try {
      response = await client.get(url, headers: _headers()).timeout(_timeout);
    } on Object catch (e) {
      throw PurchaseFailure(PurchaseFailureKind.network, '$e');
    }
    if (response.statusCode >= 500 || response.statusCode == 429) {
      throw PurchaseFailure(
        PurchaseFailureKind.network,
        '${response.statusCode}',
      );
    }
    if (response.statusCode < 200 || response.statusCode >= 300) {
      throw PurchaseFailure(
        PurchaseFailureKind.other,
        '${response.statusCode}',
      );
    }
    try {
      return jsonDecode(utf8.decode(response.bodyBytes));
    } on FormatException catch (e) {
      throw PurchaseFailure(PurchaseFailureKind.other, '$e');
    }
  }
}
