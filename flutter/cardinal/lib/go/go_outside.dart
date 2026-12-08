/// What go mode says outside the app, worded once for both platforms: on Android the
/// ongoing notification, as a Live Update on Android 16, and its alerts
/// (`TripNotification` shows them); on iOS the Live Activity, laid out from the same
/// words ([goActivityContentOf], which `TripLiveActivity` shows).
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart' show Icons, IconData;

import '../directions/connections.dart';
import '../directions/transit_plan.dart';
import '../directions/transit_sheet.dart'
    show readableTextColor, streetIcon, vehicleIcon;
import '../l10n/app_localizations.dart';
import '../navigation/navigation_notification.dart';
import '../transit/countdown.dart';
import 'go_answers.dart' as answers;
import 'go_controller.dart';
import 'go_signals.dart';
import 'live_activity.dart';

/// Writes a clock time, [hour] and [minute], as the rider's settings have it.
typedef ClockFormat = String Function(int hour, int minute);

/// How far along a Live Update's bar each stop is, and its length for a walk.
const _step = 100;

/// What go mode's notification says for [go]'s trip at [now], in [words], with clock
/// times written by [clock] at the journey's own UTC offset; null when idle.
///
/// The title is the bubble's value, worded with its verb first ("44 leaves in 9 min",
/// "44 arrives in 4 min", "Get off in 5 stops · Pine St & 8th Ave"); the text is the
/// next step:
///
/// | State | Title | Text | Chip |
/// |---|---|---|---|
/// | waiting to leave | "Leave in 12 min" | "44 leaves 8:44 AM · Walk 6 min to Alder St & 12th Ave · 15 min to spare", to spare as if leaving now, as transferring has it | "in 12 min", the walk's icon (the bike's when cycling) |
/// | transferring to a ride | "44 leaves in 9 min" | "Walk 6 min to Alder St & 12th Ave · 3 min to spare" | "in 9 min", the vehicle's icon |
/// | transferring, the ride's departure [GoController.left] | "Next 44 leaves in 9 min", "No more departures today", or "44 left at 8:44 AM" when whether more run isn't known | as above, to spare for the next one | "in 9 min" to the next, none without one |
/// | transferring to the destination | "Arrive in 4 min" | "Walk 4 min to Linden Books" | "in 4 min", a flag |
/// | waiting | "44 arrives in 4 min" | "Alder St & 12th Ave · 8:44 AM, 2 min late" | "in 4 min" |
/// | waiting, the ride's departure [GoController.left] | "Next 44 arrives in 9 min", "No more departures today", or "44 left at 8:44 AM" when whether more run isn't known | the next one's line as above, "Alder St & 12th Ave · Left 8:44 AM" with none, or the stop when not known | "in 9 min" to the next, none without one |
/// | riding | "Get off in 5 stops · Pine St & 8th Ave" | "Harbor Point · there in 11 min, 9:00 AM", and expanded "Next: 8th Ave & Birch St, then walk 3 min to the E Line" | "5 stops" |
/// | arrived | "You've arrived" | the destination | none |
///
/// While transferring, both the walk and the vehicle show: the vehicle's time in the
/// title, the walk in the text. While waiting to leave, the time to leave is the
/// title, and the vehicle's time leads the text.
///
/// A departure that left is shown that way and nothing more: no alert, sound or
/// heads-up, on either platform; the notification and the Live Activity just update.
///
/// A [TightConnection] takes the text's place, with what it displaces in the subtext,
/// at the notification's own ordinary priority, never as an alert. The chip says
/// "Next" while an [ApproachAlert] stands, and "Answer" while a [RodePastPrompt] waits
/// on the rider, whose alert is [goAlertsOf]'s.
///
/// While waiting to leave or transferring, on a leg on the streets, it has Directions,
/// which opens turn-by-turn for that leg as Directions on its row in go mode's screen
/// does.
///
/// The chip asks for a Live Update; there's none when arrived, nor when the bubble has
/// no value. The bar ([NoticeProgress]) is the walk's progress while waiting to leave
/// or transferring, and the stops ridden while riding, with each stop a point; none
/// while waiting.
NavigationNotice? goNoticeOf(
  GoController go, {
  required AppLocalizations words,
  required DateTime now,
  required ClockFormat clock,
}) {
  final chain = go.chain;
  if (chain == null || go.state == GoState.idle) return null;
  String time(DateTime at) => _clockAt(chain, at, clock);

  final legs = chain.journey.legs;
  final ride = go.ride;
  final choice = ride == null ? null : chain.rides[ride];
  final route = choice?.route;
  final bubble = go.bubble;
  final minutes = bubble is GoMinutes ? bubble.minutes : null;

  /// The line of the [walk] left, by [mode], to [stop], with the minutes to spare
  /// there before [leaves].
  String streetTo(
    String mode,
    ({int seconds, double? fraction}) walk,
    String stop,
    DateTime? leaves,
  ) {
    final line = words.goNotificationStreet(
      mode,
      _wholeMinutes(walk.seconds),
      stop,
    );
    if (leaves == null) return line;
    final spare = Countdown.at(
      leaves,
      now: now,
      walkSeconds: walk.seconds,
    ).secondsToSpare;
    return spare >= 0
        ? words.goNotificationToSpare(line, spareMinutes(spare))
        : line;
  }

  // Once the departure has left, the next of its line in its place, if there's one.
  final left = go.left;
  final next = choice == null ? null : left?.nextDeparture;

  String? chip;
  IconData? chipGlyph;
  String title;
  String? text;
  String? detail;
  NoticeProgress? progress;
  switch (go.state) {
    case GoState.idle:
      return null;
    case GoState.arrived:
      return NavigationNotice(
        title: words.navigationArrived,
        text: go.destinationName,
        glyph: Icons.flag,
        channel: words.navigationNotificationChannel,
        end: words.goNotificationEnd,
        open: NavigationNotice.openGo,
      );
    case GoState.transferring:
      final street = switch (go.leg) {
        final int leg => legs[leg] as StreetLeg,
        null => null,
      };
      final walk = _streetLeft(go, street, now);
      final mode = street?.mode ?? 'walking';
      if (choice == null) {
        title = minutes == null
            ? go.destinationName
            : minutes <= 0
            ? words.goNotificationArriveNow
            : words.goNotificationArriveIn(minutes);
        text = words.goNotificationStreet(
          mode,
          _wholeMinutes(walk?.seconds ?? 0),
          go.destinationName,
        );
        chipGlyph = Icons.flag;
      } else {
        final name = _routeName(route);
        final stop = choice.ride.boarding.stop.name;
        title = left != null && next == null
            ? (left.nextUnknown
                  ? words.goNotificationRouteLeft(name, time(left.at))
                  : words.goNotificationNoMoreToday)
            : minutes == null
            ? stop
            : left != null
            ? (minutes <= 0
                  ? words.goNotificationNextLeavesNow(name)
                  : words.goNotificationNextLeavesIn(name, minutes))
            : minutes <= 0
            ? words.goNotificationLeavesNow(name)
            : words.goNotificationLeavesIn(name, minutes);
        text = walk == null
            ? stop
            : streetTo(
                mode,
                walk,
                stop,
                left == null ? choice.departureTime : next?.departure,
              );
        chipGlyph = vehicleIcon(
          (route ?? choice.ride.route)?.kind ?? VehicleKind.other,
        );
      }
      if (walk?.fraction case final fraction?) {
        progress = NoticeProgress(
          length: _step,
          progress: (fraction * _step).round().clamp(0, _step),
          color: route?.color,
          tracker: streetIcon(mode),
          endGlyph: chipGlyph,
        );
      }
    case GoState.waitingToLeave:
      final street = switch (go.leg) {
        final int leg => legs[leg] as StreetLeg,
        null => null,
      };
      final walk = _streetLeft(go, street, now);
      final mode = street?.mode ?? 'walking';
      final stop = choice!.ride.boarding.stop.name;
      final leave = bubble is GoLeave ? bubble.minutes : null;
      // Counted up, never 0: the wait ends as the time to leave comes.
      title = leave == null ? stop : words.goNotificationLeaveIn(leave);
      final leaves = choice.departureTime;
      final line = walk == null ? stop : streetTo(mode, walk, stop, leaves);
      text = leaves == null
          ? line
          : words.goNotificationLeavesAt(_routeName(route), time(leaves), line);
      chipGlyph = streetIcon(mode);
      if (walk?.fraction case final fraction?) {
        progress = NoticeProgress(
          length: _step,
          progress: (fraction * _step).round().clamp(0, _step),
          color: route?.color,
          tracker: streetIcon(mode),
          endGlyph: vehicleIcon(
            (route ?? choice.ride.route)?.kind ?? VehicleKind.other,
          ),
        );
      }
    case GoState.waiting:
      final name = _routeName(route);
      title = left != null && next == null
          ? (left.nextUnknown
                ? words.goNotificationRouteLeft(name, time(left.at))
                : words.goNotificationNoMoreToday)
          : minutes == null
          ? choice!.ride.boarding.stop.name
          : left != null
          ? (minutes <= 0
                ? words.goNotificationNextArrivesNow(name)
                : words.goNotificationNextArrivesIn(name, minutes))
          : minutes <= 0
          ? words.goNotificationArrivesNow(name)
          : words.goNotificationArrivesIn(name, minutes);
      text = left == null
          ? _waitingLine(choice!, words, time)
          : left.nextUnknown
          ? choice!.ride.boarding.stop.name
          : next == null
          ? words.goNotificationLeft(
              choice!.ride.boarding.stop.name,
              time(left.at),
            )
          : _departureLine(
              choice!.ride.boarding.stop.name,
              leaves: next.departure,
              realtime: next.realtime,
              delay: next.delaySeconds,
              words: words,
              time: time,
            );
      chipGlyph = vehicleIcon(
        (route ?? choice.ride.route)?.kind ?? VehicleKind.other,
      );
    case GoState.riding:
      final stop = choice!.ride.alighting.stop.name;
      title = switch (bubble) {
        GoStops(:final stops) => words.goNotificationGetOffInStops(stops, stop),
        GoMinutes(:final minutes) when minutes > 0 =>
          words.goNotificationGetOffInMinutes(minutes, stop),
        _ => words.goNotificationGetOffNow(stop),
      };
      final leg =
          choice.legTaken(go.fetched.elementAtOrNull(ride!)) ?? choice.ride;
      // As go mode estimates it, as the top says it.
      final arrival = choice.arrival ?? leg.alighting.arrival;
      text = words.goNotificationRiding(
        choice.headsign ?? _routeName(route),
        math.max(0, Countdown.at(arrival, now: now).minutesUntil),
        time(arrival),
      );
      detail = _nextLine(go, chain, ride, leg, words);
      chipGlyph = vehicleIcon(
        (route ?? choice.ride.route)?.kind ?? VehicleKind.other,
      );
      if (bubble case GoStops(:final stops)) {
        final count = leg.stops.skip(1).where((s) => !s.skipped).length;
        if (count > 0) {
          progress = NoticeProgress(
            length: count * _step,
            progress: (count - stops).clamp(0, count) * _step,
            points: [for (var i = 1; i < count; i++) i * _step],
            color: route?.color,
            tracker: chipGlyph,
            endGlyph: Icons.flag,
          );
        }
      }
  }

  chip = switch (bubble) {
    null => null,
    GoStops(:final stops) => words.goChipStops(stops),
    GoMinutes(:final minutes) || GoLeave(:final minutes) =>
      minutes <= 0 ? words.goChipNow : words.goChipMinutes(minutes),
  };
  final notices = go.notices;
  if (chip != null && notices.any((n) => n is RodePastPrompt)) {
    chip = words.goChipAnswer;
    chipGlyph = Icons.help;
  } else if (chip != null && notices.any((n) => n is ApproachAlert)) {
    chip = words.goChipNext;
  }

  // A notice in the line takes the text's place; what it displaces moves up.
  String? subText;
  final line = _noticeLine(go, words, time);
  if (line != null) {
    subText = text;
    text = line;
  }

  return NavigationNotice(
    title: title,
    text: text,
    channel: words.navigationNotificationChannel,
    end: words.goNotificationEnd,
    subText: subText,
    detail: detail,
    chip: chip,
    chipGlyph: chip == null ? null : chipGlyph,
    badge: route == null || go.state == GoState.transferring && choice == null
        ? null
        : _badge(route),
    progress: chip == null ? null : progress,
    open: NavigationNotice.openGo,
    directions:
        (go.state == GoState.transferring ||
                go.state == GoState.waitingToLeave) &&
            go.leg != null
        ? words.goNotificationDirections
        : null,
  );
}

