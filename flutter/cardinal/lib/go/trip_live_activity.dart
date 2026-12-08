/// Keeps go mode's iOS Live Activity in step with go mode, from the words go mode's
/// Android notification has too (`go_outside.dart`).
library;

import 'dart:async';
import 'dart:convert';

import '../l10n/app_localizations.dart';
import '../l10n/lookup.dart';
import '../navigation/navigation_notification.dart'
    show navigationNotificationAsked;
import '../navigation/trip_notification.dart'
    show appInFront, deviceClock, goNotificationTick;
import '../store/store.dart';
import 'go_controller.dart';
import 'go_outside.dart';
import 'live_activity.dart';

/// Keeps [activity] showing [go]'s trip, as [goActivityContentOf] words it.
///
/// | Go mode | Then |
/// |---|---|
/// | starts (Go) | the activity started, [appName] on its Lock Screen card; notification permission asked once ever ([navigationNotificationAsked]), for questions asked where the activity can't take answers |
/// | what it shows changes, or every [goNotificationTick] as its minutes count down | the activity updated, only when what it shows changed |
/// | a question shows ("Still on the 40?") | the update alerts, once for that question ([GoLiveActivity.update]) |
/// | the ride's departure left ([GoController.left]) | the activity updated as ever, counting to the next of its line: no alert |
/// | an [ApproachAlert] shows | the update alerts, once for that ride ([GoLiveActivity.alert]); with no activity showing (Live Activities off or unavailable), as a local notification in its place, in the same words |
/// | a [LeaveAlert] shows | the same, once for that departure: "Time to leave" |
/// | that notification, or a question's, is tapped ([GoLiveActivity.opened]) | go mode's screen shown ([onOpenGo]), unless go mode has ended |
/// | ends (idle) | the activity ended at once, as go mode doesn't outlive the trip |
///
/// While the app is in front ([foreground]), nothing alerts: go mode's screen and
/// bubble say the same. The activity is updated quietly, and an alert or question
/// that came then doesn't alert later.
///
/// Answers tapped on the activity, or on its notification, go to [go]
/// ([answerFromLiveActivity]).
///
/// Notification permission, asked once as the first trip starts, is for the
/// notifications posted in the activity's place: questions where it can't take
/// answers, and the approach and leave alerts where there's no activity.
class TripLiveActivity {
  TripLiveActivity({
    required this.go,
    required this.activity,
    required this.settings,
    this.appName = 'Cardinal',
    AppLocalizations Function()? words,
    ClockFormat? clock,
    DateTime Function()? now,
    bool Function()? foreground,
  }) : _words = words ?? deviceLocalizations,
       _clock = clock ?? deviceClock,
       _now = now ?? DateTime.now,
       _foreground = foreground ?? appInFront;

  final GoController go;
  final GoLiveActivity activity;
  final SettingsStore settings;
  final String appName;
  final AppLocalizations Function() _words;
  final ClockFormat _clock;
  final DateTime Function() _now;
  final bool Function() _foreground;

  /// What it last showed, encoded, while it runs; null while it doesn't.
  String? _shown;
  GoActivityContent? _last;

  /// The approach and leave alerts given in this trip, by key.
  final _alerted = <String>{};

  /// Shows go mode's screen: as an alert posted as a notification in the activity's
  /// place is tapped. `showGoScreen`, as the activity's own link does.
  void Function()? onOpenGo;

  Timer? _tick;
  StreamSubscription<GoActivityAnswer>? _answers;
  StreamSubscription<void>? _opened;

  /// Starts following go mode.
  void start() {
    go.addListener(_changed);
    _answers = answerFromLiveActivity(activity, go);
    _opened = activity.opened.listen((_) {
      // As the activity's link: nothing once go mode has ended.
      if (go.state != GoState.idle) onOpenGo?.call();
    });
    _changed();
  }

  void dispose() {
    go.removeListener(_changed);
    _tick?.cancel();
    _tick = null;
    unawaited(_answers?.cancel());
    unawaited(_opened?.cancel());
  }

  void _changed() {
    final going = go.state != GoState.idle;
    if (going) {
      _tick ??= Timer.periodic(goNotificationTick, (_) => _changed());
    } else {
      _tick?.cancel();
      _tick = null;
    }
    final words = _words();
    final now = _now();
    final content = going
        ? goActivityContentOf(go, words: words, now: now, clock: _clock)
        : null;
    if (content == null) {
      final last = _last;
      if (_shown != null && last != null) unawaited(activity.end(last));
      _shown = null;
      _last = null;
      _alerted.clear();
      return;
    }
    final quiet = _foreground();
    final encoded = jsonEncode(content.toMap());
    final first = _shown == null;
    _last = content;
    if (first) {
      _shown = encoded;
      unawaited(activity.start(content, appName: appName));
      unawaited(_askOnce());
    }
    // The approach alert, once a ride, and the leave alert, once a departure.
    final alerts = goAlertsOf(go, words: words, now: now, clock: _clock);
    for (final notice in go.notices) {
      if (notice is! ApproachAlert && notice is! LeaveAlert) continue;
      final key = goAlertKey(notice)!;
      final alert = alerts.where((a) => a.key == key).firstOrNull;
      if (alert == null || !_alerted.add(key)) continue;
      _shown = encoded;
      unawaited(
        activity.alert(
          content,
          id: key,
          title: alert.title,
          body: alert.text ?? '',
          quiet: quiet,
        ),
      );
      return;
    }
    if (first || encoded == _shown) return;
    _shown = encoded;
    unawaited(activity.update(content, quiet: quiet));
  }

  Future<void> _askOnce() async {
    if (await settings.get(navigationNotificationAsked)) return;
    await settings.set(navigationNotificationAsked, true);
    await activity.requestNotificationPermission();
  }
}
