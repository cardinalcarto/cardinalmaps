/// Go mode's iOS Live Activity: what it shows, and the calls that start, update,
/// alert and end it, through the app's native code (`GoLiveActivity.swift`), whose
/// widget extension (`ios/GoActivity`) draws it.
///
/// Everything it shows is worded here, in Dart, so it can be localized with the rest
/// of the app: the native code only lays out what it's sent. What a trip's state says
/// is worked out once for both platforms (`goActivityContentOf` in `go_outside.dart`),
/// and `TripLiveActivity` keeps the activity in step with it; this is the pipe.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'go_answers.dart';

/// What a span of text is drawn in, from the activity's palette (light or dark, as
/// the Lock Screen is; the Dynamic Island is always dark).
enum GoTone {
  /// The text color.
  plain,

  /// The quieter text color, for words around the numbers.
  secondary,

  /// Real-time data's color: only for times that are real-time.
  live,

  /// For lateness: "2 min late".
  late,

  /// The rider's color, as their walk and puck are drawn.
  you,

  /// Asking for the rider's attention: "Answer".
  accent,

  /// The text color, bold.
  strong,
}

/// Some words, in a tone.
@immutable
class GoSpan {
  const GoSpan(this.text, {this.tone = GoTone.plain});

  final String text;
  final GoTone tone;

  Map<String, Object?> toMap() => {'text': text, 'tone': tone.name};

  @override
  bool operator ==(Object other) =>
      other is GoSpan && other.text == text && other.tone == tone;

  @override
  int get hashCode => Object.hash(text, tone);

  @override
  String toString() => 'GoSpan($text, ${tone.name})';
}

/// What a badge shows: a vehicle (with the route's name and colors), or a glyph.
enum GoGlyph {
  bus,
  tram,
  subway,
  rail,
  ferry,
  cableway,
  transit,
  walk,
  bike,

  /// The destination's flag, for the last leg.
  destination,
}

/// The badge leading the activity: the route's, in its colors, or a glyph alone.
@immutable
class GoBadge {
  const GoBadge(this.glyph, {this.name, this.color, this.textColor});

  final GoGlyph glyph;

  /// The route's short name, beside its vehicle; null for a glyph alone.
  final String? name;

  /// `RRGGBB`, as GTFS gives route colors; null for the app's own.
  final String? color;
  final String? textColor;

  Map<String, Object?> toMap() => {
    'glyph': glyph.name,
    'name': name,
    'color': color,
    'textColor': textColor,
  };
}

/// The line under the badge: a count with a verb before it ("leaves in" 9 min), or a
/// sentence ("Get off at Pine St in 3 min"), and what follows it.
@immutable
class GoHeadline {
  /// [verb] [value] [unit], [value] in [tone]: "arrives in 4 min".
  const GoHeadline.count({
    required String this.verb,
    required String this.value,
    required String this.unit,
    this.tone = GoTone.plain,
    this.detail = const [],
  }) : sentence = null;

  /// A sentence in place of the count, for the approach alert, a question, and
  /// arriving.
  const GoHeadline.sentence(String this.sentence, {this.detail = const []})
    : verb = null,
      value = null,
      unit = null,
      tone = GoTone.plain;

  final String? verb;
  final String? value;
  final String? unit;
  final GoTone tone;
  final String? sentence;

  /// At the end of the line: "8:44 AM · 2 min late".
  final List<GoSpan> detail;

  Map<String, Object?> toMap() => {
    'verb': verb,
    'value': value,
    'unit': unit,
    'tone': tone.name,
    'sentence': sentence,
    'detail': [for (final span in detail) span.toMap()],
  };
}

/// The bar under the headline. Positions run from 0, its start, to 1, its end.
@immutable
class GoTrack {
  /// Time on a walk or ride to the boarding stop: the rider's dots from [you] to the
  /// stop at [stop], then the time to spare up to the vehicle leaving, at [vehicle];
  /// none to spare when [vehicle] is at or before [stop]. The walk to the destination
  /// has no [vehicle]: its end, at [stop], is the destination.
  const GoTrack.walk({required this.stop, this.vehicle, this.you = 0})
    : ticks = const [],
      passed = 0,
      line = false;

