/// App preferences, subscription, app information and developer mode.
/// The settings button opens this page over the map.
library;

import 'dart:async';

import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoActivityIndicator,
        CupertinoIcons,
        CupertinoMenuAnchor,
        CupertinoMenuItem,
        CupertinoNavigationBar,
        CupertinoPageScaffold;
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:url_launcher/url_launcher.dart';

import '../config.dart';
import '../developer/developer_mode.dart';
import '../directions/route_source.dart' show lastTransitAccess;
import '../offline/offline_mode_tile.dart';
import '../offline/offline_scope.dart';
import '../premium/entitlements.dart';
import '../premium/paywall.dart';
import '../premium/purchases.dart';
import '../speech/navigation_voice_page.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/toast.dart';
import '../units.dart';
import 'accessibility.dart';

/// Where the settings page is.
const settingsLocation = '/settings';

/// Where developer mode's session logs are, over Settings (`session_logs_page.dart`).
const sessionLogsLocation = '$settingsLocation/session-logs';

/// Where the navigation voice page is, over Settings.
const navigationVoiceLocation = '$settingsLocation/voice';

/// The settings page: a Material list with an app bar on Android, an iOS grouped list
/// under a navigation bar on iOS. The Developer section is last, while developer mode
/// is on.
class SettingsPage extends StatefulWidget {
  const SettingsPage({super.key});

  @override
  State<SettingsPage> createState() => _SettingsPageState();
}

class _SettingsPageState extends State<SettingsPage> {
  StreamSubscription<bool>? _watchDeveloperMode;

