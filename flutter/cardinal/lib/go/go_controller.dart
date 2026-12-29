import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:routing/routing.dart' show NavLocation;

import '../directions/connections.dart';
import '../directions/departure_legs.dart';
import '../directions/departure_lists.dart';
import '../directions/route_source.dart';
import '../directions/transit_plan.dart';
import '../navigation/location_activity.dart';
import '../navigation/shared_fixes.dart';
import '../store/store.dart' show LngLat;
import '../transit/countdown.dart';
import 'go_answers.dart';
import 'go_signals.dart';
import 'ride_progress.dart';

/// Where a trip stands, as [GoController] follows it.
enum GoState {
  /// No trip.
  idle,

  /// Before the first ride, not yet on the way to its boarding stop: until it's time to
  /// leave ([GoController.leaveAt]), with the street leg to the stop ahead
  /// ([GoController.leg]) and the ride ([GoController.ride]) as while transferring.
  waitingToLeave,

  /// On the streets: to the next ride's boarding stop ([GoController.ride]), or, after
  /// the last ride, to the destination.
  transferring,

  /// At the boarding stop of [GoController.ride], for its vehicle.
  waiting,

  /// On [GoController.ride]'s vehicle.
  riding,

  /// At the destination, until the rider ends the trip or [arrivedTimeout] passes.
  arrived,
}

/// How long after the time a vehicle leaves, real-time if known and otherwise as
/// scheduled, the departure is shown as having left, if the rider hasn't boarded.
///
/// Vehicles leave a little after their times, and a prediction can be a minute out; a
/// full minute rides that out. It's shown, never asked, and never re-times the trip
/// by itself ([DepartureLeft]).
const missGrace = Duration(seconds: 60);

/// How long the trip stays arrived before ending by itself: riders put the phone away
/// on arrival, and the trip home shouldn't start from a stale go mode screen.
const arrivedTimeout = Duration(minutes: 5);

/// How long before the alighting stop the approach alert comes, and the shortest ride,
/// from boarding, that gets one: a rider who just boarded a shorter one is watching.
const approachLead = Duration(minutes: 3);

/// The fixed part of the time to spare the rider is told to leave with for the first
/// ride: see [leaveTime].
const leaveMargin = Duration(minutes: 2);

/// The share of the time from leaving until the first ride's vehicle leaves its stop
/// that the rider is told to leave with to spare, on top of [leaveMargin]: a longer
/// wait leaves more room for the walk to go wrong, and for the vehicle to come early.
/// See [leaveTime].
const leaveShare = 0.15;

/// When to leave for a vehicle leaving its stop at [departure], [walk] away, so that
/// at the stop there's [leaveMargin] plus [leaveShare] of the time from leaving until
/// [departure] to spare: `departure − (walk + leaveMargin) / (1 − leaveShare)`.
///
/// It's the time whose own margin is that, so counting down to it, the count ticks
/// at the clock's speed: it moves only as [departure] does.
DateTime leaveTime(DateTime departure, {required Duration walk}) =>
    departure.subtract(
      Duration(
        microseconds: ((walk + leaveMargin).inMicroseconds / (1 - leaveShare))
            .round(),
      ),
    );

/// How long the approach alert's reason must hold, over two of go mode's estimates at
/// least this far apart, before it comes: a moment's dip in the estimate, as when the
/// ride's progress starts over, doesn't bring it.
const approachConfirm = Duration(seconds: 5);

/// How far either side of the boarding time another departure from the boarding stop
/// may have left to be the vehicle the rider is on.
///
/// Without real-time data a vehicle runs a couple of minutes either side of its time,
/// and boarding is noticed a few seconds after it pulls away.
const lineCorrectionWindow = Duration(minutes: 3);

/// The longest span one stop departures lookup may ask for: the router's limit
/// (`MAX_STOP_DEPARTURES_SECONDS`). Looking further ahead than the ride's departures
/// list, for the next of a line once its departure has left, asks span after span.
const stopDeparturesSpan = Duration(hours: 2);

/// How long after the start of a service day (its date's midnight, at the stop) the
/// day's last departures may leave: timetables write a night's last runs as 24:00 and
/// later, and few run past 4 AM of the next morning on the day before's service.
const serviceDayLength = Duration(hours: 28);

/// How often go mode looks up the live data of the rides still ahead: their
/// departures' legs, with real-time times and vehicles, and the departures between
/// their stops. As often as Trip details shows its times again, and as real-time feeds
/// report.
const refreshEvery = Duration(seconds: 30);

/// How often go mode estimates the trip again between fixes ([TripEstimates]): time
/// passing says a vehicle standing still is later, with no fix to say so, as when the
/// location service rests.
const estimateEvery = Duration(seconds: 5);

/// What the bubble, and the notification and Live Activity like it, show beside the
/// route badge.
@immutable
sealed class GoBubble {
  const GoBubble();
}

/// Whole minutes, rounded down as a countdown has them ([Countdown.minutesUntil]):
/// until the next ride leaves while transferring or waiting, until arrival on the way
/// to the destination, and until the alighting stop while riding when the stops left
/// aren't known. Below zero once that time has passed.
class GoMinutes extends GoBubble {
  const GoMinutes(this.minutes);

  final int minutes;

  @override
  bool operator ==(Object other) =>
      other is GoMinutes && other.minutes == minutes;

  @override
  int get hashCode => minutes.hashCode;

  @override
  String toString() => 'GoMinutes($minutes)';
}

/// While waiting to leave: whole [minutes] until it's time to leave
/// ([GoController.leaveAt]), rounded up, so the count is never 0 before the state
/// ends; and [GoMinutes]' minutes until the first ride leaves, [ride].
class GoLeave extends GoBubble {
  const GoLeave(this.minutes, {required this.ride});

  final int minutes;
  final int ride;

  @override
  bool operator ==(Object other) =>
      other is GoLeave && other.minutes == minutes && other.ride == ride;

  @override
  int get hashCode => Object.hash(minutes, ride);

  @override
  String toString() => 'GoLeave($minutes, ride $ride)';
}

/// Stops left while riding, the alighting stop included ([GoController.stopsLeft]).
class GoStops extends GoBubble {
  const GoStops(this.stops);

  final int stops;

  @override
  bool operator ==(Object other) => other is GoStops && other.stops == stops;

  @override
  int get hashCode => stops.hashCode;

  @override
  String toString() => 'GoStops($stops)';
}

/// A vehicle that left a stop, which the rider may be on.
@immutable
class BoardedLine {
  const BoardedLine({
    required this.tripId,
    required this.startDate,
    required this.departure,
    required this.serves,
    this.route,
    this.headsign,
    this.index,
  });

  /// [departure], the one at [index] of [ride]'s departures, which go to its
  /// alighting stop.
  factory BoardedLine.of(RideDeparture departure, TransitLeg ride, int index) =>
      BoardedLine(
        tripId: departure.tripId,
        startDate: departure.startDate ?? ride.startDate,
        departure: departure.departure,
        serves: true,
        route: departure.route ?? ride.route,
        headsign: departure.suggested
            ? ride.headsign
            : departure.headsign ?? ride.headsign,
        index: index,
      );

  /// [departure], from a lookup of the boarding stop's departures that named the
  /// ride's alighting stop, so it says whether it lets the rider off there.
  factory BoardedLine.fromStop(StopLineDeparture departure) => BoardedLine(
    tripId: departure.tripId,
    startDate: departure.startDate,
    departure: departure.departure,
    serves: departure.arrival != null,
    route: departure.route,
    headsign: departure.headsign,
  );

  /// The run of a trip it is: [tripId] on its service day, [startDate]. Null when the
  /// plan doesn't name the trip.
  final String? tripId;
  final String? startDate;

  /// When it left the stop.
  final DateTime departure;
  final TransitRoute? route;
  final String? headsign;

  /// Whether it lets the rider off at the ride's alighting stop: picking one that
  /// doesn't plans the rest of the trip from it.
  final bool serves;

  /// Its place among the ride's departures, when it's one of them; null otherwise.
  /// The departures of a ride being ridden are never looked up again
  /// ([GoController]'s refresh), so it stays its place for as long as the ride lasts.
  final int? index;

  /// Whether [other] is the same vehicle: the same run of a trip, or, where either
  /// doesn't name its trip, the same route leaving at the same time.
  bool sameRun(BoardedLine other) {
    if (tripId != null && other.tripId != null) {
      return tripId == other.tripId &&
          (startDate == null ||
              other.startDate == null ||
              startDate == other.startDate);
    }
    return route?.id == other.route?.id && departure == other.departure;
  }

  /// [other]'s fact that it goes to the alighting stop, at [index], if this one
  /// doesn't know it.
  BoardedLine _withIndex(int index) => BoardedLine(
    tripId: tripId,
    startDate: startDate,
    departure: departure,
    serves: true,
    route: route,
    headsign: headsign,
    index: index,
  );

  @override
  String toString() =>
      'BoardedLine(${route?.name} $tripId $departure${index == null ? '' : ' #$index'})';
}

/// Something go mode has to tell the rider, until it's dismissed ([GoController.dismiss]).
/// Each is about a ride, by its index among [GoController.chain]'s as it was then.
@immutable
sealed class GoNotice {
  const GoNotice(this.ride);

  final int ride;

  /// Whether it's told in the line under go mode's bar, where it stays until the
  /// state next changes (the kind of state, the ride, or the journey followed), or
  /// it's dismissed: [TripRetimed], [ApproachAlert] and [LeaveAlert]. The others have
  /// rules of their own.
  bool get inLine =>
      this is TripRetimed || this is ApproachAlert || this is LeaveAlert;
}

/// The rider chose to change the trip, and it was re-timed ([GoController.select], or
/// [GoController.correctLine] onto another of the ride's departures): "Trip re-timed ·
/// arrive 9:35 AM · Undo". [GoController.undo] takes the ride back to the departure it
/// took before, [previous].
class TripRetimed extends GoNotice {
  const TripRetimed(super.ride, {required this.previous});

  /// The run the ride took before; null where it took the ride's own, listing none.
  final DepartureRun? previous;
}

/// The alighting stop is coming up: "Get off at Pine St in 3 min".
class ApproachAlert extends GoNotice {
  const ApproachAlert(super.ride, {required this.stop});

  final StopRef stop;
}

/// It's time to leave for the first ride ([GoController.leaveAt]): "Time to leave ·
/// Walk 6 min to Alder St & 12th Ave for the 44 at 8:44 AM". Once per departure, [run],
/// as waiting to leave ends because the time to leave has come: by the clock, or as a
/// departure picked, undone or moved by real-time data has it passed. Never as the
/// rider reaches the stop early or boards.
class LeaveAlert extends GoNotice {
  const LeaveAlert(super.ride, {required this.run});

  /// The departure it's for: its trip and service day, null where the plan doesn't
  /// name them.
  final ({String? tripId, String? startDate}) run;
}

/// The departure the ride ahead takes left, by its time, without the rider aboard
/// ([GoController.left]): the itinerary shows it as "Left 8:44", and the hero, the
/// bubble, the notification and the Live Activity count down to [nextDeparture],
/// "Next 44".
///
/// It isn't a question, nor a notice: it's what the trip says while the clock has
/// passed the departure and the rider hasn't boarded. Nothing is re-timed or planned
/// by it; the rider picks a departure ([GoController.select]), plans again
/// ([GoController.replan]), or boards, which takes the departure boarded.
@immutable
class DepartureLeft {
  const DepartureLeft(
    this.ride, {
    required this.at,
    this.route,
    this.next,
    this.nextDeparture,
    this.nextUnknown = false,
  });

  /// The ride, by its index among [GoController.chain]'s.
  final int ride;

  /// When it left, as the rider last saw it: its real-time departure when the data
  /// had one, and otherwise its scheduled one.
  final DateTime at;

  /// The line that left.
  final TransitRoute? route;

  /// The next departure of the same line from the stop, by its index among the
  /// ride's departures, that hasn't left too; null with none listed.
  final int? next;

  /// The next departure of the same line from the stop that hasn't left too: the one
  /// at [next] if the ride lists one, else the first the device's timetable has later
  /// that service day, which lets the rider off at the ride's alighting stop. Null
  /// with none for the rest of the day: "No more departures today".
  final StopDeparture? nextDeparture;

  /// Whether it isn't known if more of the line leave the stop that service day: the
  /// ride lists none, and the device's timetable couldn't be looked further ahead.
  /// Then only that it left is said ("Left 8:44"), never "No more departures today",
  /// until a look ahead answers. [nextDeparture] is null with it.
  final bool nextUnknown;

  /// Whether a look further ahead found none of the line for the rest of the service
  /// day: "No more departures today".
  bool get noMoreToday => nextDeparture == null && !nextUnknown;

  @override
  bool operator ==(Object other) =>
      other is DepartureLeft &&
      other.ride == ride &&
      other.at == at &&
      other.route?.id == route?.id &&
      other.next == next &&
      other.nextDeparture?.tripId == nextDeparture?.tripId &&
      other.nextDeparture?.departure == nextDeparture?.departure &&
      other.nextUnknown == nextUnknown;

  @override
  int get hashCode => Object.hash(
    ride,
    at,
    route?.id,
    next,
    nextDeparture?.tripId,
    nextDeparture?.departure,
    nextUnknown,
  );

  @override
  String toString() =>
      'DepartureLeft($ride, ${route?.name} $at, next $next '
      '${nextDeparture?.tripId} ${nextDeparture?.departure}'
      '${nextUnknown ? ', next unknown' : ''})';
}

