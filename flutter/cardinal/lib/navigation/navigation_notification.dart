/// Navigation's Android notification: the foreground service's, which keeps the trip
/// going with the screen off, showing the next maneuver, or what the trip's status card
/// says, with End; what it's made of, for go mode's too (`go_outside.dart`), and
/// what shows it (`TripNotification` keeps it in step).
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart' show IconData;
import 'package:routing/routing.dart';

import '../l10n/app_localizations.dart';
import '../store/store.dart';
import '../units.dart';
import 'maneuver_icon.dart';
import 'navigation_controller.dart';
import 'navigation_format.dart';
import 'navigation_location.dart';
import 'navigation_status.dart';

/// What the navigation notification says: turn-by-turn's, go mode's, or both
/// (`TripNotification`).
@immutable
class NavigationNotice {
  const NavigationNotice({
    required this.title,
    this.text,
    this.glyph,
    required this.channel,
    required this.end,
    this.subText,
    this.detail,
    this.chip,
    this.chipGlyph,
    this.badge,
    this.progress,
    this.open,
    this.directions,
    this.turnByTurn = false,
    this.testDrive = false,
  });

  /// The first line: the distance to the maneuver, or what the status card says; go
  /// mode's state, as "44 leaves in 9 min".
  final String title;

  /// The line under it: the maneuver's instruction, or the status card's detail.
  final String? text;

  /// The large icon, in the app's icon font or Material's: a maneuver's. A [badge]
  /// takes its place.
  final IconData? glyph;

  /// The notification channel's name, as the system's settings list it.
  final String channel;

  /// The End action's label.
  final String end;

  /// The short line in the notification's header: go mode's state while turn-by-turn
  /// shows a transfer's maneuver, or the walk while a notice takes the text's place.
  final String? subText;

  /// A line under [text] in the expanded notification, where it isn't a Live Update.
  final String? detail;

  /// The status bar chip's text on Android 16's Live Updates, such as "in 9 min" or
  /// "5 stops". It asks for the notification to be promoted to a Live Update; without
  /// it, the notification is an ordinary one.
  final String? chip;

  /// The chip's icon, which is the notification's small icon: the vehicle's.
  final IconData? chipGlyph;

  /// A route's badge, drawn as the large icon in [glyph]'s place.
  final NoticeBadge? badge;

  /// The Live Update's progress bar.
  final NoticeProgress? progress;

  /// What tapping it opens past the app itself: [openGo] for go mode's screen.
  final String? open;

  /// [open] for go mode's screen.
  static const openGo = 'go';

  /// What the Directions action opens past the app: turn-by-turn for the leg on the
  /// streets go mode's rider is on, over go mode's screen.
  static const openDirections = 'directions';

  /// The Directions action's label, while go mode's rider is on a leg on the streets;
  /// null for no such action.
  final String? directions;

  /// Android Auto shows ongoing guidance in its rail even while another
  /// app is visible. Transit status and the arrival screen aren't guidance.
  final bool turnByTurn;

  /// Simulated Android Auto guidance needs an ordinary notification only.
  final bool testDrive;

  Map<String, Object?> toMap() => {
    'title': title,
    'text': text,
    'glyph': glyph?.codePoint,
    'glyphFont': glyph?.fontFamily,
    'channel': channel,
    'end': end,
    'subText': subText,
    'detail': detail,
    'chip': chip,
    'chipGlyph': chipGlyph?.codePoint,
    'chipGlyphFont': chipGlyph?.fontFamily,
    'badge': badge?.toMap(),
    'progress': progress?.toMap(),
    'open': open,
    'directions': directions,
    'turnByTurn': turnByTurn,
    'testDrive': testDrive,
  };

  @override
  bool operator ==(Object other) =>
      other is NavigationNotice &&
      other.title == title &&
      other.text == text &&
      other.glyph == glyph &&
      other.channel == channel &&
      other.end == end &&
      other.subText == subText &&
      other.detail == detail &&
      other.chip == chip &&
      other.chipGlyph == chipGlyph &&
      other.badge == badge &&
      other.progress == progress &&
      other.open == open &&
      other.turnByTurn == turnByTurn &&
      other.testDrive == testDrive &&
      other.directions == directions;

