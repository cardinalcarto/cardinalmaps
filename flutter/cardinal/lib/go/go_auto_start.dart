/// Go mode's auto-start: Trip details noticing that the rider boarded one of its
/// journey's rides, and asking whether to start go mode riding it (the boarding
/// dialog).
library;

import 'dart:async';

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:material_ui/material_ui.dart';
import 'package:routing/routing.dart' show NavLocation;

import '../directions/connections.dart';
import '../directions/followed_journey.dart';
import '../directions/route_source.dart';
import '../directions/transit_plan.dart';
import '../navigation/location_activity.dart';
import '../routes.dart';
import 'go_controller.dart';
import 'go_prompts.dart';
import 'go_scope.dart';
import 'go_signals.dart';
import 'go_start.dart';

/// A ride of a journey the rider boarded, by its index among the chain's rides, and
/// when: the last fix at its boarding stop.
typedef Boarding = ({int ride, DateTime at});

/// Notices, from fixes, that the rider boarded one of a journey's rides, by go mode's
/// own rule ([pastBoardingStop]): at a boarding stop of the journey, the first ride's
/// or any later one's ([atStop]), and then on that ride's line more than
/// [boardedDistance] past the stop along it, at any speed. There is no time or
/// real-time guard.
class BoardingWatch {
  /// When a fix last put the rider at each ride's boarding stop, by ride, with the
  /// stop, so a ride whose stop changed with a newer plan starts over.
  final _atStop = <int, ({String stop, DateTime at})>{};

  /// Takes [fix], at [now], for [chain]'s rides, [legOf] giving the leg looked up of
  /// the departure a ride takes, if any: the boarding, if the rider boarded one.
  Boarding? take(
    NavLocation fix,
    ConnectionChain chain,
    TransitLeg? Function(RideChoice choice) legOf,
    DateTime now,
  ) {
    if (!usable(fix, now)) return null;
    for (final (i, choice) in chain.rides.indexed) {
      final stop = choice.ride.boarding.stop;
      final was = _atStop[i];
      if (was != null && was.stop == stop.id) {
        final leg = choice.legTaken(legOf(choice)) ?? choice.ride;
        if (pastBoardingStop(leg, fix)) return (ride: i, at: was.at);
      }
    }
    for (final (i, choice) in chain.rides.indexed) {
      final stop = choice.ride.boarding.stop;
      if (atStop(fix, stop)) _atStop[i] = (stop: stop.id, at: fixTime(fix));
    }
    return null;
  }

  /// Forgets the stops the rider was at.
  void reset() => _atStop.clear();
}

/// Over Trip details for [journey]: while it shows, with go mode idle, takes the
/// app's fixes in the foreground ([GoController.fixes], never with the screen off, so
/// no foreground service or background location before Go), and once the rider
/// boards one of its rides ([BoardingWatch]), asks "Looks like you boarded the 44"
/// ([showBoardedDialog]).
///
/// | In | When | Then |
/// |---|---|---|
/// | watching: Trip details showing (no page over it, the app in front), go mode idle, not declined this session | the rider boards a ride of the journey | fixes let go of; the dialog, on the departure boarded as go mode picks it ([boardedDeparture]) |
/// | watching | a page covers Trip details (one of the sheet's, or one over the sheet, as Settings is), the app goes to the background, go mode starts, or the journey is closed | fixes let go of, until it's watching again; nothing is remembered of stops the rider was at |
/// | the dialog | Go | go mode started riding that departure, the rest re-timed, its screen in place of directions and Trip details ([startGo]); no "On the 44?" card |
/// | the dialog | Change line | the Change line sheet ([showChangeLine]), with every vehicle that left the stop around then |
/// | the sheet | a line picked | go mode started riding it, if it's one of the ride's departures, whatever the departures chosen before it ([ConnectionChain.board]); otherwise riding the departure boarded, and planned again from the line picked ([GoController.correctLine]) |
/// | the dialog or the sheet | backed out | not shown again this session, for any journey ([GoController.autoStartDeclined]) |
class GoAutoStart extends StatefulWidget {
  const GoAutoStart({super.key, required this.journey, required this.child});