/// Go mode's state in a few words, for the subtext of turn-by-turn's notification
/// while it shows a transfer: [goNoticeOf]'s title. Null when idle.
String? goSummaryOf(
  GoController go, {
  required AppLocalizations words,
  required DateTime now,
  required ClockFormat clock,
}) => goNoticeOf(go, words: words, now: now, clock: clock)?.title;

/// The status chip go mode asks for while turn-by-turn shows a transfer: its own,
/// with its icon. Null when it asks for none.
(String, IconData?)? goChipOf(
  GoController go, {
  required AppLocalizations words,
  required DateTime now,
  required ClockFormat clock,
}) {
  final notice = goNoticeOf(go, words: words, now: now, clock: clock);
  final chip = notice?.chip;
  return chip == null ? null : (chip, notice!.chipGlyph);
}

/// The alerts go mode has for the rider now, on their own high-priority channel, one
/// for each of these notices showing:
///
/// - [ApproachAlert]: "Get off at Pine St & 8th Ave in 3 min", over "Harbor Point ·
///   the stop after 8th Ave & Fir St", with no actions;
/// - [LeaveAlert]: "Time to leave", over "Walk 6 min to Alder St & 12th Ave for the 44
///   at 8:44 AM", with no actions;
/// - [RodePastPrompt]: "Still on the 44?", with I'm on it and I got off
///   ([GoController.stillOn], [GoController.dismiss]).
///
/// Each has a key of its own ([goAlertKey]), which its actions' answers come back
/// with ([answerGoAlert]).
List<NavigationAlert> goAlertsOf(
  GoController go, {
  required AppLocalizations words,
  required DateTime now,
  required ClockFormat clock,
}) {
  final chain = go.chain;
  if (chain == null || go.state == GoState.idle) return const [];
  final alerts = <NavigationAlert>[];
  for (final notice in go.notices) {
    final key = goAlertKey(notice);
    if (key == null || notice.ride >= chain.rides.length) continue;
    final choice = chain.rides[notice.ride];
    final route = choice.route;
    final name = _routeName(route);
    final badge = route == null ? null : _badge(route);
    switch (notice) {
      case ApproachAlert(:final stop):
        // As go mode estimates the arrival now, not as it did when the alert came.
        final arrival = choice.arrival;
        if (arrival == null) continue;
        final leg =
            choice.legTaken(go.fetched.elementAtOrNull(notice.ride)) ??
            choice.ride;
        final before = leg.stops.reversed
            .skip(1)
            .where((s) => !s.skipped)
            .firstOrNull;
        final headsign = choice.headsign ?? name;
        alerts.add(
          NavigationAlert(
            key: key,
            title: words.goAlertApproach(
              stop.name,
              math.max(1, (arrival.difference(now).inSeconds / 60).round()),
            ),
            text: before == null || leg.stops.length < 3
                ? headsign
                : words.goAlertStopAfter(headsign, before.stop.name),
            badge: badge,
            channel: words.goAlertChannel,
          ),
        );
      case LeaveAlert():
        // The departure as it is now, as the notification has it.
        final leaves = choice.departureTime;
        if (leaves == null) continue;
        final legs = chain.journey.legs;
        final street = legs
            .take(legs.indexOf(choice.ride))
            .whereType<StreetLeg>()
            .firstOrNull;
        final mode = street?.mode ?? 'walking';
        final walk = _streetLeft(go, street, now);
        alerts.add(
          NavigationAlert(
            key: key,
            title: words.goAlertLeave,
            text: words.goAlertLeaveFor(
              mode,
              _wholeMinutes(walk?.seconds ?? 0),
              choice.ride.boarding.stop.name,
              name,
              _clockAt(chain, leaves, clock),
            ),
            badge: badge,
            channel: words.goAlertChannel,
          ),
        );
      case RodePastPrompt(:final stop):
        alerts.add(
          NavigationAlert(
            key: key,
            title: words.goAlertStillOn(name),
            text: words.goAlertPassed(stop.name),
            badge: badge,
            actions: [
              AlertAction(words.goAlertOnIt, GoAnswer.stillOn),
              AlertAction(words.goAlertGotOff, GoAnswer.gotOff),
            ],
            channel: words.goAlertChannel,
          ),
        );
      case _:
        break;
    }
  }
  return alerts;
}

