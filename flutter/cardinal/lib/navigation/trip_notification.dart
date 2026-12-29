/// The one Android notification for whatever trip is under way, turn-by-turn's or go
/// mode's, which the foreground service that keeps fixes coming with the screen off
/// shows; and go mode's alerts beside it.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart' show AppLifecycleState, WidgetsBinding;
import 'package:material_ui/material_ui.dart'
    show DefaultMaterialLocalizations, TimeOfDay;

import '../go/go_controller.dart';
import '../go/go_outside.dart';
import '../l10n/app_localizations.dart';
import '../l10n/lookup.dart';
import '../store/store.dart';
import '../units.dart';
import 'navigation_controller.dart';
import 'navigation_notification.dart';
import 'shared_fixes.dart';

/// How often go mode's notification is worded again while nothing else changes it, so
/// its minutes count down.
const goNotificationTick = Duration(seconds: 10);

/// A clock time in the device's 12- or 24-hour clock, in English as the app's strings
/// are for now.
String deviceClock(int hour, int minute) =>
    const DefaultMaterialLocalizations().formatTimeOfDay(
      TimeOfDay(hour: hour, minute: minute),
      alwaysUse24HourFormat: PlatformDispatcher.instance.alwaysUse24HourFormat,
    );

/// Whether the app is in front, on the screen and taking touches.
bool appInFront() =>
    WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed;

/// Keeps the trip's Android notification in step with turn-by-turn ([controller]) and
/// go mode ([go]), through [notifier].
///
/// ## Who keeps the service
///
/// The notification is the foreground service's, so it shows while [fixes] has
/// a listener that needs fixes with the screen off ([SharedFixes.background]): a
/// turn-by-turn trip, or go mode from Go until it ends. Turn-by-turn ending inside go
/// mode, for a transfer, leaves the service running for go mode. With no more fixes,
/// the service finishes as soon as any final arrival announcement does. Free drive
/// for a car takes fixes without it. An Android Auto test drive posts an
/// ordinary notification instead, as the simulated drive needs no GPS.
///
/// ## What it says
///
/// - Turn-by-turn alone: [navigationNoticeOf] its trip, as ever.
/// - Go mode alone: [goNoticeOf] its trip, a Live Update on Android 16 and later.
/// - Turn-by-turn inside go mode: turn-by-turn's maneuver, the one thing to act on
///   while walking, with go mode's state ("44 leaves in 9 min") as the subtext, and
///   go mode's status chip; End ends both.
///
/// It's shown again only when what it says changes, as when the maneuver or its
/// rounded distance does, or go mode's minutes count down ([goNotificationTick]).
///
/// As the first trip with the phone app in front starts, it asks for permission to notify, once
/// ([navigationNotificationAsked]); whatever the answer, the trip goes on, and it's
/// never asked again.
///
/// End on the notification ends both trips ([NavigationController.end],
/// [GoController.end]); the navigation screen goes back to directions as the trip
/// ends, now if the app is showing, or as it's next opened.
///
/// ## Go mode's alerts
///
/// Each of [goAlertsOf] is shown once as it appears, and taken away when its notice
/// goes, as when it's answered in the app. While the app is in front ([foreground]),
/// one is posted quietly ([NavigationAlert.quiet]): no heads-up, sound or vibration,
/// since go mode's screen and bubble say the same; in the background it alerts. Its actions answer the notice
/// ([answerGoAlert]) through the engine, which runs while the trip does, with the
/// app's screen showing or not.
///
/// Tapping the notification or an alert while go mode runs opens the app and calls
/// [onOpenGo], for go mode's screen to show. Its Directions, while go mode's rider is
/// on a leg on the streets, opens the app and calls [onDirections].
class TripNotification {
  TripNotification({
    required this.controller,
    required this.fixes,
    required this.notifier,
    required this.settings,
    this.go,
    this.speechIdle,
    AppLocalizations Function()? words,
    ClockFormat? clock,
    DateTime Function()? now,
    bool Function()? foreground,
  }) : _words = words ?? deviceLocalizations,
       _clock = clock ?? deviceClock,
       _now = now ?? DateTime.now,
       _foreground = foreground ?? appInFront;

  final NavigationController controller;
  final SharedFixes fixes;
  final NavigationNotifier notifier;
  final SettingsStore settings;
  final GoController? go;
  final Future<void> Function()? speechIdle;
  final AppLocalizations Function() _words;
  final ClockFormat _clock;
  final DateTime Function() _now;
  final bool Function() _foreground;

  /// Called when a notification opens the app while go mode runs: go mode's screen
  /// should show (`showGoScreen`). The app binds it.
  VoidCallback? onOpenGo;

  /// Called when the notification's Directions opens the app while go mode runs:
  /// turn-by-turn should show for the leg on the streets the rider is on
  /// (`openGoDirections`). The app binds it.
  VoidCallback? onDirections;