/// Other vehicles left the boarding stop around when the rider boarded: "On the 44?
/// Change". It stays until the rider passes the first stop the vehicle stops at after
/// boarding, as [GoController.stopsLeft] counts them: by then the rider has seen
/// where the vehicle goes, and the card would sit over the rest of the ride. Where the
/// stops of the departure taken aren't known, it stays until the ride ends.
class LineCorrection extends GoNotice {
  const LineCorrection(
    super.ride, {
    required this.assumed,
    required this.candidates,
  });

  /// The departure the trip assumes the rider is on.
  final BoardedLine assumed;

  /// Every vehicle that left the stop around then, [assumed] among them, by departure.
  final List<BoardedLine> candidates;
}

/// Real-time data has the departure the rider is on the way to, on [route], leaving
/// before they can be at its stop: "Tight connection: the 40 may leave before you get
/// there", with a switch to [nextOption], the index among the ride's departures of the
/// one they can still make that arrives first ([GoController.select]); null with none.
/// The trip isn't re-timed: whether they make it is for their fixes to say, by the
/// clock, once they're there ([GoController.left]). Posted once per departure, it's withdrawn when the
/// data has the departure catchable again, when the ride takes another, and when the
/// rider reaches the stop.
class TightConnection extends GoNotice {
  const TightConnection(
    super.ride, {
    required this.departure,
    this.route,
    this.nextOption,
  });

  /// The departure taken.
  final RideDeparture departure;
  final TransitRoute? route;
  final int? nextOption;
}

/// The rider looks to have stayed on past the alighting stop: "Still on the 44?".
/// Nothing changes until they answer: [GoController.stillOn] if they are,
/// [GoController.dismiss] if they got off. It's withdrawn, unanswered, once the
/// fixes say the question is moot: the rider leaves the ride's line, or boards the
/// next ride.
class RodePastPrompt extends GoNotice {
  const RodePastPrompt(super.ride, {required this.stop});

  /// The alighting stop ridden past.
  final StopRef stop;
}

/// Why planning again found nothing to follow.
class GoReplanFailed implements Exception {
  const GoReplanFailed(this.reason);

  final String reason;

  @override
  String toString() => 'GoReplanFailed($reason)';
}

/// Plans the trip again for [GoController], so tests can fake it.
abstract class GoPlanner {
  /// A journey to [to] from [from], where the rider is, leaving now, getting to and
  /// from stops by [access]; null if there's none.
  Future<Journey?> fromHere({
    required LngLat from,
    required LngLat to,
    required TransitAccess access,
  });

  /// A journey to [to] for the rider aboard [from], getting off and on to the
  /// destination by [access], whose first leg is the rest of that ride; null if
  /// there's none.
  Future<Journey?> fromRide({
    required RideOrigin from,
    required LngLat to,
    required TransitAccess access,
  });
}

/// Go mode: follows a transit trip as the rider takes it, from fixes, the clock and
/// real-time data. It holds the journey as Trip details does, as a [ConnectionChain],
/// made without the time so the clock never misses a departure (only the rules below
/// do), whose choosing and re-timing of departures it uses for every change to the
/// trip; and the rides' live data as Trip details looks it up, with [DepartureLegs] and
/// [DepartureLists] (see *Live data*). It plans the trip again only on the events
/// below, never on a timer.
///
/// It depends on no widgets, so go mode's screen, the bubble, the notification, the
/// Live Activity and later a car's screen all show the same trip; they listen to it,
/// as a [ChangeNotifier].
///
/// ## States
///
/// | State | Bubble shows | Leaves to | When |
/// |---|---|---|---|
/// | [GoState.idle] | — | waitingToLeave | [start], the journey's first leg one on the streets to the first ride, the rider away from its boarding stop, or where they are not known, before [leaveAt] |
/// | | | transferring | [start] otherwise, the rider away from the first ride's boarding stop, or where they are not known |
/// | | | waiting | [start], the rider at the first ride's boarding stop |
/// | | | riding | [start] with the ride boarded, from the boarding dialog |
/// | [GoState.waitingToLeave] | min until [leaveAt], and min until the first ride leaves ([GoLeave]) | transferring | the clock reaches [leaveAt], however the rider moves: a [LeaveAlert], once per departure, unless the vehicle has left already. Also when real-time data or a journey planned again put [leaveAt] at now or before, with the alert; with none when the rider's [select] or [undo] does |
/// | | | waiting | the rider reaches the first ride's boarding stop ([atStop]): no alert |
/// | [GoState.transferring] | min until the next ride leaves; for the last leg, min to arrival | waiting | the rider reaches the next ride's boarding stop ([atStop]) |
/// | | | arrived | after the last ride, the rider reaches the destination ([atStopRadius]) |
/// | [GoState.waiting] | min until the vehicle comes; once it has left ([left]), min until the next of its line | riding | the rider is on the ride's line ([offLineDistance]), more than [boardedDistance] past the boarding stop along it, at any speed; the departure boarded is taken ([_pickBoarded]) |
/// | transferring to a ride, waitingToLeave, or [GoState.waiting] | (as that state) | riding | [onBoard]: the rider says they're on board; the departure boarded is taken ([_pickBoarded]) |
/// | [GoState.riding] | stops left | transferring | the rider is taken to have got off: on the line, within [gotOffDistance] of the alighting stop along it, or past it; then on to waiting at once if that's the next boarding stop. The ride's line is watched from then on (see below) |
/// | | | arrived | as for transferring, at the last ride's alighting stop, where the journey ends |
/// | | | transferring or arrived | on a ride the rider said they're still on past its stop ([stillOn]): they leave its line, and so got off after all; the journey goes on as it was, unwatched |
/// | | | transferring, waiting or arrived | [gotOff]: the rider says they got off, at the alighting stop, as the fixes would have it; its line isn't watched |
/// | transferring, waiting or arrived | (as that state) | riding | [stillOn], answering a [RodePastPrompt]: riding that ride again, without its got-off rule, while the rest is planned from it |
/// | [GoState.arrived] | — | idle | [end], or [arrivedTimeout] after arriving |
/// | any | — | idle | [end] |
///
/// Waiting to leave is only ever before the first ride, entered from [start] alone: a
/// journey planned again ([replan]) while waiting to leave waits to leave too, if its
/// time to leave is ahead, but it's never entered from transferring or any later state.
///
/// Events change the trip without changing the kind of state:
///
/// | In | Event | Then |
/// |---|---|---|
/// | transferring to a ride (or waiting to leave), or waiting | the clock passes [missGrace] after the ride's departure (real-time if known), the rider not aboard, and the departure's own vehicle not reported, within [vehicleFresh], at the boarding stop ([atStopRadius]) or before it along the line, as one held at the stop is | the departure has [left]: shown, never asked, and nothing re-timed or planned until the rider picks a departure ([select]), plans again ([replan]) or boards. No fix is needed, and how far the rider is from the stop doesn't matter |
/// | riding, boarding noticed (not from the dialog) | other vehicles left the boarding stop within [lineCorrectionWindow] of boarding | a [LineCorrection], until the rider passes the first stop after boarding (by progress along the line, else the vehicle's position, else the timetable, as [stopsLeft] counts), or gets off; the vehicles are [boardedLines] for as long as the ride lasts |
/// | riding, boarded any way but on a journey planned from the ride | other vehicles left the boarding stop within [lineCorrectionWindow] of boarding | no card unless boarding was noticed (above), but the vehicles are [boardedLines], and Change line offers them from the ride's row ([lineChoices]) for as long as the ride lasts |
/// | riding | [correctLine] | the ride on that departure, if it's one of the ride's and the trip can take it, with a [TripRetimed]; otherwise ([BoardedLine.serves] or not) planned again from that ride ([GoPlanner.fromRide], from the next stop its vehicle reaches), riding the new journey's first leg, the rest of that ride |
/// | any but idle | [select] | the ride on that departure, what follows re-timed, with a [TripRetimed] in place of any showing |
/// | a [TripRetimed] showing | [undo] | the ride back on the departure it took before, what follows re-timed, if the rider can still make it; the notice gone either way |
/// | any | the state changes: its kind, the ride, or the journey followed | the notices told in the line under the bar ([GoNotice.inLine]) withdrawn |
/// | any but idle | [replan] | planned again from here ([GoPlanner.fromHere]), and started on the new journey as [start] starts |
/// | the ride before watched | the rider is on its trip's line past the alighting stop ([_onLine]), more than [missedStopDistance] past it, faster than [walkingSpeed], for [boardedFixes] fixes | a [RodePastPrompt], once per ride; nothing else changes, the arrived timer included, until it's answered |
/// | a [RodePastPrompt] showing | [stillOn] | riding that ride again (see the states), planned again from it ([GoPlanner.fromRide]), riding the new journey's first ride once it comes; if that fails, [replanError] says why, and the rider stays on the ride until they leave its line. A plan asked for before, still coming, is dropped when it comes: the rider saying they're aboard wins |
/// | a [RodePastPrompt] showing | [dismiss]: the rider got off | the watch ends; that ride isn't asked about again |
/// | the ride before watched | the rider leaves its line ([offLineDistance]), or boards the next ride | the watch ends, and a [RodePastPrompt] still showing is withdrawn |
/// | riding | [approachLead] before the alighting stop, on a ride that had that long left at boarding | an [ApproachAlert], once per ride |
/// | transferring to a ride, or waiting to leave | departures looked up have its departure leaving before the rider can be at its stop (the ride before's arrival and the transfer) | nothing re-timed: a [TightConnection], once per departure, with the next option the rider can make, which [select] takes |
/// | a [TightConnection] showing | the data has the departure catchable again, the ride takes another ([select]), or the rider reaches the stop (waiting) | the notice withdrawn; from there the clock says whether it [left] |
///
/// Nothing about getting on or off is assumed without a fix fresh and accurate enough
/// ([usable]): vehicles run where there is no GPS, so the trip holds as it is when
/// fixes stop. That a departure [left] is the clock's alone, and changes nothing.
///
/// A journey planned again may start with a ride, the rest of the one the rider is on
/// ([GoPlanner.fromRide]): it has no walk to it, nor departures to choose from, and is
/// followed riding it from the first.
///
/// ## Live data
///
/// | In | When | Then |
/// |---|---|---|
/// | any but idle or arrived | every [refreshEvery] | the legs of the departures taken of the rides not yet finished, the one ridden among them, looked up again, the plan's own too ([DepartureLegs]); and the departures between the stops of each ride still to board ([DepartureLists]). Nothing is planned |
/// | not held | a leg looked up arrives | it's the departure's leg ([fetched]): its stops and their times, its line and its vehicle, for the itinerary, [stopsLeft], the vehicle that says the departure hasn't [left], and the approach alert and bubble while riding it |
/// | not held | a ride's departures looked up arrive, for a ride still to board | its departures are those ([ConnectionChain.relist]), the chain given no time, so the clock misses none. The departures of the rides taken and of the one walked to or waited for are held ([ConnectionChain.holding]): each stays while it runs, even if the data has it leaving before the rider can be there (a [TightConnection]). The rides after keep theirs while they can be made, and are re-timed as a choice re-times them otherwise. Only the clock says a departure [left], and only the rider or boarding moves the ride off it |
/// | held ([hold]) | a leg or departures arrive, or a journey planned again | pending, the newest kept |
/// | held, something pending | the last hold released | the journey planned again followed, if one came and still applies; then the legs and departures taken, as above |
///
/// The departures of the ride being ridden aren't looked up again: the rider is on one
/// of them, and the [LineCorrection] picks from them as they were at boarding. Its
/// leg's newer times are the arrival go mode tells the rider; the connections after it
/// are judged from its arrival as last listed.
///
/// Only data that would change the itinerary's rows is held. What fixes and the clock
/// do to the trip (getting on and off, a departure that left, notices) never is.
///
/// ## Fixes
///
/// Go mode and turn-by-turn both need [SharedFixes] during a transfer. Go mode
/// holds its own subscription with the screen off ([SharedFixes.background])
/// until End or arrival and the end of any missed-stop check. Each state
/// requests the appropriate [activity].
///
/// | State | Activity |
/// |---|---|
/// | [GoState.waitingToLeave], [GoState.transferring] | the street leg's mode ([leg]): [LocationActivity.cycling] on a bicycle, [LocationActivity.walking] on foot or by wheelchair, or with no street leg |
/// | [GoState.waiting], [GoState.riding] | [LocationActivity.transit] |
/// | [GoState.arrived] | only while checking for a missed stop, as for the journey's last leg |
///
/// When the state changes the activity, the fixes are taken again for the new one, as
/// the change is made: nothing the trip holds is lost or done twice, and no fix is
/// passed on twice, since [SharedFixes] passes each on as it comes.
class GoController extends ChangeNotifier implements GoQuestions {
  /// Takes fixes from [location], plans again with [planner], and looks up the rides'
  /// live data, the boarding stop's departures and a ride's trip on past its stop
  /// from [source].
  GoController({
    required this._location,
    required this._planner,
    required TransitSource source,
    this._clock = DateTime.now,
  }) : _source = source,
       _legs = DepartureLegs(source, own: true),
       _lists = DepartureLists(source) {
    _legs.addListener(_lookedUp);
    _lists.addListener(_lookedUp);
  }

  final SharedFixes _location;

  /// The app's fixes, which go mode takes from Go until the trip ends: Trip details
  /// takes them too, in the foreground only, to notice boarding before Go (the
  /// auto-start).
  SharedFixes get fixes => _location;

  /// Whether the rider backed out of the boarding dialog this session: it isn't shown
  /// again, for any journey, until the app starts again. Held in memory only.
  bool autoStartDeclined = false;