/// What an alert's actions answer, back from the notification ([answerGoAlert]).
abstract final class GoAnswer {
  /// The rider is still on the ride they were asked about: [GoController.stillOn].
  static const stillOn = 'stillOn';

  /// The rider got off: [GoController.dismiss] of the [RodePastPrompt].
  static const gotOff = 'gotOff';
}

/// The key of [notice]'s alert, which tells it from every other notice's; null for a
/// notice with no alert.
String? goAlertKey(GoNotice notice) => switch (notice) {
  ApproachAlert(:final ride) => 'approach:$ride',
  LeaveAlert(:final ride, :final run) =>
    'leave:$ride:${run.tripId}:${run.startDate}',
  RodePastPrompt(:final ride) => 'past:$ride',
  _ => null,
};

/// Answers, with [answer], the notice whose alert has [key], if it's still showing:
/// the rider tapped one of the alert's actions. Whether there was one to answer.
bool answerGoAlert(GoController go, String key, String answer) {
  final notice = go.notices.where((n) => goAlertKey(n) == key).firstOrNull;
  switch ((notice, answer)) {
    case (final RodePastPrompt prompt, GoAnswer.stillOn):
      // The plan from the ride comes in its own time.
      unawaited(go.stillOn(prompt));
    case (final RodePastPrompt prompt, GoAnswer.gotOff):
      go.dismiss(prompt);
    default:
      return false;
  }
  return true;
}