  @override
  int get hashCode => Object.hash(
    title,
    text,
    glyph,
    channel,
    end,
    subText,
    detail,
    chip,
    chipGlyph,
    badge,
    progress,
    open,
    directions,
    turnByTurn,
    testDrive,
  );

  @override
  String toString() =>
      'NavigationNotice($title, $text, $glyph'
      '${subText == null ? '' : ', sub: $subText'}'
      '${chip == null ? '' : ', chip: $chip'})';
}

/// A route's badge, as the itinerary draws it: its name on its color.
@immutable
class NoticeBadge {
  const NoticeBadge(this.text, {this.color, this.textColor});

  final String text;

  /// `RRGGBB`, as the feed gives it; the app's own when null.
  final String? color;
  final String? textColor;

  Map<String, Object?> toMap() => {
    'text': text,
    'color': color,
    'textColor': textColor,
  };

  @override
  bool operator ==(Object other) =>
      other is NoticeBadge &&
      other.text == text &&
      other.color == color &&
      other.textColor == textColor;

  @override
  int get hashCode => Object.hash(text, color, textColor);

  @override
  String toString() => 'NoticeBadge($text)';
}

/// A Live Update's progress bar (Android 16's `ProgressStyle`): [progress] of
/// [length], with [points] marked along it, such as a ride's stops.
@immutable
class NoticeProgress {
  const NoticeProgress({
    required this.length,
    required this.progress,
    this.points = const [],
    this.color,
    this.tracker,
    this.endGlyph,
  });

  final int length;
  final int progress;
  final List<int> points;

  /// `RRGGBB`, the route's; the system's own when null.
  final String? color;

  /// The icon that rides the bar at [progress]: the vehicle, or the walker.
  final IconData? tracker;

  /// The icon at the bar's end: the vehicle walked to, or the destination.
  final IconData? endGlyph;

  Map<String, Object?> toMap() => {
    'length': length,
    'progress': progress,
    'points': points,
    'color': color,
    'tracker': tracker?.codePoint,
    'trackerFont': tracker?.fontFamily,
    'end': endGlyph?.codePoint,
    'endFont': endGlyph?.fontFamily,
  };

  @override
  bool operator ==(Object other) =>
      other is NoticeProgress &&
      other.length == length &&
      other.progress == progress &&
      listEquals(other.points, points) &&
      other.color == color &&
      other.tracker == tracker &&
      other.endGlyph == endGlyph;

  @override
  int get hashCode => Object.hash(
    length,
    progress,
    Object.hashAll(points),
    color,
    tracker,
    endGlyph,
  );

  @override
  String toString() => 'NoticeProgress($progress/$length, $points)';
}

/// A heads-up the rider is asked to see or answer, apart from the ongoing
/// notification, on its own high-priority channel: go mode's approach alert and its
/// questions.
@immutable
class NavigationAlert {
  const NavigationAlert({
    required this.key,
    required this.title,
    this.text,
    this.badge,
    this.actions = const [],
    required this.channel,
    this.quiet = false,
  });

  /// Which alert it is, which its actions' answers come back with: one per notice.
  final String key;
  final String title;
  final String? text;
  final NoticeBadge? badge;
  final List<AlertAction> actions;

  /// Its channel's name, as the system's settings list it.
  final String channel;

  /// Whether it's posted without a heads-up, sound or vibration, as while the app is
  /// in front, where go mode's screen and bubble say the same.
  final bool quiet;

  /// This alert, [quiet] or not.
  NavigationAlert withQuiet(bool quiet) => NavigationAlert(
    key: key,
    title: title,
    text: text,
    badge: badge,
    actions: actions,
    channel: channel,
    quiet: quiet,
  );