  final GoPlanner _planner;
  final TransitSource _source;
  final DateTime Function() _clock;

  /// The legs of the departures taken, the plan's own too, looked up again on each
  /// refresh.
  final DepartureLegs _legs;

  /// The departures between each ride's stops, looked up on each refresh.
  final DepartureLists _lists;

  GoState get state => _state;
  GoState _state = GoState.idle;

  /// The journey followed, with the departure taken of each ride; null when idle.
  ConnectionChain? get chain => _chain;
  ConnectionChain? _chain;

  /// The ride, by its index in [ConnectionChain.rides]: the one waited for or ridden,
  /// or while transferring the one being walked to; null on the way to the
  /// destination, and when idle or arrived.
  int? get ride => _ride;
  int? _ride;

  /// The leg the rider is on, by its index in [Journey.legs]: while transferring, the
  /// walk or bike ride to the next ride's stop or the destination (null when the
  /// journey has none there, as when it starts at a stop); while waiting or riding,
  /// [ride]'s leg. Null when idle or arrived.
  int? get leg => _leg;
  int? _leg;

  /// Where the trip ends.
  LngLat? get destination => _destination;
  LngLat? _destination;

  /// What the trip's ends are called, as [start] was given them.
  String get startName => _startName;
  String _startName = '';
  String get destinationName => _destinationName;
  String _destinationName = '';

  /// When the trip was started; null when idle.
  DateTime? get startedAt => _startedAt;
  DateTime? _startedAt;

  /// When the rider arrived, while arrived; the trip ends by itself [arrivedTimeout]
  /// after.
  DateTime? get arrivedAt => _arrivedAt;
  DateTime? _arrivedAt;

  /// Whether the trip follows [journey], one of a plan's: the same rides, as
  /// [JourneyIdentity] tells them, whatever departures go mode has taken of them.
  bool follows(Journey journey) {
    final chain = _chain;
    return chain != null &&
        JourneyIdentity.of(chain.journey) == JourneyIdentity.of(journey);
  }

  /// How the rider gets to and from stops, as the journey was planned: walking,
  /// cycling or by wheelchair. Null when idle.
  TransitAccess? get access => _access;
  TransitAccess? _access;

  /// The legs looked up of the departures taken, by ride (its index in
  /// [ConnectionChain.rides]), as taken into the trip: what [RideChoice.legTaken] is
  /// given, as Trip details gives it its fetched legs. Null for a ride none was looked
  /// up for, and one that's another departure's than the one now taken, which
  /// [RideChoice.legTaken] tells.
  List<TransitLeg?> get fetched => List.unmodifiable(_fetched);
  var _fetched = <TransitLeg?>[];

  /// Which refresh the live data is of, for [_legs] and [_lists] to tell one from the
  /// last: each refresh, and each journey followed, moves it on.
  int _refreshes = 0;
  Timer? _refresher;

  /// How many of [_lists]' the trip has taken ([DepartureLists.revision]).
  int _listsTaken = 0;

  /// How many [hold]s are outstanding.
  int _holds = 0;

  /// Whether legs or departures looked up came while held.
  bool _lookupsPending = false;

  /// A journey planned again that came while held, with what it was asked from.
  _Replanned? _pendingJourney;

  /// The trip ridden on past the alighting stop of the ride being ridden, or last
  /// ridden: looked up once as it's boarded, for watching whether the rider stayed on.
  ({int ride, String tripId, String startDate, TransitLeg leg})? _onward;

  /// What was last asked for [_onward], so it's asked once for a ride's departure.
  RideQuery? _onwardAsked;

  /// What fixes are taken for, as the state needs ([GoController]'s table); null when
  /// idle.
  LocationActivity? get activity => _activity;
  LocationActivity? _activity;

  /// The latest fix, however poor or old.
  NavLocation? get lastFix => _lastFix;
  NavLocation? _lastFix;

  /// How far along the ride being ridden the rider is, from their fixes
  /// ([RideProgress]), and the ride and line it's for ([_progressKey]).
  RideProgress? _progress;
  Object? _progressKey;

  /// When the rider got off each ride of the journey followed, by its index: the
  /// actual arrival the estimates start from ([_estimate]).
  final _gotOffAt = <int, DateTime>{};

  /// Re-estimates the trip between fixes ([estimateEvery]), as time passes with the
  /// rider standing still.
  Timer? _estimator;

  /// When the approach alert's reason was first seen holding, until it comes or
  /// stops holding ([_checkApproach]).
  DateTime? _approachSince;

  /// When the rider boarded each ride of the journey followed, by its index.
  final _boardedAt = <int, DateTime>{};

  /// When the rider boarded [ride], by its index, if go mode saw it: as boarding was
  /// noticed or said, not as the departure was listed.
  DateTime? boardedAt(int ride) => _boardedAt[ride];

  /// [lastFix] if go mode's rules can read it now: [usable] by the controller's
  /// clock. Null otherwise, as underground once fixes have stopped.
  NavLocation? get usableFix {
    final fix = _lastFix;
    return fix != null && usable(fix, _clock()) ? fix : null;
  }

  /// What there is to tell the rider, oldest first.
  @override
  List<GoNotice> get notices => List.unmodifiable(_notices);
  final _notices = <GoNotice>[];

  /// Whether the trip is being planned again, or a journey planned again waits for
  /// the last [hold] to be released.
  bool get replanning => _replanning;
  bool _replanning = false;

  /// Counts the plans asked for, so one superseded is dropped when it comes.
  int _replans = 0;

  /// Why planning again last failed, until it next succeeds: what the planner threw,
  /// or a [GoReplanFailed].
  Object? get replanError => _replanError;
  Object? _replanError;

  /// Every vehicle that left [ride]'s boarding stop around when the rider boarded it,
  /// the one assumed among them, by departure, for changing the line; empty when not
  /// riding, and on a ride a journey planned from it starts with.
  List<BoardedLine> get boardedLines => List.unmodifiable(_boardedLines);
  var _boardedLines = <BoardedLine>[];

  /// What Change line offers for the ride being ridden, for the whole of it, from its
  /// row on go mode's screen as from the card: the card while it shows ("On the 44?
  /// Change"), else [boardedLines] with the departure assumed now. Null when not
  /// riding, or when no other vehicle left the stop then. [correctLine] takes the
  /// one picked.
  LineCorrection? get lineChoices {
    final chain = _chain;
    final ride = _ride;
    if (_state != GoState.riding || chain == null || ride == null) return null;
    final card = _notices.whereType<LineCorrection>().firstOrNull;
    if (card != null) return card;
    final assumed = _assumed(chain.rides[ride]);
    if (!_boardedLines.any((l) => !l.sameRun(assumed))) return null;
    return LineCorrection(
      ride,
      assumed: assumed,
      candidates: List.unmodifiable(_boardedLines),
    );
  }

  /// Which trip this is: each [start] and [end] moves it on, so that work for an
  /// earlier one that finishes late is dropped.
  int _trip = 0;

  /// Which journey this is, of the trip: each the trip follows anew, as when it's
  /// planned again, moves it on.
  int _journeys = 0;
  StreamSubscription<NavLocation>? _fixes;

  /// When a fix last put the rider at the boarding stop while waiting: the moment
  /// they boarded, once they're past it along the line.
  DateTime? _atStopAt;

  /// The ride the rider was last taken to have got off, by index, whose line is
  /// watched in case they stayed on; null when none is.
  int? _watching;

  /// The rides the rider has been asked about riding on past, by index, so none is
  /// asked about twice.
  final _prompted = <int>{};

  /// Fixes in a row on [_watching]'s line well past its alighting stop, faster than
  /// walking.
  int _past = 0;

  /// Whether the ride being ridden is one the rider was taken to have got off, and
  /// rode on past the stop: it has no stop left to get off at, and is ridden only
  /// until the rest of the trip is planned from it, or the rider leaves its line.
  bool _carriedPast = false;

  /// Whether the ride being ridden gets an approach alert: it had [approachLead] or
  /// more left at boarding.
  bool _approachDue = false;

  /// The rides that have had their approach alert, by index.
  final _approached = <int>{};

  /// The departures a [LeaveAlert] has been posted for, by ride and run, so none is
  /// posted twice in the trip.
  final _leavePosted = <({int ride, String? tripId, String? startDate})>{};

  /// Ends waiting to leave at [leaveAt], [_leaveTimerAt], to the moment.
  Timer? _leaveTimer;
  DateTime? _leaveTimerAt;

  /// Whether the rider just picked the first ride's departure ([select], [undo]): a
  /// time to leave that choice puts in the past ends waiting to leave with no alert,
  /// as the rider is looking at the trip.
  bool _leaveChosen = false;
  Timer? _arrived;

  /// When the card asking about the line should be looked at again, by the
  /// timetable: as the first stop after boarding is due.
  Timer? _correctionCheck;

  /// Starts following [chain], to [destination], with the departures chosen in Trip
  /// details, getting to and from stops by [access] as it was planned. [at] is where
  /// the rider is, if known; [boarded] is the ride they're on, from the boarding
  /// dialog, on the departure [chain] takes, which they boarded at [boardedAt] (by
  /// default now). [startName] and [destinationName] are what the trip's ends are
  /// called.
  ///
  /// The chain is followed without the time ([ConnectionChain.untimed]), whatever it
  /// was made with: only go mode's rules miss a departure.
  ///
  /// Only from idle: [end] the trip under way first.
  void start(
    ConnectionChain chain, {
    required LngLat destination,
    required TransitAccess access,
    NavLocation? at,
    int? boarded,
    DateTime? boardedAt,
    String startName = 'Start',
    String destinationName = 'Destination',
  }) {
    if (_state != GoState.idle) {
      throw StateError('a trip is under way ($_state)');
    }
    _trip++;
    _destination = destination;
    _startName = startName;
    _destinationName = destinationName;
    _access = access;
    _lastFix = at;
    _startedAt = _clock();
    _follow(chain.untimed, boarded: boarded, boardedAt: boardedAt);
    _waitToLeave();
    _refresher = Timer.periodic(refreshEvery, (_) => _refresh());
    _estimator = Timer.periodic(estimateEvery, (_) {
      // Through the controller's own notifyListeners, so what follows from the
      // estimates (tight connections, the rides held) is told from them too.
      if (_reestimate()) notifyListeners();
    });
    notifyListeners();
  }

  /// Keeps what would change the itinerary's rows pending until the function returned
  /// is called, as a screen showing the trip does while a finger is down: legs and
  /// departures looked up, and a journey planned again. Calling it again does nothing.
  /// Once every hold is released, the newest of what came meanwhile is taken.
  ///
  /// What fixes and the clock do to the trip isn't held (see *Live data*).
  VoidCallback hold() {
    _holds++;
    var held = true;
    return () {
      if (!held) return;
      held = false;
      if (--_holds > 0 || _state == GoState.idle) return;
      final journey = _pendingJourney;
      _pendingJourney = null;
      if (journey == null && !_lookupsPending) return;
      if (journey != null) _takeJourney(journey);
      if (_lookupsPending) _takeLookups();
      notifyListeners();
    };
  }

  /// Ends the trip, from any state, and stops the fixes.
  Future<void> end() async {
    if (_state == GoState.idle) return;
    final stopping = _stop();
    notifyListeners();
    await stopping;
  }

  /// Takes [departure] of the ride at [ride], re-timing what follows, as Trip details
  /// does; nothing changes if the rider can't make it.
  ///
  /// The rider is told with a [TripRetimed], which [undo] takes back; it takes the
  /// place of one already showing.
  void select(int ride, int departure) {
    final chain = _chain;
    if (chain == null) return;
    final selected = chain.select(ride, departure);
    if (identical(selected, chain)) return;
    _chose(ride, chain, selected);
    _leaveChosen = true;
    notifyListeners();
  }

  /// Takes [selected], [chain] with the rider's choice for [ride], telling them with a
  /// [TripRetimed].
  void _chose(int ride, ConnectionChain chain, ConnectionChain selected) {
    final before = chain.rides[ride];
    final departure = before.departure;
    _retimed(selected);
    _notices
      ..removeWhere((n) => n is TripRetimed)
      ..add(
        TripRetimed(
          ride,
          previous: departure == null
              ? null
              : (
                  tripId: departure.tripId,
                  startDate: departure.startDate ?? before.ride.startDate,
                ),
        ),
      );
  }

  /// Takes back the re-timing [notice] told of: its ride takes the departure it took
  /// before again, what follows re-timed, if the rider can still make it. The notice
  /// goes either way.
  void undo(TripRetimed notice) {
    if (!_notices.remove(notice)) return;
    final chain = _chain;
    final previous = notice.previous;
    if (chain != null && previous != null && notice.ride < chain.rides.length) {
      final choice = chain.rides[notice.ride];
      final index = choice.departures.indexWhere(
        (d) =>
            d.tripId == previous.tripId &&
            (d.startDate ?? choice.ride.startDate) == previous.startDate,
      );
      if (index >= 0) {
        final selected = chain.select(notice.ride, index);
        if (!identical(selected, chain)) _retimed(selected);
      }
    }
    _leaveChosen = true;
    notifyListeners();
  }

  /// The rider says they're on the vehicle of the ride they're waiting for, or on the
  /// way to: they're riding it, on the departure boarded now ([_pickBoarded]). For
  /// where fixes can't tell, as underground. Nothing changes in another state.
  void onBoard() {
    final ride = _ride;
    if (ride == null ||
        (_state != GoState.waiting &&
            _state != GoState.transferring &&
            _state != GoState.waitingToLeave)) {
      return;
    }
    _board(ride, noticed: false, at: _clock(), pick: true);
    notifyListeners();
  }