  /// A line in the route's color with its stops at [ticks], faded up to [passed]:
  /// the vehicle coming to the rider's stop, at [vehicle]; or the rider on board,
  /// at [you], with the alighting stop at [stop].
  const GoTrack.line({
    required this.ticks,
    required this.passed,
    this.stop = 1,
    this.you,
    this.vehicle,
  }) : line = true;

  final bool line;
  final double stop;
  final double? you;
  final double? vehicle;
  final List<double> ticks;
  final double passed;

  Map<String, Object?> toMap() => {
    'kind': line ? 'line' : 'walk',
    'stop': stop,
    'you': you,
    'vehicle': vehicle,
    'ticks': ticks,
    'passed': passed,
  };
}

/// A question go mode is waiting on, with its answers: in the activity as buttons
/// (iOS 17 and later), else as a notification with actions.
@immutable
class GoQuestion {
  const GoQuestion({
    required this.id,
    required this.text,
    required this.choices,
  });

  /// [goQuestionId] of the prompt.
  final String id;

  /// "Still on the 44?"
  final String text;

  /// The answers, in the order they're offered, with their labels.
  final List<(GoAnswer, String)> choices;

  Map<String, Object?> toMap() => {
    'id': id,
    'text': text,
    'choices': [
      for (final (answer, label) in choices)
        {'answer': answer.name, 'label': label},
    ],
  };
}

/// Everything the Live Activity shows of the trip, worded.
///
/// It's sent whole each time and is held under ActivityKit's limit of 4 KB, encoded,
/// with room to spare for any trip.
@immutable
class GoActivityContent {
  const GoActivityContent({
    required this.badge,
    required this.compact,
    required this.minimal,
    required this.headline,
    this.headsign,
    this.track,
    this.trackStart = const [],
    this.trackEnd = const [],
    this.question,
    this.attention = false,
  });

  /// Leading the activity everywhere, the compact Dynamic Island included.
  final GoBadge badge;

  /// Where the vehicle is headed, beside the badge: "Harbor Point".
  final String? headsign;

  /// The compact Dynamic Island's trailing value: "in 9 min", "5 stops", "Answer".
  final GoSpan compact;

  /// The minimal Dynamic Island's few characters, in a ring: "5".
  final String minimal;

  final GoHeadline headline;
  final GoTrack? track;

  /// Under the track, at its start and its end: "6 min walk to Alder St" and "3 min
  /// to spare".
  final List<GoSpan> trackStart;
  final List<GoSpan> trackEnd;

  /// A question go mode is waiting on, if any.
  final GoQuestion? question;

  /// Whether it's calling for the rider's attention, as the approach alert does: a
  /// bell by the badge, and a ring around it on the Lock Screen.
  final bool attention;

  Map<String, Object?> toMap() => {
    'badge': badge.toMap(),
    'headsign': headsign,
    'compact': compact.toMap(),
    'minimal': minimal,
    'headline': headline.toMap(),
    'track': track?.toMap(),
    'trackStart': [for (final span in trackStart) span.toMap()],
    'trackEnd': [for (final span in trackEnd) span.toMap()],
    'question': question?.toMap(),
    'attention': attention,
  };
}

/// How long an ended activity stays on the Lock Screen.
@immutable
sealed class GoDismissal {
  const GoDismissal();

  /// Taken away at once.
  static const immediate = _Immediate();

  /// As long as the system keeps ended activities: up to four hours.
  static const system = _System();

  /// Until [at], or four hours, whichever is first.
  const factory GoDismissal.at(DateTime at) = _At;

  Map<String, Object?> toMap();
}

class _Immediate extends GoDismissal {
  const _Immediate();

  @override
  Map<String, Object?> toMap() => {'policy': 'immediate'};
}

class _System extends GoDismissal {
  const _System();