  final FollowedJourney journey;
  final Widget child;

  @override
  State<GoAutoStart> createState() => _GoAutoStartState();
}

class _GoAutoStartState extends State<GoAutoStart> with RouteAware {
  /// How long Change line waits for the stop's departures before showing the ride's
  /// own around the boarding time without them.
  static const _linesWait = Duration(seconds: 2);

  GoController? _go;
  late DateTime Function() _clock;
  late TransitSource _transit;
  ModalRoute<Object?>? _route;

  final _watch = BoardingWatch();
  StreamSubscription<NavLocation>? _fixes;

  /// Whether the app is in front.
  bool _appShown = true;

  /// Whether a page of the sheet covers Trip details.
  bool _covered = false;

  /// Whether Trip details' tickers run: not while a page of the root navigator
  /// covers the sheet and its pages, as Settings does, which the sheet's own pages
  /// aren't told of.
  ValueListenable<TickerModeData>? _shown;

  /// Whether the dialog or the sheet after it is showing.
  bool _asking = false;

  late final AppLifecycleListener _lifecycle = AppLifecycleListener(
    onShow: () {
      _appShown = true;
      _update();
    },
    onHide: () {
      _appShown = false;
      _update();
    },
  );

  @override
  void initState() {
    super.initState();
    widget.journey.addListener(_update);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final directions = DirectionsScope.of(context);
    _clock = directions.clock;
    _transit = directions.transit;
    final go = GoScope.maybeOf(context)?.controller;
    if (go != _go) {
      _go?.removeListener(_update);
      _go = go?..addListener(_update);
    }
    final route = ModalRoute.of(context);
    if (route != _route) {
      sheetPages.unsubscribe(this);
      if (route is PageRoute<Object?>) sheetPages.subscribe(this, route);
      _route = route;
    }
    final shown = TickerMode.getValuesNotifier(context);
    if (shown != _shown) {
      _shown?.removeListener(_update);
      _shown = shown..addListener(_update);
    }
    _appShown = switch (WidgetsBinding.instance.lifecycleState) {
      AppLifecycleState.hidden ||
      AppLifecycleState.paused ||
      AppLifecycleState.detached => false,
      _ => true,
    };
    _lifecycle;
    _update();
  }