  /// The rider says they got off the ride they're on: they're off at its alighting
  /// stop, on to what follows, as when fixes take them to have got off there; its line
  /// isn't watched, as they've said. Nothing changes in another state.
  void gotOff() {
    if (_state != GoState.riding || _ride == null) return;
    _gotOff(watch: false);
    notifyListeners();
  }

  /// Plans the trip again from where the rider is, and follows the new journey as
  /// [start] would.
  Future<void> replan() => _replan(null);

  /// Says the rider is on [line], one of [boardedLines] (or another vehicle that left
  /// the boarding stop then), rather than the departure assumed.
  Future<void> correctLine(BoardedLine line) async {
    final chain = _chain;
    final ride = _ride;
    if (_state != GoState.riding || chain == null || ride == null) return;
    _notices.removeWhere((n) => n is LineCorrection);
    _correctionCheck?.cancel();
    final assumed = _assumed(chain.rides[ride]);
    if (assumed.sameRun(line)) {
      notifyListeners();
      return;
    }
    final index = line.index;
    if (index != null) {
      // Taken whatever the rides before say: the rider is on it.
      final selected = chain.board(ride, index);
      if (!identical(selected, chain)) {
        _chose(ride, chain, selected);
        notifyListeners();
        return;
      }
    }
    // It doesn't go to the alighting stop: the rest of the trip is planned from that
    // ride.
    notifyListeners();
    await _replan(line);
  }

  /// Takes [notice] away, once the rider has seen it.
  /// For a [RodePastPrompt], that's the rider saying they got off: the ride's line is
  /// no longer watched.
  @override
  void dismiss(GoNotice notice) {
    if (!_notices.remove(notice)) return;
    if (notice is LineCorrection) _correctionCheck?.cancel();
    if (notice is RodePastPrompt) _unwatch();
    notifyListeners();
  }

  /// Answers [prompt]: the rider is still on its ride. They're riding it again, and
  /// the rest of the trip is planned from it ([GoPlanner.fromRide]); if that fails,
  /// they stay on it, with [replanError] saying why.
  @override
  Future<void> stillOn(RodePastPrompt prompt) async {
    if (!_notices.remove(prompt)) return;
    final chain = _chain!;
    final ride = prompt.ride;
    final choice = chain.rides[ride];
    _unwatch();
    _arrived?.cancel();
    _arrived = null;
    _reset();
    _state = GoState.riding;
    _ride = ride;
    _leg = chain.journey.legs.indexOf(choice.ride);
    _carriedPast = true;
    notifyListeners();
    await _replan(_assumed(choice), supersede: true);
  }

  /// Stops left on [ride] while riding, the alighting stop included, as the ride bar
  /// has them ([rideTimeline]). Null when not riding, or when the stops of the
  /// departure taken aren't known.
  int? get stopsLeft {
    final timeline = rideTimeline;
    return timeline == null ? null : timeline.ticks.length - timeline.passed;
  }

  /// The ride being ridden's stops on go mode's ride bar, and the rider among them
  /// ([rideTimelineOf]): by distance along its line, from the rider's
  /// progress as their fixes have it ([RideProgress]), and without a fresh one, the
  /// vehicle's real-time position; else by the timetable. Null when not riding, or
  /// when the stops of the departure taken aren't known.
  RideTimeline? get rideTimeline {
    final chain = _chain;
    final ride = _ride;
    if (_state != GoState.riding || chain == null || ride == null) return null;
    final leg = _legRidden(ride);
    if (leg == null) return null;
    final now = _clock();
    return rideTimelineOf(
      leg,
      along: _alongRidden(ride, leg, now),
      now: now,
      shift: _shift(ride),
    );
  }

  /// How far along [leg]'s line the rider on [ride] is, in meters: as their fixes have
  /// it ([RideProgress]), and without a fresh one, as the vehicle's real-time
  /// position does. Null when neither says, or where [leg]'s stops are isn't known.
  double? _alongRidden(int ride, TransitLeg leg, DateTime now) {
    if (stopsAlong(leg) == null) return null;
    final along = _progressOf(ride, leg)?.alongAt(now);
    if (along != null) return along;
    // The stand-in's vehicle runs another departure.
    final taken = _legTaken(ride);
    final vehicle = taken?.vehicle;
    final point = vehicle?.point;
    final seen = vehicle?.timestamp;
    if (point != null &&
        seen != null &&
        now.difference(seen) <= vehicleFresh &&
        (vehicle!.tripId == null || vehicle.tripId == taken!.tripId)) {
      return progressAlong(leg.shape, point.lat, point.lng)?.along;
    }
    return null;
  }

  /// The leg of the departure [ride] takes, as [RideChoice.legTaken] has it from the
  /// legs looked up ([fetched]); null when it isn't known.
  TransitLeg? _legTaken(int ride) =>
      _chain!.rides[ride].legTaken(_fetched.elementAtOrNull(ride));

  /// The leg whose stops [ride] is ridden along: the departure taken's, or the ride's
  /// own standing in for it ([_standIn]); null when neither is known.
  TransitLeg? _legRidden(int ride) =>
      _legTaken(ride) ?? _standIn(_chain!.rides[ride]);

  /// What [_progress] is for: [ride], and [leg]'s run (its trip and service day) and
  /// line ([TransitLeg.shapeIdentity]). The leg looked up again, as every refresh
  /// does, is the same; another run's, or a line change's, isn't.
  static Object _progressKeyOf(int ride, TransitLeg leg) =>
      (ride, leg.tripId, leg.startDate, leg.shapeIdentity);

  /// [_progress] if it's for [ride] along [leg]; else null.
  RideProgress? _progressOf(int ride, TransitLeg leg) =>
      _progressKey == _progressKeyOf(ride, leg) ? _progress : null;

  /// Gives [fix] to the [RideProgress] of the ride being ridden, starting one for a
  /// new ride or line. What it makes of a fix it doesn't take is logged, for reading a
  /// trip back.
  void _trackProgress(NavLocation fix) {
    final ride = _ride;
    if (ride == null) return;
    final leg = _legRidden(ride);
    if (leg == null || leg.shape.length < 2) return;
    final key = _progressKeyOf(ride, leg);
    if (key != _progressKey) {
      final kind = _chain!.rides[ride].route?.kind;
      _progress = RideProgress(
        leg.shape,
        topSpeed: topSpeedOf(
          rail:
              kind == VehicleKind.tram ||
              kind == VehicleKind.subway ||
              kind == VehicleKind.rail,
        ),
      );
      _progressKey = key;
    }
    final progress = _progress!;
    final decision = progress.update(
      fix.lat,
      fix.lng,
      accuracy: fix.horizontalAccuracy,
      at: fixTime(fix),
    );
    if (decision != ProgressDecision.accepted) {
      debugPrint(
        'go: progress: ${decision.name} ±${fix.horizontalAccuracy.round()} m, '
        'along ${progress.along?.round()} m',
      );
    }
  }

  /// How much later than [_legRidden]'s times [ride]'s departure runs: nothing for
  /// its own leg, and for a stand-in, as much as the departure taken leaves after it.
  Duration _shift(int ride) {
    final choice = _chain!.rides[ride];
    final leaves = choice.departureTime;
    return _legTaken(ride) != null || leaves == null
        ? Duration.zero
        : leaves.difference(choice.ride.departure);
  }

  /// When [ride]'s vehicle reaches the alighting stop, as go mode estimates it now
  /// ([_estimate]).
  DateTime? _arrival(int ride) =>
      _chain!.estimating(_estimate()).rides[ride].arrival;

  /// The chain judged from go mode's estimates as they are now ([_estimate]), then the
  /// approach alert checked against them ([_checkApproach]). Whether either changed
  /// anything.
  bool _reestimate() {
    final chain = _chain;
    if (chain == null || _state == GoState.idle) return false;
    _chain = chain.estimating(_estimate());
    final alerted = _checkApproach();
    return alerted || !identical(chain, _chain);
  }

  /// Go mode's estimates of the trip now: see [TripEstimates]. Each is of a ride the
  /// chain holds, whose departure stays whatever the estimates say; the rides ahead of
  /// the rider follow from them by the chain's own rules, as listed.
  ///
  /// | Ride or leg | Estimate |
  /// |---|---|
  /// | a ride got off | its arrival: when the rider got off |
  /// | the ride being ridden, where the rider or their vehicle is along it is known | the timetable's arrival, as late as the rider is behind it where they are ([_measuredArrival]) |
  /// | the ride being ridden otherwise, or the one walked or waited for | as its departure's leg looked up has it, real-time or scheduled |
  /// | the walk to a ride's stop, where the rider is along it is known | they're at the stop when the rest of it, and any legs on the streets after it, are done |
  /// | the walk to the destination, the same | they're there then |
  /// | arrived | when they arrived |
  TripEstimates _estimate() {
    final chain = _chain;
    if (chain == null || _state == GoState.idle) return TripEstimates.none;
    final now = _clock();
    final arrivals = <int, RideEstimate>{
      for (final MapEntry(key: ride, value: at) in _gotOffAt.entries)
        if (ride < chain.rides.length)
          ride: (at: at, source: TimeSource.actual, run: chain.rides[ride].run),
    };
    final ready = <int, DateTime>{};
    DateTime? destination;
    final ride = _ride;
    if (ride != null && !arrivals.containsKey(ride)) {
      final measured = _state == GoState.riding
          ? _measuredArrival(ride, now)
          : null;
      final leg = _legTaken(ride);
      final run = chain.rides[ride].run;
      if (measured != null) {
        arrivals[ride] = (at: measured.at, source: measured.source, run: run);
      } else if (leg != null) {
        final visit = leg.alighting;
        arrivals[ride] = (
          at: visit.arrival,
          source: visit.predicted ? TimeSource.realtime : TimeSource.scheduled,
          run: run,
        );
      }
    }
    switch (_state) {
      case GoState.transferring || GoState.waitingToLeave:
        final legs = chain.journey.legs;
        final on = _leg;
        final street = on == null ? null : legs[on];
        if (street is! StreetLeg) break;
        final left = streetLeft(street, _lastFix, now);
        if (left.done == null) break;
        final upTo = ride == null
            ? legs.length
            : legs.indexOf(chain.rides[ride].ride);
        final after = legs
            .sublist(on! + 1, upTo)
            .fold(0, (sum, leg) => sum + leg.duration);
        final at = now.add(Duration(seconds: left.seconds + after));
        if (ride == null) {
          destination = at;
        } else {
          ready[ride] = at;
        }
      case GoState.arrived:
        destination = _arrivedAt;
      case GoState.idle || GoState.waiting || GoState.riding:
        break;
    }
    return TripEstimates(
      arrivals: arrivals,
      ready: ready,
      destination: destination,
    );
  }

  /// When [ride], being ridden, reaches its alighting stop, from where the rider, or
  /// else their vehicle, is along it: its timetable's arrival, as late as
  /// [_measuredDelay] has it. Null where neither is known.
  ({DateTime at, TimeSource source})? _measuredArrival(int ride, DateTime now) {
    final leg = _legRidden(ride);
    final delay = _measuredDelay(ride, now);
    if (leg == null || delay == null) return null;
    final reaches = (leg.alighting.scheduledArrival ?? leg.alighting.arrival)
        .add(_shift(ride) + delay);
    return (at: reaches, source: TimeSource.measured);
  }

  /// How much later than its timetable [ride], being ridden, runs, from where the
  /// rider, or else their vehicle, is along it ([_alongRidden]): the ride bar puts
  /// them that share of the ride's scheduled time along ([rideTimelineOf]), and it's
  /// [now] less the timetable's time there. Null where neither is known.
  ///
  /// Only the timetable's time between places counts, never its clock times, so the
  /// estimate holds whichever run of the line go mode takes the rider to be on. Running
  /// early, it's early too: a vehicle that waits at a timepoint makes it a little too
  /// soon, the safe side for getting off. At the boarding stop ([atStopRadius]) it's
  /// never early, as a vehicle waits there for its time: boarded ahead of it, at a
  /// terminus say, the ride is on time until it leaves.
  Duration? _measuredDelay(int ride, DateTime now) {
    final leg = _legRidden(ride);
    if (leg == null) return null;
    final along = _alongRidden(ride, leg, now);
    if (along == null) return null;
    final shift = _shift(ride);
    final timeline = rideTimelineOf(leg, along: along, now: now);
    final leaves = (leg.boarding.scheduledDeparture ?? leg.boarding.departure)
        .add(shift);
    final reaches = (leg.alighting.scheduledArrival ?? leg.alighting.arrival)
        .add(shift);
    final here = leaves.add(reaches.difference(leaves) * timeline.you);
    final delay = now.difference(here);
    final boarding = stopsAlong(leg)?.first;
    if (boarding != null &&
        along <= boarding + atStopRadius &&
        delay.isNegative) {
      return Duration.zero;
    }
    return delay;
  }

  /// While riding, how much later than the timetable of the departure taken its
  /// vehicle runs, as go mode measured it from where the rider or their vehicle is
  /// ([_measuredDelay]) when it last estimated the trip, as the alighting time it
  /// gives ([RideChoice.estimate]) has it: the stops ahead show it, so they and the
  /// alighting time never disagree. Null when not riding, or where it isn't measured.
  Duration? get measuredDelay {
    final chain = _chain;
    final ride = _ride;
    if (_state != GoState.riding || chain == null || ride == null) return null;
    final estimate = chain.rides[ride].estimate;
    if (estimate == null || estimate.source != TimeSource.measured) return null;
    final leg = _legRidden(ride);
    if (leg == null) return null;
    final reaches = (leg.alighting.scheduledArrival ?? leg.alighting.arrival)
        .add(_shift(ride));
    return estimate.at.difference(reaches);
  }