/// [at] as a clock time, written by [clock] at [chain]'s journey's own UTC offset (its
/// first ride's boarding stop's), else the device's.
String _clockAt(ConnectionChain chain, DateTime at, ClockFormat clock) {
  final offset = chain.journey.rides.firstOrNull?.boarding.utcOffset;
  final local = offset == null
      ? at.toLocal()
      : at.toUtc().add(Duration(seconds: offset));
  return clock(local.hour, local.minute);
}

/// What a rider calls [route]: its name, or its kind of vehicle without one.
String _routeName(TransitRoute? route) => switch (route) {
  null => VehicleKind.other.label,
  TransitRoute(name: '') => route.kind.label,
  _ => route.name,
};

NoticeBadge _badge(TransitRoute route) => NoticeBadge(
  _routeName(route),
  color: route.color,
  textColor: readableTextColor(route.color, route.textColor),
);

/// Whole minutes for [seconds] of walking, rounded up, and at least one.
int _wholeMinutes(int seconds) => math.max(1, (seconds / 60).ceil());

/// What's left of [street] for the rider at [go]'s last fix ([streetLeft]): seconds,
/// and how much of it they've done, null where that isn't known. Null with no street
/// leg.
({int seconds, double? fraction})? _streetLeft(
  GoController go,
  StreetLeg? street,
  DateTime now,
) {
  if (street == null) return null;
  final left = streetLeft(street, go.lastFix, now);
  return (seconds: left.seconds, fraction: left.done);
}

