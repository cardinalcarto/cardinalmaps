/// Settings: offline mode, the subscription and what the app is. A full-screen page over the map,
/// opened from the settings button at its top start corner (`settings_button.dart`).
library;

import 'dart:async';

import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoActivityIndicator,
        CupertinoNavigationBar,
        CupertinoPageScaffold;
import 'package:material_ui/material_ui.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:url_launcher/url_launcher.dart';

import '../config.dart';
import '../offline/offline_mode_tile.dart';
import '../premium/entitlements.dart';
import '../premium/paywall.dart';
import '../premium/purchases.dart';
import '../ui/adaptive.dart';
import '../ui/toast.dart';

/// Where the settings page is.
const settingsLocation = '/settings';

/// The settings page: a Material list with an app bar on Android, an iOS grouped list
/// under a navigation bar on iOS.
class SettingsPage extends StatelessWidget {
  const SettingsPage({super.key});

  @override
  Widget build(BuildContext context) {
    final list = ListView(
      padding: const EdgeInsets.only(top: 4, bottom: 8),
      children: const [
        _GeneralSection(),
        _SubscriptionSection(),
        _AboutSection(),
      ],
    );
    if (isCupertinoOf(context)) {
      return CupertinoPageScaffold(
        backgroundColor: Theme.of(context).colorScheme.surfaceContainerLow,
        navigationBar: const CupertinoNavigationBar(middle: Text('Settings')),
        child: SafeArea(
          bottom: false,
          child: Material(type: MaterialType.transparency, child: list),
        ),
      );
    }
    return Scaffold(
      appBar: AppBar(title: const Text('Settings')),
      body: list,
    );
  }
}

/// What the app does: offline mode and live transit, which the Offline tab has too.
class _GeneralSection extends StatelessWidget {
  const _GeneralSection();

  @override
  Widget build(BuildContext context) => const AppListSection(
    header: 'General',
    children: [OfflineModeTile(), LiveTransitTile()],
  );
}

/// Where a customer without a management URL from the store manages subscriptions, for
/// the app with [packageName].
Uri? storeSubscriptionsUrl(PremiumStore? store, String packageName) =>
    switch (store) {
      PremiumStore.googlePlay => Uri.https(
        'play.google.com',
        '/store/account/subscriptions',
        {'package': packageName},
      ),
      PremiumStore.appStore => Uri.https(
        'apps.apple.com',
        '/account/subscriptions',
      ),
      PremiumStore.webBilling || null => null,
    };

/// The subscription, in the same rows whatever the store says, so nothing moves when
/// its answer arrives: the status line, then Subscribe (or Manage subscription), then
/// Restore purchases. A build without a store has just the status line, which never
/// changes. See `docs/premium.md`.
class _SubscriptionSection extends StatefulWidget {
  const _SubscriptionSection();

  @override
  State<_SubscriptionSection> createState() => _SubscriptionSectionState();
}

class _SubscriptionSectionState extends State<_SubscriptionSection> {
  bool _restoring = false;

  Future<void> _restore(Entitlements entitlements) async {
    setState(() => _restoring = true);
    String? message;
    try {
      final info = await entitlements.restore();
      if (!info.active) {
        message = PaywallController.notFoundIn(entitlements.service.store);
      }
    } on Object catch (e) {
      debugPrint('premium: restore: $e');
      message = PaywallController.failureMessage(
        PaywallController.failureKind(e),
      );
    }
    if (!mounted) return;
    setState(() => _restoring = false);
    if (message != null) showToast(context, message);
  }

  Future<void> _manage(Entitlements entitlements) async {
    final url =
        entitlements.status.manageUrl ??
        storeSubscriptionsUrl(
          entitlements.service.store,
          (await PackageInfo.fromPlatform()).packageName,
        );
    if (url == null) {
      if (mounted) showToast(context, "Couldn't open your subscriptions");
      return;
    }
    await launchUrl(url, mode: LaunchMode.externalApplication);
  }

  @override
  Widget build(BuildContext context) {
    final entitlements = PremiumScope.of(context);
    final status = entitlements.status;
    final colors = Theme.of(context).colorScheme;
    final muted = TextStyle(color: colors.onSurfaceVariant);
    final statusLine = switch (status.state) {
      EntitlementState.unavailable => 'Not available in this build',
      EntitlementState.loading => 'Checking…',
      EntitlementState.active => 'Subscribed',
      EntitlementState.inactive => 'Not subscribed',
    };
    final rows = <Widget>[
      AppListTile(
        title: const Text('Cardinal Premium'),
        subtitle: Text(
          statusLine,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: muted,
        ),
      ),
    ];
    if (status.state != EntitlementState.unavailable) {
      final settled = status.settled;
      Widget action(String label, VoidCallback? onTap, {Widget? trailing}) =>
          AppListTile(
            title: Text(
              label,
              style: TextStyle(
                color: onTap == null ? colors.onSurfaceVariant : colors.primary,
              ),
            ),
            trailing: trailing,
            onTap: onTap,
          );
      final busy = _restoring;
      rows.addAll([
        status.unlocked
            ? action(
                'Manage subscription',
                busy ? null : () => unawaited(_manage(entitlements)),
              )
            : action(
                'Subscribe',
                settled && !busy
                    ? () => unawaited(showPaywall(context, PremiumFeature.topo))
                    : null,
              ),
        action(
          'Restore purchases',
          settled && !busy ? () => unawaited(_restore(entitlements)) : null,
          // The spinner's room is kept, so the row doesn't change height.
          trailing: SizedBox.square(
            dimension: 20,
            child: busy
                ? (isCupertinoOf(context)
                      ? const CupertinoActivityIndicator()
                      : const CircularProgressIndicator(strokeWidth: 2))
                : null,
          ),
        ),
      ]);
    }
    return AppListSection(header: 'Subscription', children: rows);
  }
}

/// The app's version, its policies, its licenses and its source.
class _AboutSection extends StatefulWidget {
  const _AboutSection();

  @override
  State<_AboutSection> createState() => _AboutSectionState();
}

class _AboutSectionState extends State<_AboutSection> {
  late final Future<PackageInfo> _info = PackageInfo.fromPlatform();

  static void _open(String url) => unawaited(
    launchUrl(Uri.parse(url), mode: LaunchMode.externalApplication),
  );

  @override
  Widget build(BuildContext context) {
    final muted = TextStyle(
      color: Theme.of(context).colorScheme.onSurfaceVariant,
    );
    return FutureBuilder(
      future: _info,
      builder: (context, snapshot) {
        final info = snapshot.data;
        final version = info == null
            ? ''
            : '${info.version} (${info.buildNumber})';
        return AppListSection(
          header: 'About',
          children: [
            AppListTile(
              title: const Text('Version'),
              trailing: Text(version, style: muted),
            ),
            AppListTile(
              title: const Text('Privacy policy'),
              chevron: true,
              onTap: () => _open(privacyPolicyUrl),
            ),
            AppListTile(
              title: const Text('Terms of service'),
              chevron: true,
              onTap: () => _open(termsOfServiceUrl),
            ),
            AppListTile(
              title: const Text('Open-source licenses'),
              chevron: true,
              onTap: () => showLicensePage(
                context: context,
                applicationName: 'Cardinal Maps',
                applicationVersion: version,
              ),
            ),
            AppListTile(
              title: const Text('Source code'),
              chevron: true,
              onTap: () => _open(sourceCodeUrl),
            ),
          ],
        );
      },
    );
  }
}