  /// [measuredDelay], where it can say how late the run taken runs: the ride's status
  /// shows it. Null where it's half the time to the nearest other run of the line that
  /// the ride lists, or more: the rider may be on that one, and the stops ahead are
  /// timed right either way, but how late is told of the wrong run.
  Duration? get measuredLateness {
    final delay = measuredDelay;
    if (delay == null) return null;
    final choice = _chain!.rides[_ride!];
    final taken = choice.departure;
    if (taken == null) return delay;
    final line = choice.route?.id;
    final at = taken.scheduledDeparture ?? taken.departure;
    Duration? gap;
    for (final (i, d) in choice.departures.indexed) {
      if (i == choice.index ||
          !d.status.runs ||
          (d.route ?? choice.ride.route)?.id != line) {
        continue;
      }
      final g = (d.scheduledDeparture ?? d.departure).difference(at).abs();
      if (g > Duration.zero && (gap == null || g < gap)) gap = g;
    }
    return gap == null || delay.abs() * 2 < gap ? delay : null;
  }

  /// Whether [ride]'s own vehicle is reported, within [vehicleFresh] of [now], before
  /// its boarding stop along its line or no more than [past] meters after it: with
  /// [atStopRadius], it hasn't left, whatever its time says.
  bool _vehicleWithin(int ride, DateTime now, double past) => vehicleWithin(
    _legTaken(ride),
    _chain!.rides[ride].ride.boarding.stop,
    now,
    past,
  );

  /// The departure of the ride walked to or waited for, if it has left without the
  /// rider, as the class's description has it: the clock [missGrace] past its time
  /// (real-time if known), and its own vehicle not reported at the stop or before it.
  /// Null otherwise, and in any other state.
  ///
  /// The next of its line is the ride's next listed ([DepartureLeft.next]); with none
  /// listed, the device's timetable is looked further ahead, for the rest of the
  /// service day ([_later]). While that's first looked up it's null too, so nothing
  /// shows "No more departures today" before the answer says so; if it can't be
  /// looked up, [DepartureLeft.nextUnknown] says so, and only that it left is shown.
  /// A later lookup (on from the last found, once every one found has left too, or a
  /// retry after a failure) keeps what it said until it answers.
  DepartureLeft? get left {
    final chain = _chain;
    final ride = _ride;
    if (chain == null ||
        ride == null ||
        (_state != GoState.transferring &&
            _state != GoState.waitingToLeave &&
            _state != GoState.waiting)) {
      return null;
    }
    final choice = chain.rides[ride];
    final leaves = choice.departureTime;
    final now = _clock();
    if (leaves == null || now.isBefore(leaves.add(missGrace))) return null;
    if (_vehicleWithin(ride, now, atStopRadius)) return null;
    final line = choice.route?.id;
    int? next;
    for (final (i, d) in choice.departures.indexed) {
      if (i == choice.index ||
          !d.status.runs ||
          (d.route ?? choice.ride.route)?.id != line ||
          !d.departure.isAfter(leaves) ||
          now.isAfter(d.departure.add(missGrace))) {
        continue;
      }
      if (next == null ||
          d.departure.isBefore(choice.departures[next].departure)) {
        next = i;
      }
    }
    StopDeparture? nextDeparture;
    var nextUnknown = false;
    if (next != null) {
      nextDeparture = choice.departures[next];
    } else {
      switch (_later(ride, choice, leaves, now)) {
        case _LaterLooking():
          return null;
        case _LaterUnknown():
          nextUnknown = true;
        case _LaterFound(:final departure):
          nextDeparture = departure;
      }
    }
    return DepartureLeft(
      ride,
      at: leaves,
      route: choice.route,
      next: next,
      nextDeparture: nextDeparture,
      nextUnknown: nextUnknown,
    );
  }

  /// What the timetable has later for the departures that left, by the departure that
  /// left, of the journey followed: looked up once each, not on each refresh.
  final _laterLookups = <_LaterKey, _Later>{};

  /// The first departure of [choice]'s line from its stop after [leaves], the
  /// departure that left, that hasn't left by [now] too, from the device's timetable
  /// for the rest of the service day; looked up, if it hasn't been, and while it's
  /// being looked up, [_LaterLooking]; when it couldn't be, until a retry answers,
  /// [_LaterUnknown].
  _LaterAnswer _later(
    int ride,
    RideChoice choice,
    DateTime leaves,
    DateTime now,
  ) {
    final taken = choice.departure;
    final key = (
      journey: _journeys,
      ride: ride,
      run:
          '${taken?.tripId ?? choice.ride.tripId} '
          '${taken?.startDate ?? choice.ride.startDate} $leaves',
    );
    final known = _laterLookups[key];
    if (known == null) {
      // Those that left too needn't be asked for.
      final gone = now.subtract(missGrace);
      _lookLater(
        key,
        choice,
        leaves,
        from: gone.isAfter(leaves) ? gone : leaves,
      );
      return const _LaterLooking();
    }
    final found = known.found;
    if (found == null) {
      // Failed, it says only that it left until a refresh's retry answers.
      return known.failed ? const _LaterUnknown() : const _LaterLooking();
    }
    for (final d in found) {
      if (!now.isAfter(d.departure.add(missGrace))) return _LaterFound(d);
    }
    if (found.isEmpty) return const _LaterFound(null);
    // Every one found has left too: on from the last. Until that answers, the face
    // stays as it was, "Next 44" with the last found, so nothing flashes.
    _lookLater(key, choice, leaves, from: found.last.departure);
    return _LaterFound(found.last);
  }

  /// Looks up the departures of [choice]'s line from its stop after [from], span by
  /// span ([stopDeparturesSpan]) until one comes or the service day ends
  /// ([serviceDayLength]), for [key]: those that run, on the ride's route, and let the
  /// rider off at its alighting stop, after [leaves], the departure that left.
  void _lookLater(
    _LaterKey key,
    RideChoice choice,
    DateTime leaves, {
    required DateTime from,
  }) {
    final entry = _laterLookups[key] ??= _Later(choice, leaves);
    if (entry.looking) return;
    entry
      ..looking = true
      ..from = from;
    // A lookup on from the last found needn't find those again, which would look on
    // from the same departure for ever.
    final seen = {
      for (final d in entry.found ?? const []) (d.tripId, d.departure),
    };
    final boarding = choice.ride.boarding;
    final feed = boarding.stop.feed;
    final line = choice.route?.id;
    final end = _serviceDayEnd(choice, leaves);
    final trip = _trip;
    final access = _access!;
    unawaited(() async {
      final found = <StopDeparture>[];
      // Without the stop's feed or the line, it can't be looked up: unknown, not none.
      var failed = feed == null || line == null;
      if (!failed) {
        var start = from;
        try {
          while (found.isEmpty && start.isBefore(end)) {
            final spanEnd = start.add(stopDeparturesSpan);
            final to = spanEnd.isBefore(end) ? spanEnd : end;
            final departures = await _source.stopDepartures(
              query: (
                feed: feed,
                stopId: boarding.stop.id,
                from: start,
                to: to,
                alightStopId: choice.ride.alighting.stop.id,
              ),
              access: access,
            );
            if (trip != _trip) return;
            found.addAll(
              departures.where(
                (d) =>
                    d.status.runs &&
                    d.route?.id == line &&
                    d.arrival != null &&
                    d.departure.isAfter(leaves) &&
                    !d.departure.isBefore(from) &&
                    !seen.contains((d.tripId, d.departure)),
              ),
            );
            start = to;
          }
        } on Object catch (e) {
          debugPrint('go: the next of the line: $e');
          failed = true;
        }
      }
      if (trip != _trip || !identical(_laterLookups[key], entry)) return;
      entry.looking = false;
      if (failed) {
        // It says only that it left, until a retry answers.
        entry
          ..failed = true
          ..found = null;
      } else {
        entry
          ..failed = false
          ..found = found;
      }
      notifyListeners();
    }());
  }

  /// When the service day of [choice]'s departure taken ends, which left at [leaves]:
  /// [serviceDayLength] after its date's midnight at the boarding stop (the device's
  /// time zone when the stop's isn't known). Without a service date, the date of
  /// [leaves] there, 4 AM and before being the day before's.
  static DateTime _serviceDayEnd(RideChoice choice, DateTime leaves) {
    final offset = choice.ride.boarding.utcOffset;
    DateTime midnight(int y, int m, int d) => offset == null
        ? DateTime(y, m, d)
        : DateTime.utc(y, m, d).subtract(Duration(seconds: offset));
    final date = choice.departure?.startDate ?? choice.ride.startDate;
    final parsed = date == null || date.length != 8
        ? null
        : (
            int.tryParse(date.substring(0, 4)),
            int.tryParse(date.substring(4, 6)),
            int.tryParse(date.substring(6, 8)),
          );
    if (parsed case (final y?, final m?, final d?)) {
      return midnight(y, m, d).add(serviceDayLength);
    }
    final early = leaves.subtract(serviceDayLength - const Duration(days: 1));
    final local = offset == null
        ? early.toLocal()
        : early.toUtc().add(Duration(seconds: offset));
    return midnight(local.year, local.month, local.day).add(serviceDayLength);
  }

  /// What the bubble shows now, from the table in the class's description; null when
  /// idle or arrived, and while the ride ahead has no departure left, or its departure
  /// has [left] with no next one of its line.
  GoBubble? get bubble {
    final chain = _chain;
    if (chain == null) return null;
    final now = _clock();
    int minutesTo(DateTime at) => Countdown.at(at, now: now).minutesUntil;
    final ride = _ride;
    switch (_state) {
      case GoState.idle || GoState.arrived:
        return null;
      case GoState.waitingToLeave:
        final leave = leaveAt;
        final leaves = chain.rides[ride!].departureTime;
        if (leaves == null) return null;
        if (leave == null) return GoMinutes(minutesTo(leaves));
        // Up, so the count ends at the leave time rather than a minute before it.
        final seconds = leave.difference(now).inMilliseconds / 1000;
        return GoLeave(
          math.max(1, (seconds / 60).ceil()),
          ride: minutesTo(leaves),
        );
      case GoState.transferring || GoState.waiting:
        if (ride == null) {
          final arrival = chain.arrival;
          return arrival == null ? null : GoMinutes(minutesTo(arrival));
        }
        // Once the departure has left, until the next of its line, if there's one.
        if (left case final left?) {
          final next = left.nextDeparture;
          return next == null ? null : GoMinutes(minutesTo(next.departure));
        }
        final leaves = chain.rides[ride].departureTime;
        return leaves == null ? null : GoMinutes(minutesTo(leaves));
      case GoState.riding:
        final stops = stopsLeft;
        if (stops != null) return GoStops(stops);
        final arrival = _arrival(ride!);
        return arrival == null ? null : GoMinutes(minutesTo(arrival));
    }
  }

  /// Tells listeners of a change, having first held the rides taken, judged the chain
  /// from go mode's estimates ([_reestimate]), so tight connections are told from them,
  /// and taken fixes for the activity the state now needs, if that changed.
  @override
  void notifyListeners() {
    _holdRides();
    _reestimate();
    // From the rides held and judged, as listeners read them; before the notices of
    // the state before are withdrawn, so the alert it posts is one posted with the
    // change of state.
    _checkLeave();
    _withdrawLineNotices();
    _tightConnections();
    _followActivity();
    super.notifyListeners();
  }

  /// The state, and the ride, as listeners were last told them, and the notices told in
  /// the line under the bar ([GoNotice.inLine]) then.
  (GoState, int?)? _told;
  var _toldInLine = <GoNotice>{};

  /// Withdraws the notices told in the line under the bar that listeners were told of
  /// before the state, or the ride, changed: each stays until the next change. One
  /// posted with the change, as an approach alert due as the ride is boarded, stays.
  /// A journey planned again changes neither by itself, so the notice that says why
  /// it was planned stays with it.
  void _withdrawLineNotices() {
    final now = (_state, _ride);
    if (_told != null && _told != now) {
      _notices.removeWhere((n) => n.inLine && _toldInLine.contains(n));
    }
    _told = now;
    _toldInLine = {..._notices.where((n) => n.inLine)};
  }

  /// Holds the departures of the rides the rider has taken, and of the one they're on
  /// the way to, or waiting for, or on ([ConnectionChain.holding]): the data never
  /// re-times them, only go mode's rules and the rider do.
  void _holdRides() {
    final chain = _chain;
    if (chain == null) return;
    _chain = chain.holding(_ride ?? chain.rides.length - 1);
  }

  /// Posts a [TightConnection] for the ride being walked to when the data has its
  /// departure leaving before the rider can be there, once per departure, and
  /// withdraws one that no longer applies.
  void _tightConnections() {
    final chain = _chain;
    final ride = _ride;
    final choice = ride == null || chain == null ? null : chain.rides[ride];
    final departure = choice?.departure;
    final tight =
        (_state == GoState.transferring || _state == GoState.waitingToLeave) &&
        choice != null &&
        departure != null &&
        choice.tight;
    bool stands(TightConnection n) =>
        tight &&
        n.ride == ride &&
        n.departure.tripId == departure.tripId &&
        n.departure.startDate == departure.startDate;
    _notices.removeWhere((n) => n is TightConnection && !stands(n));
    if (!tight) return;
    final next = _retimeIndex(choice, departure.departure, _clock());
    final showing = _notices.whereType<TightConnection>().firstOrNull;
    if (showing != null) {
      // The newest data's next option, in the one already posted.
      if (showing.nextOption != next) {
        _notices[_notices.indexOf(showing)] = TightConnection(
          ride!,
          departure: departure,
          route: choice.route,
          nextOption: next,
        );
      }
      return;
    }
    final key = (
      ride: ride!,
      tripId: departure.tripId,
      startDate: departure.startDate ?? choice.ride.startDate,
    );
    if (!_tightPosted.add(key)) return;
    _notices.add(
      TightConnection(
        ride,
        departure: departure,
        route: choice.route,
        nextOption: next,
      ),
    );
  }