/// The waiting line: the stop and when the vehicle leaves it, with how it stands
/// against the timetable where real-time data says.
String _waitingLine(
  RideChoice choice,
  AppLocalizations words,
  String Function(DateTime) time,
) {
  final stop = choice.ride.boarding.stop.name;
  final leaves = choice.departureTime;
  if (leaves == null) return stop;
  return _departureLine(
    stop,
    leaves: leaves,
    realtime: choice.realtime,
    delay: choice.suggested
        ? choice.ride.delaySeconds
        : choice.departure?.delaySeconds,
    words: words,
    time: time,
  );
}

/// [stop] and when a vehicle [leaves] it, with how it stands against the timetable
/// where real-time data says.
String _departureLine(
  String stop, {
  required DateTime leaves,
  required bool realtime,
  required int? delay,
  required AppLocalizations words,
  required String Function(DateTime) time,
}) {
  final line = words.goNotificationAt(stop, time(leaves));
  if (!realtime || delay == null) return line;
  final minutes = (delay / 60).round();
  return minutes > 0
      ? words.goNotificationLate(line, minutes)
      : minutes < 0
      ? words.goNotificationEarly(line, -minutes)
      : words.goNotificationOnTime(line);
}

/// The expanded line while riding [ride] along [leg]: the next stop it reaches, then
/// what comes after getting off. Null when the stops left aren't known.
String? _nextLine(
  GoController go,
  ConnectionChain chain,
  int ride,
  TransitLeg leg,
  AppLocalizations words,
) {
  final left = go.stopsLeft;
  if (left == null) return null;
  final stops = leg.stops.skip(1).where((s) => !s.skipped).toList();
  if (left < 1 || left > stops.length) return null;
  final next = words.goNotificationNextStop(
    stops[stops.length - left].stop.name,
  );
  if (left > 1) return next;
  // The alighting stop is next: what follows it.
  final legs = chain.journey.legs;
  final after = legs.indexOf(chain.rides[ride].ride) + 1;
  final street = legs.skip(after).whereType<StreetLeg>().firstOrNull;
  final nextRide = ride + 1 < chain.rides.length ? chain.rides[ride + 1] : null;
  final String? step;
  if (nextRide != null) {
    final name = _routeName(nextRide.route);
    final walk =
        street != null && legs.indexOf(street) < legs.indexOf(nextRide.ride)
        ? street
        : null;
    step = walk == null
        ? words.goNotificationThenRide(name)
        : words.goNotificationThenStreetToRide(
            walk.mode,
            _wholeMinutes(walk.duration),
            name,
          );
  } else if (street != null) {
    step = words.goNotificationThenStreetTo(
      street.mode,
      _wholeMinutes(street.duration),
      go.destinationName,
    );
  } else {
    step = null;
  }
  return step == null ? next : words.goNotificationThen(next, step);
}