  /// Whether developer mode is on, or null until the setting's been read.
  bool? _developerMode;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _watchDeveloperMode ??= StoreScope.of(context).settings
        .watch(developerMode)
        .listen((on) {
          if (on != _developerMode) setState(() => _developerMode = on);
        });
  }

  @override
  void dispose() {
    _watchDeveloperMode?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final list = ListView(
      padding: const EdgeInsets.only(top: 4, bottom: 8),
      children: [
        const _GeneralSection(),
        const _SubscriptionSection(),
        _AboutSection(developerModeOn: _developerMode),
        if (_developerMode == true) const _DeveloperSection(),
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

class _GeneralSection extends StatefulWidget {
  const _GeneralSection();

  @override
  State<_GeneralSection> createState() => _GeneralSectionState();
}

class _GeneralSectionState extends State<_GeneralSection> {
  late final _settings = StoreScope.of(context).settings;
  late final _wheelchair = _settings.watch(wheelchairByDefault);
  late final _units = _settings.watch(unitSystem);
  late final _history = _settings.watch(saveSearchHistory);

  // Reset any earlier override so transit follows the new default until
  // the rider explicitly chooses another way to get to stops.
  Future<void> _setWheelchair(bool on) async {
    if (on) await _settings.set(lastTransitAccess, null);
    await _settings.set(wheelchairByDefault, on);
  }

  Future<void> _setHistory(bool on) async {
    if (!on) {
      final confirmed = await showAppDialog<bool>(
        context: context,
        title: 'Turn off search history?',
        message:
            'This will delete recent searches from this device. '
            'Your saved places will stay.',
        scrollable: true,
        actions: const [
          AppDialogAction(label: 'Cancel', value: false, isDefault: true),
          AppDialogAction(
            label: 'Turn off and delete',
            value: true,
            isDestructive: true,
          ),
        ],
      );
      if (confirmed != true) return;
    }
    await _settings.set(saveSearchHistory, on);
  }

  @override
  Widget build(BuildContext context) => AppListSection(
    header: 'General',
    children: [
      const OfflineModeTile(),
      const LiveTransitTile(),
      const _NavigationVoiceTile(),
      StreamBuilder<UnitSystem>(
        stream: _units,
        builder: (context, snapshot) => _ChoiceRow(
          title: 'Distance units',
          value: snapshot.data,
          options: const {
            UnitSystem.locale: 'Automatic',
            UnitSystem.metric: 'Metric',
            UnitSystem.imperial: 'Imperial',
          },
          onChanged: (units) => unawaited(_settings.set(unitSystem, units)),
        ),
      ),
      StreamBuilder<bool>(
        stream: _wheelchair,
        builder: (context, snapshot) => AppSwitchTile(
          title: 'Wheelchair routing',
          description: 'Use for walking and transit by default.',
          value: snapshot.data ?? wheelchairByDefault.defaultValue,
          onChanged: snapshot.hasData
              ? (on) => unawaited(_setWheelchair(on))
              : null,
        ),
      ),
      StreamBuilder<bool>(
        stream: _history,
        builder: (context, snapshot) => AppSwitchTile(
          title: 'Save search history',
          description: 'Keep recent searches on this device.',
          value: snapshot.data ?? saveSearchHistory.defaultValue,
          onChanged: snapshot.hasData
              ? (on) => unawaited(_setHistory(on))
              : null,
        ),
      ),
    ],
  );
}

/// Navigation voice's row: the preference for English guidance under its name, and a
/// chevron to its page. The line under the name is there, blank, until the voice has
/// been read, so the row doesn't change height as it arrives.
class _NavigationVoiceTile extends StatefulWidget {
  const _NavigationVoiceTile();

  @override
  State<_NavigationVoiceTile> createState() => _NavigationVoiceTileState();
}

class _NavigationVoiceTileState extends State<_NavigationVoiceTile> {
  VoiceChoices? _choices;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _choices ??= VoiceChoices(
      settings: StoreScope.of(context).settings,
      downloads:
          context.getInheritedWidgetOfExactType<OfflineScope>()?.downloads ??
          Future.value(),
      voices: SpeechScope.maybeOf(context)?.voices,
    )..addListener(_changed);
  }

  void _changed() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    _choices?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final choices = _choices!;
    final allowed = PremiumScope.of(context).allows(PremiumFeature.userVoices);
    final voice = choices.loaded
        ? choices.settingsLabel(canUseUserVoices: allowed)
        : '';
    return AppListTile(
      title: const Text('Navigation voice'),
      subtitle: Text(voice, maxLines: 1, overflow: TextOverflow.ellipsis),
      chevron: true,
      onTap: () => unawaited(context.push(navigationVoiceLocation)),
    );
  }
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

/// The app's version, its policies, its licenses and its source. Tapping the version
/// seven times turns developer mode on, as on Android: the last three taps count down.
class _AboutSection extends StatefulWidget {
  const _AboutSection({required this.developerModeOn});

  /// Whether developer mode is on, or null until that's known, when the version's
  /// taps don't count.
  final bool? developerModeOn;

  @override
  State<_AboutSection> createState() => _AboutSectionState();
}

class _AboutSectionState extends State<_AboutSection> {
  late final Future<PackageInfo> _info = PackageInfo.fromPlatform();

  /// How many taps of the version turn developer mode on.
  static const _tapsToDeveloperMode = 7;

  /// The version's taps toward developer mode since the page opened, however far
  /// apart.
  int _taps = 0;

  static void _open(String url) => unawaited(
    launchUrl(Uri.parse(url), mode: LaunchMode.externalApplication),
  );

  void _tapVersion(bool developerModeOn) {
    if (developerModeOn) {
      showToast(context, 'Developer mode is already on');
      return;
    }
    _taps++;
    final left = _tapsToDeveloperMode - _taps;
    if (left == 0) {
      _taps = 0;
      unawaited(StoreScope.of(context).settings.set(developerMode, true));
      showToast(context, 'Developer mode is on');
    } else if (left <= 3) {
      showToast(
        context,
        left == 1
            ? '1 more tap to turn on developer mode'
            : '$left more taps to turn on developer mode',
      );
    }
  }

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
              onTap: switch (widget.developerModeOn) {
                final on? => () => _tapVersion(on),
                null => null,
              },
            ),
            AppListTile(
              title: const Text('Report abuse'),
              subtitle: const Text('report@cardinalcarto.com'),
              onTap: () => _open('mailto:report@cardinalcarto.com'),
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

/// Developer mode's settings, while it's on: its switch, which turns it off, how many
/// session logs are kept, the session logs, and the choice of off-route detector.
class _DeveloperSection extends StatefulWidget {
  const _DeveloperSection();

  @override
  State<_DeveloperSection> createState() => _DeveloperSectionState();
}

class _DeveloperSectionState extends State<_DeveloperSection> {
  StreamSubscription<int>? _watchWindow;
  StreamSubscription<bool>? _watchOffRouteDetection;

  /// [sessionLogWindow], or null until it's been read.
  int? _window;

  /// [useOffRouteEstimate], or null until it's been read.
  bool? _offRouteDetection;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final settings = StoreScope.of(context).settings;
    _watchWindow ??= settings.watch(sessionLogWindow).listen((window) {
      if (window != _window) setState(() => _window = window);
    });
    _watchOffRouteDetection ??= settings.watch(useOffRouteEstimate).listen((
      on,
    ) {
      if (on != _offRouteDetection) setState(() => _offRouteDetection = on);
    });
  }

  @override
  void dispose() {
    _watchWindow?.cancel();
    _watchOffRouteDetection?.cancel();
    super.dispose();
  }

  void _turnOff() {
    unawaited(StoreScope.of(context).settings.set(developerMode, false));
    showToast(context, 'Developer mode is off');
  }

  void _choose(int window) {
    if (window == _window) return;
    unawaited(StoreScope.of(context).settings.set(sessionLogWindow, window));
  }

  @override
  Widget build(BuildContext context) {
    final offRouteDetection = _offRouteDetection;
    // Disabled until the setting's been read.
    final setOffRouteDetection = offRouteDetection == null
        ? null
        : (bool on) => unawaited(
            StoreScope.of(context).settings.set(useOffRouteEstimate, on),
          );
    return AppListSection(
      header: 'Developer',
      children: [
        AppListTile(
          title: const Text('Developer mode'),
          subtitle: const Text(
            'Records routes and GPS fixes on this device. Turning it off '
            'deletes all session logs.',
            maxLines: 4,
          ),
          trailing: AppSwitch(
            value: true,
            onChanged: (on) {
              if (!on) _turnOff();
            },
          ),
          onTap: _turnOff,
        ),
        _ChoiceRow(
          title: 'Session logs kept',
          value: _window,
          options: {for (final n in sessionLogWindows) n: '$n'},
          onChanged: _choose,
        ),
        AppListTile(
          title: const Text('Session logs'),
          chevron: true,
          onTap: () => unawaited(context.push(sessionLogsLocation)),
        ),
        AppListTile(
          title: const Text('Use off-route estimate'),
          // Wraps: its own maxLines overrides iOS rows' one-line subtitle.
          subtitle: const Text(
            'Use GPS fixes and offline maps to estimate whether you’ve '
            'left the route. Turn off to use distance alone.',
            maxLines: 3,
            overflow: TextOverflow.ellipsis,
          ),
          trailing: AppSwitch(
            value: offRouteDetection ?? useOffRouteEstimate.defaultValue,
            onChanged: setOffRouteDetection,
          ),
          onTap: setOffRouteDetection == null
              ? null
              : () => setOffRouteDetection(!offRouteDetection!),
        ),
      ],
    );
  }
}

/// A setting with a platform menu, disabled until its value has been read.
class _ChoiceRow<T extends Object> extends StatelessWidget {
  const _ChoiceRow({
    required this.title,
    required this.value,
    required this.options,
    required this.onChanged,
  });

  final String title;
  final T? value;
  final Map<T, String> options;
  final ValueChanged<T> onChanged;

  @override
  Widget build(BuildContext context) {
    final muted = Theme.of(context).textTheme.bodyMedium
        ?.copyWith(color: Theme.of(context).colorScheme.onSurfaceVariant);
    Widget row(VoidCallback? onTap) => AppListTile(
      title: SizedBox(
        width: double.infinity,
        child: Wrap(
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 12,
          children: [
            Text(title, maxLines: 3),
            Text(options[value] ?? '', style: muted, maxLines: 2),
          ],
        ),
      ),
      onTap: onTap,
    );
    if (isCupertinoOf(context)) {
      return CupertinoMenuAnchor(
        useRootOverlay: true,
        menuChildren: [
          for (final option in options.entries)
            CupertinoMenuItem(
              trailing: option.key == value
                  ? const Icon(CupertinoIcons.checkmark)
                  : null,
              onPressed: () => onChanged(option.key),
              child: Text(option.value),
            ),
        ],
        builder: (context, controller, child) => row(
          value == null
              ? null
              : () =>
                    controller.isOpen ? controller.close() : controller.open(),
        ),
      );
    }
    return PopupMenuButton<T>(
      // The row says what it is; no tooltip.
      tooltip: '',
      enabled: value != null,
      initialValue: value,
      onSelected: onChanged,
      itemBuilder: (context) => [
        for (final option in options.entries)
          PopupMenuItem(value: option.key, child: Text(option.value)),
      ],
      // The menu button takes the row's taps.
      child: row(null),
    );
  }
}