  /// The departures a [TightConnection] has been posted for, by ride and run, so none
  /// is posted twice.
  final _tightPosted = <({int ride, String tripId, String? startDate})>{};

  /// While waiting to leave, when it's time to leave for the first ride: [leaveTime]
  /// of the departure it takes, as go mode counts down to it (real-time when known,
  /// otherwise scheduled), and the journey's first leg, the one on the streets to its
  /// stop. It moves as the departure does. Null in any other state.
  DateTime? get leaveAt =>
      _state == GoState.waitingToLeave ? _leaveTimeOfFirst() : null;

  /// [leaveTime] for the first ride of the journey followed, from its departure and
  /// the journey's first leg, the walk or bike ride to its stop; null where the
  /// journey doesn't start with one, or the ride has no departure left.
  DateTime? _leaveTimeOfFirst() {
    final chain = _chain;
    if (chain == null || chain.rides.isEmpty) return null;
    final first = chain.journey.legs.firstOrNull;
    if (first is! StreetLeg) return null;
    final leaves = chain.rides.first.departureTime;
    if (leaves == null) return null;
    return leaveTime(leaves, walk: Duration(seconds: first.duration));
  }

  /// On the way to the first ride, from [start] or from a plan made while waiting to
  /// leave: waiting to leave instead, if the journey starts on the streets to it and
  /// it isn't yet time to leave. Never entered from any other state.
  ///
  /// With [passed], as for a journey planned while waiting to leave, it's entered
  /// even if its time to leave has passed, and [_checkLeave] ends it with an alert.
  void _waitToLeave({bool passed = false}) {
    if (_state != GoState.transferring || _ride != 0 || _leg != 0) return;
    final leave = _leaveTimeOfFirst();
    if (leave != null && (passed || _clock().isBefore(leave))) {
      _state = GoState.waitingToLeave;
    }
  }

  /// While waiting to leave, on to transferring once it's time to leave ([leaveAt]),
  /// with a [LeaveAlert] once per departure; until then, a timer for that moment.
  void _checkLeave() {
    final chosen = _leaveChosen;
    _leaveChosen = false;
    if (_state != GoState.waitingToLeave) {
      _cancelLeaveTimer();
      return;
    }
    final leave = _leaveTimeOfFirst();
    final now = _clock();
    if (leave != null && now.isBefore(leave)) {
      if (leave != _leaveTimerAt || !(_leaveTimer?.isActive ?? false)) {
        _leaveTimer?.cancel();
        _leaveTimerAt = leave;
        final trip = _trip;
        _leaveTimer = Timer(leave.difference(now), () {
          if (trip == _trip) notifyListeners();
        });
      }
      return;
    }
    // A time to leave was counted down to and has come, by the clock, real-time
    // data or a journey planned again: an alert, unless the rider just picked the
    // departure, or the vehicle has left already, as when the app was kept from
    // running past the time.
    final counted = _leaveTimerAt;
    _cancelLeaveTimer();
    _state = GoState.transferring;
    final ride = _ride!;
    if (leave == null || counted == null || chosen) return;
    final choice = _chain!.rides[ride];
    final leaves = choice.departureTime;
    if (leaves == null || !now.isBefore(leaves)) return;
    final departure = choice.departure;
    final run = (
      tripId: departure?.tripId ?? choice.ride.tripId,
      startDate: departure?.startDate ?? choice.ride.startDate,
    );
    if (_leavePosted.add((
      ride: ride,
      tripId: run.tripId,
      startDate: run.startDate,
    ))) {
      _notices.add(LeaveAlert(ride, run: run));
    }
  }

  void _cancelLeaveTimer() {
    _leaveTimer?.cancel();
    _leaveTimer = null;
    _leaveTimerAt = null;
  }

  /// Takes fixes for the activity the state needs, if they aren't already: none when
  /// idle.
  void _followActivity() {
    final wanted = _wantedActivity;
    if (wanted == _activity) return;
    _activity = wanted;
    final fixes = _fixes;
    _fixes = null;
    // Let go of first, so that the fixes' owner starts over at most once.
    if (fixes != null) unawaited(fixes.cancel());
    if (wanted == null) return;
    _fixes = _location
        // With the screen off too, from Go until the trip ends.
        .fixes(wanted, background: true)
        .listen(
          _onFix,
          // Nothing is assumed while fixes are missing; the trip holds as it is.
          onError: (Object error) => debugPrint('go: location: $error'),
        );
  }

  /// The activity the state needs, from the table in the class's description.
  LocationActivity? get _wantedActivity {
    final legs = _chain?.journey.legs;
    LocationActivity onStreets(int? leg) =>
        switch (leg == null || legs == null ? null : legs[leg]) {
          StreetLeg(mode: 'cycling') => LocationActivity.cycling,
          _ => LocationActivity.walking,
        };
    return switch (_state) {
      GoState.idle => null,
      GoState.transferring || GoState.waitingToLeave => onStreets(_leg),
      GoState.waiting || GoState.riding => LocationActivity.transit,
      // A rider can still be on the vehicle after an inferred alighting.
      // Once that watch ends, the arrival screen alone needs no fixes.
      GoState.arrived when _watching == null => null,
      GoState.arrived => onStreets(
        legs == null || legs.isEmpty ? null : legs.length - 1,
      ),
    };
  }

  void _onFix(NavLocation fix) {
    if (_state == GoState.idle) return;
    final before = _lastFix;
    _lastFix = fix;
    final now = _clock();
    if (usable(fix, now)) {
      switch (_state) {
        case GoState.transferring || GoState.waitingToLeave:
          _whileTransferring(fix);
        case GoState.waiting:
          _whileWaiting(fix);
        case GoState.riding:
          _trackProgress(fix);
          _whileRiding(fix);
        case GoState.idle || GoState.arrived:
          break;
      }
      // After the state's own rules, so the fix that gets the rider off a ride is
      // watched, and one boarding the next ride ends the watch.
      if (_watching != null && _state != GoState.riding) {
        _watchLine(fix, before);
      }
      _passedFirstStop();
    }
    notifyListeners();
  }

  void _whileTransferring(NavLocation fix) {
    final chain = _chain!;
    final ride = _ride;
    if (ride == null) {
      if (_atDestination(fix)) _arrive();
      return;
    }
    if (atStop(fix, chain.rides[ride].ride.boarding.stop)) {
      _wait(ride);
      _atStopAt = fixTime(fix);
    }
  }

  /// Boarded once the rider is on the ride's line, more than [boardedDistance] past
  /// the boarding stop along it, at any speed: moving off sideways, or back the way
  /// the vehicle comes, never counts.
  void _whileWaiting(NavLocation fix) {
    final ride = _ride!;
    final choice = _chain!.rides[ride];
    if (pastBoardingStop(_legTaken(ride) ?? choice.ride, fix)) {
      _board(ride, noticed: true, at: _atStopAt ?? fixTime(fix), pick: true);
      return;
    }
    if (atStop(fix, choice.ride.boarding.stop)) _atStopAt = fixTime(fix);
  }

  void _whileRiding(NavLocation fix) {
    final ride = _ride!;
    final choice = _chain!.rides[ride];
    final line = _onLine(ride, fix);
    if (_carriedPast) {
      // Off the line, they got off after all, somewhere past the stop.
      if (line == null || offLine(line.at, fix)) _gotOff(watch: false);
      return;
    }
    if (line == null) {
      // Where the stop is along the line isn't known: as close to the stop itself.
      final stop = choice.ride.alighting.stop.point;
      if (stop != null &&
          fixMeters(fix, stop) <= gotOffDistance + fix.horizontalAccuracy) {
        _gotOff();
      }
      return;
    }
    if (!offLine(line.at, fix) && line.at.along >= line.stop - gotOffDistance) {
      _gotOff();
    }
  }

  /// Where [fix] is along the line of the departure [ride] takes, on past its
  /// alighting stop, and how far along it that stop is; null when the line isn't
  /// known.
  ///
  /// Past the stop, the line is the trip's own as it goes on, looked up as the ride
  /// is boarded ([_onward]), so a route that turns after the stop is followed round
  /// the turn. Until that lookup has answered, or if it failed, the ride's line is
  /// carried on straight past its end instead, as its last segment heads.
  ({LineProgress at, double stop})? _onLine(int ride, NavLocation fix) {
    final choice = _chain!.rides[ride];
    if (_onwardOf(ride) case final onward?) {
      final stop = _alightingAlong(onward, choice.ride.alighting.stop);
      final at = progressAlong(onward.shape, fix.lat, fix.lng);
      if (stop != null && at != null) return (at: at, stop: stop);
    }
    final leg = _legTaken(ride) ?? choice.ride;
    final at = progressAlong(leg.shape, fix.lat, fix.lng, extend: true);
    if (at == null) return null;
    return (at: at, stop: stopsAlong(leg)?.last ?? at.length);
  }

  /// The trip of the departure [ride] takes on past its alighting stop, when it's been
  /// looked up.
  TransitLeg? _onwardOf(int ride) {
    final onward = _onward;
    if (onward == null || onward.ride != ride) return null;
    final line = _assumed(_chain!.rides[ride]);
    return onward.tripId == line.tripId && onward.startDate == line.startDate
        ? onward.leg
        : null;
  }

  /// How far along [onward]'s line [stop] is, the first time it stops there after
  /// boarding; null when it doesn't, or where its stops are isn't known.
  static double? _alightingAlong(TransitLeg onward, StopRef stop) {
    final along = stopsAlong(onward);
    if (along == null) return null;
    for (var i = 1; i < onward.stops.length; i++) {
      final at = onward.stops[i].stop;
      if (at.id == stop.id && at.feed == stop.feed) return along[i];
    }
    return null;
  }

  /// Watches the line of the ride the rider was taken to have got off: riding on along
  /// it, well past the stop, means they stayed on. Leaving it ends the watch; walking
  /// along it never counts.
  void _watchLine(NavLocation fix, NavLocation? before) {
    final ride = _watching!;
    final line = _onLine(ride, fix);
    if (line == null || offLine(line.at, fix)) {
      _unwatch();
      return;
    }
    // Asked already: watched only to withdraw the question once it's moot.
    if (_prompted.contains(ride)) return;
    final speed = speedOf(fix, before);
    final past =
        line.at.along - line.stop >
            missedStopDistance + fix.horizontalAccuracy &&
        speed != null &&
        speed > walkingSpeed;
    _past = past ? _past + 1 : 0;
    if (_past >= boardedFixes) _rodePast(ride);
  }

  /// The rider looks to have stayed on [ride] past its alighting stop: they're asked,
  /// once for the ride.
  void _rodePast(int ride) {
    _past = 0;
    if (!_prompted.add(ride)) return;
    _notices.add(
      RodePastPrompt(ride, stop: _chain!.rides[ride].ride.alighting.stop),
    );
  }

  /// Stops watching the line of the ride the rider got off, withdrawing the question
  /// about it if it's unanswered.
  void _unwatch() {
    final ride = _watching;
    _watching = null;
    _past = 0;
    if (ride != null) {
      _notices.removeWhere((n) => n is RodePastPrompt && n.ride == ride);
    }
  }

  /// Of [choice]'s departures the rider can take, leaving after [after] and not
  /// before [now], the one that reaches the alighting stop first, the earliest to
  /// leave on a tie: as Trip details re-times onto when a departure is missed.
  int? _retimeIndex(RideChoice choice, DateTime after, DateTime now) {
    int? best;
    for (final (i, d) in choice.departures.indexed) {
      if (!choice.catchable[i] ||
          !d.departure.isAfter(after) ||
          d.departure.isBefore(now)) {
        continue;
      }
      final b = best == null ? null : choice.departures[best];
      if (b == null || d.arrival.isBefore(b.arrival)) best = i;
    }
    return best;
  }

  /// Follows [chain] from where the rider is, as [start] does: riding [boarded] if
  /// it's given, else on the way to the first ride, or waiting for it if at its stop.
  void _follow(
    ConnectionChain chain, {
    int? boarded,
    DateTime? boardedAt,
    bool lines = true,
  }) {
    _journeys++;
    _chain = chain;
    // Its rides are another journey's: what was boarded and got off of is behind.
    _gotOffAt.clear();
    _boardedAt.clear();
    // Live data looked up for the journey before is of other rides.
    _refreshes++;
    _lists.forget();
    _listsTaken = _lists.revision;
    _laterLookups.clear();
    _fetched = List.filled(chain.rides.length, null);
    _lookupsPending = false;
    _onward = null;
    _onwardAsked = null;
    _unwatch();
    _prompted.clear();
    _tightPosted.clear();
    _approached.clear();
    _notices.removeWhere((n) => n is LineCorrection);
    _correctionCheck?.cancel();
    if (boarded != null) {
      _board(boarded, noticed: false, lines: lines, at: boardedAt);
    } else {
      _transfer(chain.rides.isEmpty ? null : 0);
    }
    _followLegs();
  }