  @override
  Map<String, Object?> toMap() => {'policy': 'default'};
}

class _At extends GoDismissal {
  const _At(this.at);

  final DateTime at;

  @override
  Map<String, Object?> toMap() => {
    'policy': 'after',
    'at': at.millisecondsSinceEpoch,
  };
}

/// An answer given outside the app to the question named [question].
@immutable
class GoActivityAnswer {
  const GoActivityAnswer(this.question, this.answer);

  /// [GoQuestion.id].
  final String question;
  final GoAnswer answer;

  @override
  bool operator ==(Object other) =>
      other is GoActivityAnswer &&
      other.question == question &&
      other.answer == answer;

  @override
  int get hashCode => Object.hash(question, answer);

  @override
  String toString() => 'GoActivityAnswer($question, ${answer.name})';
}

/// Go mode's Live Activity, on iOS: started as go mode starts, updated as what it
/// shows changes, and ended as go mode ends.
abstract interface class GoLiveActivity {
  /// Starts the activity showing [content], [appName] on its Lock Screen card;
  /// whether it started. It doesn't where the rider has turned Live Activities off
  /// for the app, or below iOS 16.2, and only starts with the app in front.
  ///
  /// An activity already running is ended first.
  Future<bool> start(GoActivityContent content, {required String appName});

  /// Shows [content]. With no activity running (its start failed, or Live
  /// Activities were turned back on), it's started again if it can be; if the rider
  /// swiped it away, it isn't.
  ///
  /// A [GoActivityContent.question] not shown before alerts the rider, as
  /// [alert] does, with the question as its title; with [quiet], as while the app is
  /// in front, it's shown without alerting, and doesn't alert later.
  Future<void> update(GoActivityContent content, {bool quiet = false});

  /// Shows [content] and alerts the rider, once for [id] in the trip, however often
  /// it's asked: the Dynamic Island expands, or the Lock Screen card lights up, with
  /// a sound. [title] and [body] are what Apple Watch shows. With [quiet], as while
  /// the app is in front, it's shown with no alert, and [id] counts as alerted.
  ///
  /// With no activity showing (Live Activities turned off or unavailable, or the
  /// activity swiped away) and the app not in front, the alert is posted as a local
  /// notification in its place, [title] over [body], with a sound; a tap on it is
  /// [opened].
  Future<void> alert(
    GoActivityContent content, {
    required String id,
    required String title,
    required String body,
    bool quiet = false,
  });

  /// Ends the activity, showing [content], and takes it away as [dismissal] says.
  Future<void> end(
    GoActivityContent content, {
    GoDismissal dismissal = GoDismissal.immediate,
  });

  /// Asks for permission to notify, for questions asked while the activity can't
  /// take answers; whether it's given.
  Future<bool> requestNotificationPermission();

  /// Answers given from the activity's buttons, or a notification's actions.
  Stream<GoActivityAnswer> get answers;

  /// Each tap on an alert or a question posted as a notification in the activity's
  /// place ([alert], [update]), which opens the app: go mode's screen should show, as
  /// a tap on the activity shows it via the app’s own URL scheme.
  Stream<void> get opened;
}

/// What carries messages to and from the native code: the platform's, or a fake in
/// tests.
abstract class GoActivityChannel {
  Future<T?> invoke<T>(String method, [Object? arguments]);

  /// Called with each message from the native code.
  set onCall(void Function(String method, Object? arguments)? onCall);
}

/// [GoActivityChannel] on `cardinal/go/activity`, which `GoLiveActivity.swift`
/// serves.
class PlatformGoActivityChannel implements GoActivityChannel {
  static const _channel = MethodChannel('cardinal/go/activity');

  @override
  Future<T?> invoke<T>(String method, [Object? arguments]) =>
      _channel.invokeMethod<T>(method, arguments);

  @override
  set onCall(void Function(String method, Object? arguments)? onCall) =>
      _channel.setMethodCallHandler(
        onCall == null
            ? null
            : (call) async => onCall(call.method, call.arguments),
      );
}