  Map<String, Object?> toMap() => {
    'key': key,
    'title': title,
    'text': text,
    'badge': badge?.toMap(),
    'actions': [for (final a in actions) a.toMap()],
    'channel': channel,
    'quiet': quiet,
  };

  @override
  bool operator ==(Object other) =>
      other is NavigationAlert &&
      other.key == key &&
      other.title == title &&
      other.text == text &&
      other.badge == badge &&
      listEquals(other.actions, actions) &&
      other.channel == channel &&
      other.quiet == quiet;

  @override
  int get hashCode => Object.hash(
    key,
    title,
    text,
    badge,
    Object.hashAll(actions),
    channel,
    quiet,
  );

  @override
  String toString() => 'NavigationAlert($key, $title, $text, $actions)';
}

/// A button on a [NavigationAlert]: its [label], and the [answer] it sends back.
@immutable
class AlertAction {
  const AlertAction(this.label, this.answer);

  final String label;
  final String answer;

  Map<String, Object?> toMap() => {'label': label, 'answer': answer};

  @override
  bool operator ==(Object other) =>
      other is AlertAction && other.label == label && other.answer == answer;

  @override
  int get hashCode => Object.hash(label, answer);

  @override
  String toString() => '$label: $answer';
}

/// What the notification says for [controller]'s trip, in [words], with distances in
/// [units] (metric or imperial); null when there's no trip.
///
/// It says what the navigation screen's banner does:
///
/// - the next maneuver: the distance to it, rounded as the banner rounds it, over its
///   primary instruction, with its icon; the instruction alone before there's a
///   distance, and "Navigating" before there's a maneuver;
/// - in the banner's place, a status card's title and detail ([navigationStatusOf]),
///   such as "Finding a new route…", with no icon;
/// - once arrived, "You've arrived" over the destination's name, with the arrival's
///   icon.
NavigationNotice? navigationNoticeOf(
  NavigationController controller, {
  required AppLocalizations words,
  required UnitSystem units,
}) {
  NavigationNotice notice(String title, [String? text, IconData? glyph]) =>
      NavigationNotice(
        title: title,
        text: text,
        glyph: glyph,
        channel: words.navigationNotificationChannel,
        end: controller.testDrive
            ? words.navigationEndTestDrive
            : words.navigationNotificationEnd,
        testDrive: controller.testDrive,
        turnByTurn: controller.state != NavigationState.arrived,
      );

  final state = controller.state;
  if (state == NavigationState.idle) return null;
  if (state == NavigationState.arrived) {
    return notice(
      words.navigationArrived,
      controller.destinationName,
      maneuverIcon(
            ManeuverType.arrive,
            ArrivalContent.sideOf(controller.steps),
          ) ??
          maneuverIcon(ManeuverType.arrive, null),
    );
  }
  final status = navigationStatusOf(controller);
  if (status != null) {
    return switch (status) {
      NavigationStatus.locationProblem => switch (controller.locationProblem ??
          LocationProblem.failed) {
        LocationProblem.off => notice(
          words.navigationLocationOff,
          words.navigationLocationOffDetail,
        ),
        LocationProblem.denied => notice(
          words.navigationLocationDenied,
          words.navigationLocationDeniedDetail,
        ),
        LocationProblem.failed => notice(words.navigationLocationFailed),
      },
      NavigationStatus.rerouting => notice(words.navigationRerouting),
      NavigationStatus.rerouteFailed => notice(
        switch (controller.rerouteFailure ?? RerouteFailure.failed) {
          RerouteFailure.noRoute => words.navigationRerouteNoRoute,
          RerouteFailure.outsideOfflineArea =>
            words.navigationRerouteOutsideArea,
          RerouteFailure.noOfflineArea => words.navigationRerouteNoOfflineArea,
          RerouteFailure.failed => words.navigationRerouteFailed,
        },
        words.navigationRerouteRetrying,
      ),
      NavigationStatus.offRoute => notice(words.navigationOffRoute),
      NavigationStatus.acquiring => notice(words.navigationWaitingForGps),
    };
  }
  final update = controller.update;
  final primary = update?.visualInstruction?.primary;
  if (primary == null) return notice(words.navigationNotificationText);
  final glyph = maneuverIcon(primary.maneuverType, primary.maneuverModifier);
  final distance = update?.progress?.distanceToNextManeuver;
  if (distance == null) return notice(primary.text, null, glyph);
  return notice(
    formatManeuverDistance(distance, units: units, words: words),
    primary.text,
    glyph,
  );
}