  /// Takes [chain], the same journey re-timed, keeping the state.
  void _retimed(ConnectionChain chain) {
    _chain = chain;
    _followLegs();
    if (_state == GoState.riding) {
      _passedFirstStop();
      _followOnward();
    }
  }

  /// The rides not yet finished, by index: from the one walked to, waited for or
  /// ridden on. None on the way to the destination, nor when idle or arrived.
  Set<int> get _unfinished {
    final ride = _ride;
    final chain = _chain;
    if (ride == null || chain == null) return const {};
    return {for (var i = ride; i < chain.rides.length; i++) i};
  }

  /// The rides still to board, by index: [_unfinished], less the one being ridden.
  Set<int> get _ahead => _state == GoState.riding
      ? {..._unfinished}.difference({_ride})
      : _unfinished;

  /// Has [_legs] look up the legs of the departures taken of the rides not yet
  /// finished, under the latest refresh: those it hasn't, of departures newly taken.
  void _followLegs() =>
      _legs.follow(_refreshes, _chain, _access!, rides: _unfinished);

  /// Looks up the live data of the rides ahead again: see *Live data*.
  void _refresh() {
    final chain = _chain;
    if (chain == null || _state == GoState.arrived) return;
    _refreshes++;
    _followLegs();
    _lists.ask(_refreshes, chain, _access!, _clock(), rides: _ahead);
    // A look further ahead that failed is asked again, what's shown staying until
    // it answers.
    for (final MapEntry(:key, value: later) in _laterLookups.entries) {
      if (later.failed && key.journey == _journeys) {
        _lookLater(key, later.choice, later.leaves, from: later.from);
      }
    }
  }

  /// Legs or departures looked up arrived: taken at once, unless held.
  void _lookedUp() {
    if (_state == GoState.idle) return;
    if (_holds > 0) {
      _lookupsPending = true;
      return;
    }
    _takeLookups();
    notifyListeners();
  }

  /// Takes the legs and departures looked up into the trip: see *Live data*.
  void _takeLookups() {
    _lookupsPending = false;
    var chain = _chain!;
    if (_lists.revision != _listsTaken) {
      _listsTaken = _lists.revision;
      // A list asked for before its ride was boarded has nothing more to say.
      final ahead = _ahead;
      final lists = {
        for (final MapEntry(:key, :value) in _lists.lists.entries)
          if (ahead.contains(key)) key: value,
      };
      if (lists.isNotEmpty) chain = chain.relist(lists);
    }
    final access = _access!;
    // A ride none was looked up for this time, as one finished, keeps the one it had.
    _fetched = [
      for (final (i, choice) in chain.rides.indexed)
        _legs.legOf(choice, access) ?? _fetched.elementAtOrNull(i),
    ];
    _retimed(chain);
  }

  /// On the way to [ride], or the destination when it's null, from where the rider is:
  /// waiting at once if they're already at its stop, arrived if at the destination.
  void _transfer(int? ride) {
    final chain = _chain!;
    final legs = chain.journey.legs;
    // The legs after the ride before, or from the start, up to this ride's.
    final from = ride == null
        ? (chain.rides.isEmpty ? 0 : legs.indexOf(chain.rides.last.ride) + 1)
        : ride == 0
        ? 0
        : legs.indexOf(chain.rides[ride - 1].ride) + 1;
    final to = ride == null
        ? legs.length
        : legs.indexOf(chain.rides[ride].ride);
    int? street;
    for (var i = from; i < to; i++) {
      if (legs[i] is StreetLeg) {
        street = i;
        break;
      }
    }
    _reset();
    _state = GoState.transferring;
    _ride = ride;
    _leg = street;
    final fix = _lastFix;
    if (fix == null || !usable(fix, _clock())) return;
    if (ride == null) {
      if (_atDestination(fix)) _arrive();
    } else if (atStop(fix, chain.rides[ride].ride.boarding.stop)) {
      _wait(ride);
      _atStopAt = fixTime(fix);
    }
  }

  void _wait(int ride) {
    _reset();
    _state = GoState.waiting;
    _ride = ride;
    _leg = _chain!.journey.legs.indexOf(_chain!.rides[ride].ride);
  }

  /// On [ride]'s vehicle, boarded [at] (by default now): [noticed] by the fixes,
  /// rather than said by the rider. With [pick], the departure boarded is taken first
  /// ([_pickBoarded]), as when the rider leaves the stop or says they're on board. With
  /// [lines], the vehicles that left its stop then are listed for changing the line
  /// ([lineChoices]); not for a ride a journey planned from it starts with, which the
  /// rider is already on, past its stop.
  void _board(
    int ride, {
    required bool noticed,
    bool lines = true,
    DateTime? at,
    bool pick = false,
  }) {
    final boardedAt = at ?? _clock();
    _reset();
    _unwatch();
    if (pick) _pickBoarded(ride, boardedAt);
    final chain = _chain!;
    _state = GoState.riding;
    _ride = ride;
    _leg = chain.journey.legs.indexOf(chain.rides[ride].ride);
    final arrival = _arrival(ride);
    _approachDue =
        arrival != null && arrival.difference(_clock()) >= approachLead;
    _boardedAt[ride] = boardedAt;
    _followOnward();
    if (lines) _offerCorrection(ride, boardedAt, card: noticed);
  }

  /// Takes the departure of [ride] the rider boarded at [at], re-timing what follows:
  ///
  /// - the departure taken, if its own vehicle is reported, within [vehicleFresh], at
  ///   the stop or near it: before it along the line, or no more than [atStopRadius]
  ///   and [boardedDistance] past it;
  /// - otherwise the departure of the same line whose time (real-time if known,
  ///   otherwise scheduled) is closest to [at], one that already [left] included, as a
  ///   late bus without real-time data has; the earlier on a tie.
  ///
  /// It's taken whatever the rides before say of when the rider could be at the stop
  /// ([ConnectionChain.board]): the rider is on it. Line correction then lists what
  /// else left the stop then, as ever.
  void _pickBoarded(int ride, DateTime at) {
    final chain = _chain!;
    final best = boardedDeparture(
      chain.rides[ride],
      taken: _legTaken(ride),
      at: at,
      now: _clock(),
    );
    if (best == null) return;
    // Taken whatever the rides before say of when the rider could be at the stop:
    // the rider is on it.
    final selected = chain.board(ride, best);
    if (identical(selected, chain)) return;
    _chain = selected;
    _followLegs();
  }

  /// Looks up the trip of the departure being ridden on past its alighting stop, once
  /// for that departure, for watching whether the rider stayed on ([_onLine]).
  void _followOnward() {
    final ride = _ride;
    if (_state != GoState.riding || ride == null) return;
    final query = _onwardQuery(_assumed(_chain!.rides[ride]), ride);
    if (query == null || _onwardOf(ride) != null || query == _onwardAsked) {
      return;
    }
    // Asked once: if it fails, the line carried on straight stands in.
    _onwardAsked = query;
    final trip = _trip;
    final journeys = _journeys;
    unawaited(() async {
      TransitLeg leg;
      try {
        leg = await _source.ride(query: query, access: _access!);
      } on Object catch (e) {
        debugPrint('go: the ride on past its stop: $e');
        return;
      }
      if (trip != _trip || journeys != _journeys || query != _onwardAsked) {
        return;
      }
      _onward = (
        ride: ride,
        tripId: query.tripId,
        startDate: query.startDate,
        leg: leg,
      );
    }());
  }

  /// What to ask for [line]'s trip from [ride]'s boarding stop on to where its vehicle
  /// stops carrying riders; null when the trip isn't named.
  RideQuery? _onwardQuery(BoardedLine line, int ride) {
    final boarding = _chain!.rides[ride].ride.boarding.stop;
    final feed = boarding.feed;
    final tripId = line.tripId;
    final startDate = line.startDate;
    if (feed == null || tripId == null || startDate == null) return null;
    return (
      feed: feed,
      boardStopId: boarding.id,
      alightStopId: null,
      tripId: tripId,
      startDate: startDate,
      departure: line.departure,
    );
  }

  /// Where to plan from for a rider aboard [line], which left [ride]'s boarding stop:
  /// its trip, and the next stop its vehicle reaches, from the rider's progress along
  /// the trip, or without a [usable] fix, from the timetable. The trip on from the
  /// stop is the one looked up as the ride was boarded, if it's [line]'s, else looked
  /// up now. Throws [GoReplanFailed] when that can't be said.
  Future<RideOrigin> _origin(BoardedLine line, int ride) async {
    final query = _onwardQuery(line, ride);
    if (query == null) throw const GoReplanFailed('the trip is not named');
    final known = _onward;
    final onward =
        known != null &&
            known.ride == ride &&
            known.tripId == query.tripId &&
            known.startDate == query.startDate
        ? known.leg
        : await _source.ride(query: query, access: _access!);
    final next = _nextStop(onward);
    if (next == null) throw const GoReplanFailed('no stop left on the trip');
    return (
      feed: query.feed,
      tripId: query.tripId,
      startDate: query.startDate,
      nextStopId: next.stop.id,
      nextStopArrival: next.arrival,
    );
  }

  /// The next stop [onward]'s vehicle stops at that the rider isn't yet at, as
  /// [stopsLeft] counts them: by a [usable] fix's progress along its line, or else by
  /// the clock. Null when it has passed them all.
  StopVisit? _nextStop(TransitLeg onward) {
    final stops = onward.stops;
    final fix = _lastFix;
    final now = _clock();
    if (fix != null && usable(fix, now)) {
      final along = stopsAlong(onward);
      final at = progressAlong(onward.shape, fix.lat, fix.lng);
      if (along != null && at != null) {
        for (var i = 1; i < stops.length; i++) {
          if (!stops[i].skipped && along[i] - atStopRadius > at.along) {
            return stops[i];
          }
        }
        return null;
      }
    }
    return stops
        .skip(1)
        .where((s) => !s.skipped && s.arrival.isAfter(now))
        .firstOrNull;
  }

  /// Off the ride being ridden, on to what follows it; its line [watch]ed in case the
  /// rider in fact stayed on.
  void _gotOff({bool watch = true}) {
    final chain = _chain!;
    final ride = _ride!;
    _gotOffAt[ride] = _clock();
    if (ride + 1 < chain.rides.length) {
      _transfer(ride + 1);
    } else {
      final legs = chain.journey.legs;
      final after = legs.skip(legs.indexOf(chain.rides[ride].ride) + 1);
      if (after.any((leg) => leg is StreetLeg)) {
        _transfer(null);
      } else {
        _arrive();
      }
    }
    _unwatch();
    if (watch) _watching = ride;
  }

  void _arrive() {
    _reset();
    _state = GoState.arrived;
    _ride = null;
    _leg = null;
    _arrivedAt = _clock();
    _arrived = Timer(arrivedTimeout, () => unawaited(end()));
  }

  bool _atDestination(NavLocation fix) {
    final to = _destination!;
    return metersBetween(fix.lat, fix.lng, to.lat, to.lon) <=
        atStopRadius + fix.horizontalAccuracy;
  }

  /// Clears what the fixes have been counting toward, and the ride's timers.
  void _reset() {
    _progress = null;
    _progressKey = null;
    _arrivedAt = null;
    _carriedPast = false;
    _atStopAt = null;
    _approachDue = false;
    _approachSince = null;
    _boardedLines = [];
    _correctionOffered = false;
    _correctionWanted = false;
    _notices.removeWhere((n) => n is LineCorrection);
    _correctionCheck?.cancel();
    _correctionCheck = null;
  }

  /// The ride's own leg, standing in for that of the departure taken while it isn't
  /// known, when that's on the same route between the same stops, whose runs mostly
  /// stop alike; null for another route's.
  TransitLeg? _standIn(RideChoice choice) =>
      choice.made && choice.departure?.route == null ? choice.ride : null;

  /// Posts the approach alert for the ride being ridden, once, when its reason has held
  /// on two estimates [approachConfirm] apart: the ride's estimated arrival is
  /// [approachLead] or less away, or the rider is past the stop before the alighting
  /// stop, by where they or their vehicle are along the line ([rideTimeline]), whatever
  /// the time says. Never on
  /// a ride that had less than [approachLead] left at boarding ([_approachDue]).
  /// Whether it posted it.
  ///
  /// | Reason | Seen | Then |
  /// |---|---|---|
  /// | holds | first | noted, [_approachSince] |
  /// | holds | [approachConfirm] or more after it was noted | the alert, once for the ride |
  /// | doesn't hold | any | the note dropped |
  bool _checkApproach() {
    final ride = _ride;
    if (_state != GoState.riding ||
        ride == null ||
        !_approachDue ||
        _approached.contains(ride)) {
      _approachSince = null;
      return false;
    }
    final now = _clock();
    final choice = _chain!.rides[ride];
    final arrival = choice.arrival;
    // Past the stop before by where the rider or vehicle is, not by the timetable,
    // which is the time reason again.
    final timeline = choice.arrivalSource == TimeSource.measured
        ? rideTimeline
        : null;
    final nextIsLast =
        timeline != null &&
        timeline.passed > 0 &&
        timeline.ticks.length - timeline.passed == 1;
    final near =
        nextIsLast ||
        (arrival != null && arrival.difference(now) <= approachLead);
    if (!near) {
      _approachSince = null;
      return false;
    }
    final since = _approachSince;
    if (since == null) {
      _approachSince = now;
      return false;
    }
    if (now.difference(since) < approachConfirm) return false;
    _approachSince = null;
    _approached.add(ride);
    _notices.add(ApproachAlert(ride, stop: choice.ride.alighting.stop));
    return true;
  }

  BoardedLine _assumed(RideChoice choice) => assumedLine(choice);