/// [GoLiveActivity] through the app's native code.
///
/// Calls, all with maps:
///
/// - `start` `{appName, content}`, answering whether it started;
/// - `update` `{content, alert}`, `alert` null or `{title, body}`, with `notify:
///   true` for an [alert]'s (not a question's), which the native code posts as a
///   notification when no activity shows;
/// - `end` `{content, dismissal}`;
/// - `requestNotificationPermission`, answering whether it's given.
///
/// The native code calls `answer` `{question, answer}`, and `open` as an alert
/// posted as a notification is tapped.
class ChannelGoLiveActivity implements GoLiveActivity {
  ChannelGoLiveActivity({GoActivityChannel? channel})
    : _channel = channel ?? PlatformGoActivityChannel() {
    _channel.onCall = _called;
  }

  final GoActivityChannel _channel;
  final _answers = StreamController<GoActivityAnswer>.broadcast();
  final _opened = StreamController<void>.broadcast();

  /// The alerts given in this trip, by id.
  final _alerted = <String>{};

  /// The question last shown, which has alerted the rider.
  String? _asked;

  @override
  Stream<GoActivityAnswer> get answers => _answers.stream;

  @override
  Stream<void> get opened => _opened.stream;

  void _called(String method, Object? arguments) {
    if (method == 'open') {
      _opened.add(null);
      return;
    }
    if (method != 'answer' || arguments is! Map) return;
    final question = arguments['question'];
    final answer = GoAnswer.named(arguments['answer']);
    if (question is! String || answer == null) return;
    _answers.add(GoActivityAnswer(question, answer));
  }

  @override
  Future<bool> start(
    GoActivityContent content, {
    required String appName,
  }) async {
    _alerted.clear();
    _asked = content.question?.id;
    return await _quietly(
          () => _channel.invoke<bool>('start', {
            'appName': appName,
            'content': content.toMap(),
          }),
        ) ??
        false;
  }

  @override
  Future<void> update(GoActivityContent content, {bool quiet = false}) {
    final question = content.question;
    final ask = question != null && question.id != _asked && !quiet;
    _asked = question?.id;
    return _update(content, ask ? {'title': question.text, 'body': ''} : null);
  }

  @override
  Future<void> alert(
    GoActivityContent content, {
    required String id,
    required String title,
    required String body,
    bool quiet = false,
  }) {
    _asked = content.question?.id;
    if (!_alerted.add(id) || quiet) return _update(content, null);
    return _update(content, {'title': title, 'body': body, 'notify': true});
  }

  Future<void> _update(
    GoActivityContent content,
    Map<String, Object?>? alert,
  ) => _quietly(
    () => _channel.invoke<void>('update', {
      'content': content.toMap(),
      'alert': alert,
    }),
  );

  @override
  Future<void> end(
    GoActivityContent content, {
    GoDismissal dismissal = GoDismissal.immediate,
  }) {
    _alerted.clear();
    _asked = null;
    return _quietly(
      () => _channel.invoke<void>('end', {
        'content': content.toMap(),
        'dismissal': dismissal.toMap(),
      }),
    );
  }

  @override
  Future<bool> requestNotificationPermission() async =>
      await _quietly(
        () => _channel.invoke<bool>('requestNotificationPermission'),
      ) ??
      false;

  void dispose() {
    _channel.onCall = null;
    unawaited(_answers.close());
    unawaited(_opened.close());
  }

  static Future<T?> _quietly<T>(Future<T?> Function() call) async {
    try {
      return await call();
    } on Object catch (e) {
      // Go mode goes on without its Live Activity.
      debugPrint('go: live activity: $e');
      return null;
    }
  }
}

/// Gives [go] the answers [activity] brings, each to the question it names
/// ([answerGoQuestion]); cancel the subscription to stop.
StreamSubscription<GoActivityAnswer> answerFromLiveActivity(
  GoLiveActivity activity,
  GoQuestions go,
) => activity.answers.listen((a) => answerGoQuestion(go, a.question, a.answer));