/// What shows the navigation notification: the platform's, or a fake in tests.
abstract class NavigationNotifier {
  /// Shows [notice], starting what keeps navigation going with the screen off if it
  /// isn't running yet.
  Future<void> show(NavigationNotice notice);

  /// Takes the notification away, stopping what keeps navigation going.
  Future<void> hide();

  /// Shows [alert] as a heads-up, apart from the ongoing notification.
  Future<void> alert(NavigationAlert alert);

  /// Takes away the alert whose [NavigationAlert.key] is [key], if it's showing.
  Future<void> cancelAlert(String key);

  /// Asks for permission to show notifications, where the platform asks; whether
  /// they may be shown.
  Future<bool> requestPermission();

  /// Called when the notification's End is tapped.
  set onEnd(VoidCallback? onEnd);

  /// Called when an alert's action is tapped, with the alert's key and the action's
  /// answer.
  set onAnswer(void Function(String key, String answer)? onAnswer);

  /// Called when tapping a notification opens the app, with its
  /// [NavigationNotice.open].
  set onOpen(void Function(String open)? onOpen);
}

/// [NavigationNotifier] on Android, through the app's native code on `cardinal/navigation`
/// (`NavigationChannels.kt`), whose foreground service (`NavigationService.kt`) shows
/// the notification.
class AndroidNavigationNotifier implements NavigationNotifier {
  AndroidNavigationNotifier() {
    channel.setMethodCallHandler((call) async {
      switch (call.method) {
        case 'end':
          _onEnd?.call();
        case 'answer':
          final args = call.arguments as Map<Object?, Object?>;
          _onAnswer?.call(args['key']! as String, args['answer']! as String);
        case 'open':
          _onOpen?.call(call.arguments as String);
      }
    });
  }

  static const channel = MethodChannel('cardinal/navigation');

  VoidCallback? _onEnd;
  void Function(String key, String answer)? _onAnswer;
  void Function(String open)? _onOpen;

  @override
  set onEnd(VoidCallback? onEnd) => _onEnd = onEnd;

  @override
  set onAnswer(void Function(String key, String answer)? onAnswer) =>
      _onAnswer = onAnswer;

  @override
  set onOpen(void Function(String open)? onOpen) => _onOpen = onOpen;

  @override
  Future<void> show(NavigationNotice notice) =>
      _quietly(() => channel.invokeMethod<void>('show', notice.toMap()));

  @override
  Future<void> hide() => _quietly(() => channel.invokeMethod<void>('hide'));

  @override
  Future<void> alert(NavigationAlert alert) =>
      _quietly(() => channel.invokeMethod<void>('alert', alert.toMap()));

  @override
  Future<void> cancelAlert(String key) =>
      _quietly(() => channel.invokeMethod<void>('cancelAlert', key));

  @override
  Future<bool> requestPermission() async =>
      await _quietly(
        () => channel.invokeMethod<bool>('requestNotificationPermission'),
      ) ??
      false;

  static Future<T?> _quietly<T>(Future<T?> Function() call) async {
    try {
      return await call();
    } on Object catch (e) {
      // Navigation goes on without its notification.
      debugPrint('navigation: notification: $e');
      return null;
    }
  }
}

/// Whether the notification permission has been asked for as a trip started, so it's
/// asked once and never again, whatever the answer.
final navigationNotificationAsked = Setting.flag(
  'navigation.notificationAsked',
  false,
);