  @override
  void didUpdateWidget(GoAutoStart oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.journey != widget.journey) {
      oldWidget.journey.removeListener(_update);
      widget.journey.addListener(_update);
      _watch.reset();
      _update();
    }
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    sheetPages.unsubscribe(this);
    _shown?.removeListener(_update);
    _go?.removeListener(_update);
    widget.journey.removeListener(_update);
    _stop();
    super.dispose();
  }

  @override
  void didPushNext() {
    _covered = true;
    _update();
  }

  @override
  void didPopNext() {
    _covered = false;
    _update();
  }

  bool get _watching {
    final go = _go;
    return go != null &&
        _appShown &&
        !_covered &&
        (_shown?.value.enabled ?? true) &&
        !_asking &&
        go.state == GoState.idle &&
        !go.autoStartDeclined &&
        !widget.journey.closed;
  }

  /// Takes fixes while watching, and lets go of them otherwise.
  void _update() {
    if (!mounted) return;
    if (_watching) {
      // Walking: the activity that assumes least of where the device can go.
      _fixes ??= _go!.fixes
          .fixes(LocationActivity.walking)
          .listen(
            _onFix,
            // No auto-start without fixes; Go is still there.
            onError: (Object error) => debugPrint('go auto-start: $error'),
          );
    } else {
      _stop();
    }
  }

  void _stop() {
    final fixes = _fixes;
    _fixes = null;
    if (fixes != null) unawaited(fixes.cancel());
    _watch.reset();
  }

  void _onFix(NavLocation fix) {
    if (!_watching) return;
    final journey = widget.journey;
    final boarding = _watch.take(
      fix,
      journey.chain,
      (choice) => journey.legs.legOf(choice, journey.access),
      _clock(),
    );
    if (boarding == null) return;
    _asking = true;
    _stop();
    unawaited(_ask(boarding, fix));
  }

  /// Asks whether the rider boarded, then starts go mode as they answer.
  Future<void> _ask(Boarding boarding, NavLocation fix) async {
    try {
      await _answer(boarding, fix);
    } finally {
      _asking = false;
      _update();
    }
  }

  Future<void> _answer(Boarding boarding, NavLocation fix) async {
    final go = _go!;
    final journey = widget.journey;
    final ride = boarding.ride;
    // Without the time: the departure boarded has left by the clock, which Trip
    // details may have moved its ride off already.
    var chain = journey.chain.untimed;
    final before = chain.rides[ride];
    final pick = boardedDeparture(
      before,
      taken: before.legTaken(journey.legs.legOf(before, journey.access)),
      at: boarding.at,
      now: _clock(),
    );
    // Taken whatever the departures chosen before it say: the rider is on it.
    if (pick != null) chain = chain.board(ride, pick);
    final choice = chain.rides[ride];
    final offset = choice.ride.boarding.utcOffset;
    final answer = await showBoardedDialog(
      context,
      choice: choice,
      utcOffset: offset,
    );
    if (!mounted || !_stillWanted) return;
    switch (answer) {
      case null:
        go.autoStartDeclined = true;
      case BoardedAnswer.go:
        await _start(chain, boarding, fix);
      case BoardedAnswer.changeLine:
        final assumed = GoController.assumedLine(choice);
        var lines = GoController.linesAround(
          choice,
          boarding.at,
          assumed: assumed,
        );
        final query = GoController.linesQuery(choice, boarding.at);
        if (query != null) {
          try {
            lines = GoController.withStopLines(
              choice,
              lines,
              await _transit
                  .stopDepartures(query: query, access: journey.access)
                  // On the device it's quick; the sheet doesn't wait long for it.
                  .timeout(_linesWait),
            );
          } on Object catch (e) {
            // The ride's own departures around then still say most of it.
            debugPrint('go auto-start: lines from the stop: $e');
          }
          if (!mounted || !_stillWanted) return;
        }
        final line = await showChangeLine(
          context,
          lines: lines,
          assumed: assumed,
          stop: choice.ride.boarding.stop,
          alighting: choice.ride.alighting.stop,
          around: boarding.at,
          utcOffset: offset,
        );
        if (!mounted || !_stillWanted) return;
        if (line == null) {
          go.autoStartDeclined = true;
          return;
        }
        final index = line.index;
        final onIt = index == null ? chain : chain.board(ride, index);
        if (!identical(onIt, chain)) {
          await _start(onIt, boarding, fix);
          return;
        }
        // It doesn't go to the alighting stop: riding the departure boarded,
        // planned again from the line picked.
        await _start(chain, boarding, fix);
        unawaited(go.correctLine(line));
    }
  }

  /// Whether the answer still applies: go mode idle, the journey open.
  bool get _stillWanted => _go?.state == GoState.idle && !widget.journey.closed;

  Future<void> _start(
    ConnectionChain chain,
    Boarding boarding,
    NavLocation fix,
  ) async {
    final journey = widget.journey;
    await startGo(
      context,
      chain: chain,
      destination: journey.to.point,
      access: journey.access,
      startName: journey.from.label,
      destinationName: journey.to.label,
      boarded: boarding.ride,
      boardedAt: boarding.at,
      at: fix,
    );
  }

  @override
  Widget build(BuildContext context) => widget.child;
}