  /// The [unitSystem] setting, until it's read: the device region's.
  UnitSystem _units = UnitSystem.locale;
  StreamSubscription<UnitSystem>? _watchUnits;

  /// What was last shown; null while hidden.
  NavigationNotice? _shown;
  int _revision = 0;

  /// Go mode's alerts showing, by key.
  final _alerts = <String, NavigationAlert>{};

  /// Words go mode's notification again while it runs.
  Timer? _tick;

  /// Starts following the controllers.
  void start() {
    notifier
      ..onEnd = _end
      ..onAnswer = _answer
      ..onOpen = _open;
    controller.addListener(_changed);
    go?.addListener(_changed);
    fixes.background.addListener(_changed);
    _watchUnits = settings.watch(unitSystem).listen((units) {
      if (units == _units) return;
      _units = units;
      _changed();
    });
    _changed();
  }

  void dispose() {
    _revision++;
    notifier
      ..onEnd = null
      ..onAnswer = null
      ..onOpen = null;
    controller.removeListener(_changed);
    go?.removeListener(_changed);
    fixes.background.removeListener(_changed);
    _tick?.cancel();
    _tick = null;
    unawaited(_watchUnits?.cancel());
  }

  bool get _going => go != null && go!.state != GoState.idle;

  void _changed() {
    _ticking();
    _showAlerts();
    // During a replacement, End and Start happen in the same turn. Wait
    // for SharedFixes to release the last background listener before
    // stopping its service, which may be unable to restart on a locked phone.
    if (fixes.background.value &&
        controller.state == NavigationState.idle &&
        !_going) {
      return;
    }
    final simulating =
        controller.testDrive && controller.state != NavigationState.arrived;
    final notice = fixes.background.value || simulating ? _notice() : null;
    if (notice == _shown) return;
    final first = _shown == null;
    _shown = notice;
    _revision++;
    if (notice == null) {
      unawaited(_hide(_revision));
      return;
    }
    unawaited(notifier.show(notice));
    if (first) unawaited(_askOnce());
  }

  Future<void> _hide(int revision) async {
    // Android can destroy the last engine when the service ends. The GPS
    // subscription is already gone, but it may still be saying "Arrived".
    if (controller.state == NavigationState.arrived) await speechIdle?.call();
    if (_revision == revision) await notifier.hide();
  }

  /// What the notification says now, from the rules in the class's description.
  NavigationNotice? _notice() {
    final words = _words();
    final navigation = navigationNoticeOf(
      controller,
      words: words,
      units: _units.onDevice,
    );
    final go = this.go;
    if (go == null || !_going) return navigation;
    final going = goNoticeOf(go, words: words, now: _now(), clock: _clock);
    if (navigation == null || going == null) return going ?? navigation;
    return NavigationNotice(
      title: navigation.title,
      text: navigation.text,
      glyph: navigation.glyph,
      turnByTurn: navigation.turnByTurn,
      channel: navigation.channel,
      end: words.goNotificationEnd,
      subText: going.title,
      chip: going.chip,
      chipGlyph: going.chipGlyph,
      open: NavigationNotice.openGo,
    );
  }

  void _ticking() {
    if (_going) {
      _tick ??= Timer.periodic(goNotificationTick, (_) => _changed());
    } else {
      _tick?.cancel();
      _tick = null;
    }
  }

  void _showAlerts() {
    final go = this.go;
    final alerts = go == null || !_going
        ? const <NavigationAlert>[]
        : goAlertsOf(go, words: _words(), now: _now(), clock: _clock);
    final keys = {for (final a in alerts) a.key};
    for (final key in List.of(_alerts.keys)) {
      if (keys.contains(key)) continue;
      _alerts.remove(key);
      unawaited(notifier.cancelAlert(key));
    }
    for (final alert in alerts) {
      if (_alerts.containsKey(alert.key)) continue;
      _alerts[alert.key] = alert;
      unawaited(notifier.alert(alert.withQuiet(_foreground())));
    }
  }

  Future<void> _askOnce() async {
    if (await settings.get(navigationNotificationAsked)) return;
    // A trip can start on Android Auto with no phone activity to ask through.
    if (_shown == null || !_foreground()) return;
    await settings.set(navigationNotificationAsked, true);
    await notifier.requestPermission();
  }

  void _end() {
    unawaited(controller.end());
    final go = this.go;
    if (go != null) unawaited(go.end());
  }

  void _answer(String key, String answer) {
    final go = this.go;
    if (go != null) answerGoAlert(go, key, answer);
  }

  void _open(String open) {
    if (!_going) return;
    switch (open) {
      case NavigationNotice.openGo:
        onOpenGo?.call();
      case NavigationNotice.openDirections:
        onDirections?.call();
    }
  }
}