  /// The departure [choice] takes, as a vehicle that left its boarding stop.
  static BoardedLine assumedLine(RideChoice choice) {
    final index = choice.index;
    if (index != null) {
      return BoardedLine.of(choice.departures[index], choice.ride, index);
    }
    final ride = choice.ride;
    return BoardedLine(
      tripId: ride.tripId,
      startDate: ride.startDate,
      departure: choice.departureTime ?? ride.departure,
      serves: true,
      route: ride.route,
      headsign: ride.headsign,
    );
  }

  /// Lists the vehicles that left [ride]'s boarding stop around [boardedAt], and, with
  /// [card], asks whether the rider is on the one assumed if any other did: those the
  /// ride lists at once, then every one the stop's departures have, each saying whether
  /// it lets the rider off at the ride's alighting stop.
  void _offerCorrection(int ride, DateTime boardedAt, {required bool card}) {
    _correctionWanted = card;
    final choice = _chain!.rides[ride];
    final assumed = _assumed(choice);
    _boardedLines = linesAround(choice, boardedAt, assumed: assumed);
    if (card) _showCorrection(ride, assumed);
    final query = linesQuery(choice, boardedAt);
    if (query == null) return;
    final trip = _trip;
    final journeys = _journeys;
    unawaited(() async {
      List<StopLineDeparture> departures;
      try {
        departures = await _source.stopDepartures(
          query: query,
          access: _access!,
        );
      } on Object catch (e) {
        debugPrint('go: lines from the stop: $e');
        return;
      }
      // Another trip, journey or ride since.
      if (trip != _trip || journeys != _journeys || _ride != ride) return;
      if (_state != GoState.riding) return;
      _addLines(ride, choice, assumed, departures);
    }());
  }

  /// The vehicles [choice]'s own departures have leaving its boarding stop within
  /// [lineCorrectionWindow] of [boardedAt], with [assumed], the departure taken, among
  /// them, by departure: what Change line lists at once, before the stop's departures
  /// are looked up ([linesQuery], [withStopLines]).
  static List<BoardedLine> linesAround(
    RideChoice choice,
    DateTime boardedAt, {
    required BoardedLine assumed,
  }) {
    bool around(DateTime at) =>
        at.difference(boardedAt).abs() <= lineCorrectionWindow;
    final lines = [
      for (final (i, d) in choice.departures.indexed)
        if (d.status.runs && around(d.departure))
          BoardedLine.of(d, choice.ride, i),
    ];
    if (lines.any(assumed.sameRun)) return lines;
    return [...lines, assumed]
      ..sort((a, b) => a.departure.compareTo(b.departure));
  }

  /// What to ask for every vehicle that left [choice]'s boarding stop within
  /// [lineCorrectionWindow] of [boardedAt], each saying whether it lets the rider off
  /// at the ride's alighting stop; null when the stop's feed isn't known.
  static StopDeparturesQuery? linesQuery(
    RideChoice choice,
    DateTime boardedAt,
  ) {
    final boarding = choice.ride.boarding.stop;
    final feed = boarding.feed;
    if (feed == null) return null;
    return (
      feed: feed,
      stopId: boarding.id,
      from: boardedAt.subtract(lineCorrectionWindow),
      to: boardedAt.add(lineCorrectionWindow),
      alightStopId: choice.ride.alighting.stop.id,
    );
  }

  /// [lines] with each of [departures], the stop's looked up ([linesQuery]), that runs
  /// and isn't among them already, by departure: one of [choice]'s own departures
  /// outside the window as the ride lists it keeps its place among them.
  static List<BoardedLine> withStopLines(
    RideChoice choice,
    List<BoardedLine> lines,
    Iterable<StopLineDeparture> departures,
  ) {
    final added = [...lines];
    for (final d in departures) {
      if (!d.status.runs) continue;
      final line = BoardedLine.fromStop(d);
      if (added.any(line.sameRun)) continue;
      final own = [
        for (final (i, d) in choice.departures.indexed)
          if (line.sameRun(BoardedLine.of(d, choice.ride, i))) i,
      ];
      added.add(own.isEmpty ? line : line._withIndex(own.first));
    }
    if (added.length == lines.length) return lines;
    return added..sort((a, b) => a.departure.compareTo(b.departure));
  }

  void _addLines(
    int ride,
    RideChoice choice,
    BoardedLine assumed,
    List<StopLineDeparture> departures,
  ) {
    final added = withStopLines(choice, _boardedLines, departures);
    if (identical(added, _boardedLines)) return;
    _boardedLines = added;
    final showing = _notices.whereType<LineCorrection>().firstOrNull;
    if (showing != null) {
      _notices[_notices.indexOf(showing)] = LineCorrection(
        ride,
        assumed: assumed,
        candidates: List.unmodifiable(added),
      );
    } else if (!_correctionOffered && _correctionWanted) {
      _showCorrection(ride, assumed);
    }
    notifyListeners();
  }

  /// Whether the card for the ride being ridden has been shown, so it isn't shown
  /// again once it's gone.
  bool _correctionOffered = false;

  /// Whether the ride being ridden asks about its line with a card: boarding was
  /// noticed, not said.
  bool _correctionWanted = false;

  void _showCorrection(int ride, BoardedLine assumed) {
    if (!_boardedLines.any((l) => !l.sameRun(assumed))) {
      _correctionOffered = false;
      return;
    }
    _correctionOffered = true;
    final notice = LineCorrection(
      ride,
      assumed: assumed,
      candidates: List.unmodifiable(_boardedLines),
    );
    _notices.add(notice);
    _correctionCheck?.cancel();
    _correctionCheck = null;
    final leg = _legRidden(ride);
    final first = leg?.stops.skip(1).where((s) => !s.skipped).firstOrNull;
    if (leg == null || first == null) return;
    final due = first.arrival.add(_shift(ride)).difference(_clock());
    final trip = _trip;
    _correctionCheck = Timer(due.isNegative ? Duration.zero : due, () {
      if (trip == _trip && _passedFirstStop()) notifyListeners();
    });
  }

  /// Takes the card asking about the line away once the rider has passed the first
  /// stop after boarding; says whether it did.
  bool _passedFirstStop() {
    if (!_notices.any((n) => n is LineCorrection)) return false;
    final ride = _ride;
    final left = stopsLeft;
    if (ride == null || left == null) return false;
    final leg = _legRidden(ride)!;
    final served = leg.stops.skip(1).where((s) => !s.skipped).length;
    if (left >= served) return false;
    _notices.removeWhere((n) => n is LineCorrection);
    _correctionCheck?.cancel();
    _correctionCheck = null;
    return true;
  }

  /// Plans the trip again: from where the rider is, or with [line] the vehicle they're
  /// on, from that ride. The trip carries on as it was meanwhile, and if it fails.
  /// The journey that comes is followed at once, or while held ([hold]), once the
  /// last hold is released.
  ///
  /// Only one is asked at a time; with [supersede], one already being asked, or one
  /// waiting on a hold, is dropped, and this one asked instead.
  Future<void> _replan(BoardedLine? line, {bool supersede = false}) async {
    if (_state == GoState.idle || (_replanning && !supersede)) return;
    final asked = ++_replans;
    _pendingJourney = null;
    final trip = _trip;
    final journeys = _journeys;
    final ride = _ride;
    final fix = _lastFix;
    final access = _access!;
    _replanning = true;
    notifyListeners();
    Object? error;
    Journey? journey;
    try {
      if (line != null) {
        journey = await _planner.fromRide(
          from: await _origin(line, ride!),
          to: _destination!,
          access: access,
        );
      } else if (fix == null || !usable(fix, _clock())) {
        error = const GoReplanFailed('no fix');
      } else {
        journey = await _planner.fromHere(
          from: LngLat(fix.lng, fix.lat),
          to: _destination!,
          access: access,
        );
      }
    } on Object catch (e) {
      error = e;
    }
    if (trip != _trip || asked != _replans) return;
    if (journey == null) {
      _replanning = false;
      if (!_movedOn(line, ride, journeys)) {
        _replanError = error ?? const GoReplanFailed('no journey');
        debugPrint('go: replan: $_replanError');
      }
      notifyListeners();
      return;
    }
    final replanned = (
      journey: journey,
      line: line,
      ride: ride,
      journeys: journeys,
    );
    if (_holds > 0) {
      _pendingJourney = replanned;
      return;
    }
    _takeJourney(replanned);
    notifyListeners();
  }

  /// Follows [replanned], a journey planned again, as [start] would, unless the trip
  /// has moved on since it was asked for: arrived, or for one planned from a ride, off
  /// that ride or onto another journey.
  void _takeJourney(_Replanned replanned) {
    _replanning = false;
    final line = replanned.line;
    if (_movedOn(line, replanned.ride, replanned.journeys)) return;
    _replanError = null;
    final journey = replanned.journey;
    final boarded = line == null || journey.rides.isEmpty ? null : 0;
    // Planned from the ride, the rider is still on the vehicle they boarded: when
    // they boarded it carries into the new journey, whose first ride it is.
    final boardedAt = boarded == null || replanned.ride == null
        ? null
        : _boardedAt[replanned.ride!];
    // The rider hasn't left yet if they were waiting to leave: the new journey's
    // walk waits too, while its leave time is ahead. Never entered again otherwise.
    final waiting = _state == GoState.waitingToLeave;
    // Untimed, as [start] has it: only go mode's rules miss a departure.
    _follow(
      ConnectionChain(journey).untimed,
      boarded: boarded,
      boardedAt: boardedAt,
      lines: false,
    );
    // Waiting to leave still, even if the new time to leave has passed: then the
    // time counted down to has come, and [_checkLeave] alerts.
    if (waiting) _waitToLeave(passed: true);
    // Not a change of state for the notices in the line under the bar: the one that
    // says why the trip was planned again stays with the new journey.
    _told = (_state, _ride);
  }

  /// Whether the trip has moved on from a plan asked for with the rider on [ride] of
  /// the journey [journeys] counted, from [line] if it's planned from a ride: it's
  /// arrived, so there's nothing left to follow; or the rider is off that ride, or it's
  /// another journey's.
  bool _movedOn(BoardedLine? line, int? ride, int journeys) =>
      _state == GoState.arrived ||
      (line != null &&
          (_state != GoState.riding || _ride != ride || _journeys != journeys));

  /// Back to idle, letting go of everything the trip held.
  Future<void> _stop() {
    _trip++;
    _reset();
    _state = GoState.idle;
    _chain = null;
    _ride = null;
    _leg = null;
    _destination = null;
    _startedAt = null;
    _arrivedAt = null;
    _told = null;
    _toldInLine = {};
    _watching = null;
    _past = 0;
    _prompted.clear();
    _tightPosted.clear();
    _leavePosted.clear();
    _cancelLeaveTimer();
    _lastFix = null;
    _notices.clear();
    _approached.clear();
    _replanning = false;
    _replanError = null;
    _pendingJourney = null;
    _correctionOffered = false;
    _arrived?.cancel();
    _arrived = null;
    _correctionCheck?.cancel();
    _correctionCheck = null;
    _refresher?.cancel();
    _refresher = null;
    _estimator?.cancel();
    _estimator = null;
    _gotOffAt.clear();
    _boardedAt.clear();
    _approachSince = null;
    _refreshes++;
    _legs.follow(_refreshes, null, _access!);
    _lists.forget();
    _listsTaken = _lists.revision;
    _fetched = [];
    _laterLookups.clear();
    _lookupsPending = false;
    _onward = null;
    _onwardAsked = null;
    _access = null;
    _activity = null;
    final fixes = _fixes;
    _fixes = null;
    return fixes?.cancel() ?? Future.value();
  }

  @override
  void dispose() {
    if (_state != GoState.idle) unawaited(_stop());
    _legs
      ..removeListener(_lookedUp)
      ..dispose();
    _lists
      ..removeListener(_lookedUp)
      ..dispose();
    super.dispose();
  }
}

/// A journey planned again, with what it was asked from: the ride the rider was on
/// ([GoController.ride]), the journey that was ([GoController]'s count of them), and
/// the vehicle it was planned from, if it was planned from a ride.
typedef _Replanned = ({
  Journey journey,
  BoardedLine? line,
  int? ride,
  int journeys,
});

/// Which departure that left a look further ahead is for: of which journey followed
/// (`GoController`'s count of them), which ride, and which run.
typedef _LaterKey = ({int journey, int ride, String run});

/// What a look further ahead says for now ([GoController._later]).
sealed class _LaterAnswer {
  const _LaterAnswer();
}

/// It's being looked up: nothing is said yet.
final class _LaterLooking extends _LaterAnswer {
  const _LaterLooking();
}

/// It couldn't be looked up: whether more run that day isn't known.
final class _LaterUnknown extends _LaterAnswer {
  const _LaterUnknown();
}

/// It answered: [departure], the next of the line, or null with none that day.
final class _LaterFound extends _LaterAnswer {
  const _LaterFound(this.departure);

  final StopDeparture? departure;
}

/// A look further ahead for the next of a line ([GoController.left]).
class _Later {
  _Later(this.choice, this.leaves) : from = leaves;

  /// The ride, and when its departure left.
  final RideChoice choice;
  final DateTime leaves;

  /// From when it looks.
  DateTime from;

  /// Whether it's being looked up.
  bool looking = false;

  /// Whether the last lookup failed: only that the departure left is shown, and each
  /// refresh asks again.
  bool failed = false;

  /// What it found, by departure: empty for none that day; null until it answers,
  /// and after it fails. A lookup on from the last found keeps it until it answers.
  List<StopDeparture>? found;
}