/// The line a notice told under go mode's bar puts in the notification's text: a
/// [TightConnection]. Null without one.
String? _noticeLine(
  GoController go,
  AppLocalizations words,
  String Function(DateTime) time,
) {
  for (final notice in go.notices.reversed) {
    switch (notice) {
      case TightConnection(:final route):
        return words.goNotificationTight(_routeName(route));
      case _:
        break;
    }
  }
  return null;
}

/// What go mode's iOS Live Activity shows for [go]'s trip at [now]: [goNoticeOf]'s
/// words and [goAlertsOf]'s questions, laid out as the activity lays them out, so
/// both platforms say the same and nothing is worded twice. Null when idle.
///
/// | Activity | From |
/// |---|---|
/// | badge | the ride's route, in its colors; the destination's flag on the way there and once arrived |
/// | headsign | where the ride's vehicle is headed |
/// | headline | the notice's title as a sentence ("40 leaves in 5 min"), its text under it; while waiting to leave, a count, "Leave in" 12 min, beside "for the 44 at 8:44 AM · 6 min walk" |
/// | under the bar | the notice's subtext (what a notice in the line displaced), else its expanded line ("Next: A1") |
/// | compact Dynamic Island | the notice's chip ("in 5 min", "3 stops", "Answer"); while waiting to leave, the minutes until it's time ("12 min") |
/// | minimal Dynamic Island | the bubble's number: while waiting to leave, the minutes until it's time |
/// | bar | the notice's progress: the walk done while transferring, to the ride's stop or the destination, the stops ridden while riding; none while waiting |
/// | question | a question's alert ("Still on the 40?"), with its actions as the answers |
/// | attention | while an [ApproachAlert] or a [LeaveAlert] stands |
GoActivityContent? goActivityContentOf(
  GoController go, {
  required AppLocalizations words,
  required DateTime now,
  required ClockFormat clock,
}) {
  final notice = goNoticeOf(go, words: words, now: now, clock: clock);
  final chain = go.chain;
  if (notice == null || chain == null) return null;
  final ride = go.ride;
  final choice = ride == null || go.state == GoState.arrived
      ? null
      : chain.rides[ride];
  final route = choice == null ? null : choice.route ?? choice.ride.route;
  final GoBadge badge;
  if (choice == null) {
    badge = const GoBadge(GoGlyph.destination);
  } else {
    // The name and its colors from the one route: the notice's badge's, else the
    // ride's. The notice's may be a route other than the ride's, and without a color.
    final named = notice.badge ?? (route == null ? null : _badge(route));
    badge = GoBadge(
      _activityGlyph(route?.kind ?? VehicleKind.other),
      name: named?.text ?? _routeName(route),
      color: named?.color,
      textColor: named?.textColor,
    );
  }

  final alerts = goAlertsOf(go, words: words, now: now, clock: clock);
  GoQuestion? question;
  for (final asked in go.notices) {
    final id = answers.goQuestionId(asked);
    final key = goAlertKey(asked);
    if (id == null || key == null) continue;
    final alert = alerts.where((a) => a.key == key).firstOrNull;
    if (alert == null) continue;
    final given = answers.goAnswersTo(asked);
    question = GoQuestion(
      id: id,
      text: alert.title,
      choices: [
        for (var i = 0; i < given.length && i < alert.actions.length; i++)
          (given[i], alert.actions[i].label),
      ],
    );
    break;
  }

  final bubble = go.bubble;
  final minimal = question != null
      ? '?'
      : switch (bubble) {
          GoStops(:final stops) => '$stops',
          GoMinutes(:final minutes) ||
          GoLeave(:final minutes) when minutes > 0 => '$minutes',
          GoMinutes() || GoLeave() => words.goChipNow,
          null => '',
        };

  GoTrack? track;
  final progress = notice.progress;
  if (progress != null && progress.length > 0) {
    final at = (progress.progress / progress.length).clamp(0.0, 1.0);
    if (go.state == GoState.riding) {
      track = GoTrack.line(
        ticks: [for (final p in progress.points) p / progress.length],
        passed: at,
        you: at,
      );
    } else {
      // To the ride's stop, the vehicle leaving there; else to the destination.
      track = GoTrack.walk(
        stop: 1,
        vehicle: choice == null ? null : 1,
        you: at,
      );
    }
  }

  // Waiting to leave, the count to leaving leads, the number prominent.
  final leave = question == null && bubble is GoLeave && bubble.minutes > 0
      ? bubble.minutes
      : null;
  final leaves = choice?.departureTime;
  final GoHeadline headline;
  if (leave != null && choice != null && leaves != null) {
    final legs = chain.journey.legs;
    final street = switch (go.leg) {
      final int leg => legs[leg] as StreetLeg,
      null => null,
    };
    final walk = _streetLeft(go, street, now);
    headline = GoHeadline.count(
      verb: words.goActivityLeaveIn,
      value: '$leave',
      unit: words.goActivityMinutesUnit,
      detail: [
        GoSpan(
          walk == null
              ? words.goActivityLeaveFor(
                  _routeName(route),
                  _clockAt(chain, leaves, clock),
                )
              : words.goActivityLeaveForWalk(
                  _routeName(route),
                  _clockAt(chain, leaves, clock),
                  _wholeMinutes(walk.seconds),
                  street!.mode,
                ),
          tone: GoTone.secondary,
        ),
      ],
    );
  } else {
    headline = GoHeadline.sentence(
      notice.title,
      detail: [
        if (notice.text case final text?) GoSpan(text, tone: GoTone.secondary),
      ],
    );
  }

  final under = notice.subText ?? notice.detail;
  return GoActivityContent(
    badge: badge,
    headsign: choice?.headsign,
    compact: GoSpan(
      leave != null ? words.goActivityMinutes(leave) : notice.chip ?? '',
      tone: question != null ? GoTone.accent : GoTone.plain,
    ),
    minimal: minimal,
    headline: headline,
    track: track,
    trackStart: [if (under != null) GoSpan(under, tone: GoTone.secondary)],
    question: question,
    attention: go.notices.any((n) => n is ApproachAlert || n is LeaveAlert),
  );
}

/// The activity's glyph for a vehicle of [kind].
GoGlyph _activityGlyph(VehicleKind kind) => switch (kind) {
  VehicleKind.bus => GoGlyph.bus,
  VehicleKind.tram => GoGlyph.tram,
  VehicleKind.subway => GoGlyph.subway,
  VehicleKind.rail => GoGlyph.rail,
  VehicleKind.ferry => GoGlyph.ferry,
  VehicleKind.cableway => GoGlyph.cableway,
  VehicleKind.other => GoGlyph.transit,
};
