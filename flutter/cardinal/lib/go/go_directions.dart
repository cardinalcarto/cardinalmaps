/// Turn-by-turn for the legs on the streets of the trip go mode follows: started from
/// Directions on a leg's row, or the Android notification's, and closed as go mode
/// takes the rider past that leg.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:go_router/go_router.dart';

import '../directions/route_source.dart';
import '../directions/transit_plan.dart';
import '../navigation/navigation_controller.dart';
import '../routes.dart';
import '../store/store.dart' show LngLat;
import 'go_controller.dart';
import 'go_start.dart';

/// Turn-by-turn ([navigation]) for a leg on the streets of [go]'s trip, routed by
/// [routes].
///
/// | In | When | Then |
/// |---|---|---|
/// | none | [start] for the street leg the rider is on (transferring, or waiting to leave for it) | turn-by-turn from where the rider is (or, with no usable fix, the leg's start) to the leg's end, the leg remembered |
/// | turn-by-turn for a leg | go mode takes the rider past it: at the next ride's boarding stop (`atStop`, waiting), on board, at the destination, or ended | turn-by-turn ended, so its screen closes back to go mode's |
/// | turn-by-turn for a leg | the journey followed changes (planned again) | the leg forgotten: turn-by-turn goes on to where it was going, as it would without go mode |
/// | turn-by-turn for a leg | turn-by-turn ends otherwise | the leg forgotten |
///
/// Go mode's own rule for reaching a stop (`atStop`, within `atStopRadius`) is the one
/// that closes turn-by-turn, so the two never disagree about whether the rider is
/// there: navigation's own arrival, which waits for the rider to say they're done,
/// never holds go mode's screen back.
class GoDirections {
  GoDirections({
    required this.go,
    required this.navigation,
    required this.routes,
  }) {
    go.addListener(_goChanged);
    navigation.addListener(_navigationChanged);
  }

  final GoController go;
  final NavigationController navigation;
  final RouteSource routes;

  /// The street leg turn-by-turn runs for, by its index in the journey followed; null
  /// when it runs for none of go mode's.
  int? get leg => _leg;
  int? _leg;
  Journey? _journey;

  /// A street leg whose turn-by-turn was asked for from outside go mode's screen, as
  /// from the Android notification's Directions, by its index, for go mode's screen to
  /// open as its own Directions does; null when none is waiting.
  final asked = ValueNotifier<int?>(null);

  /// Starts turn-by-turn for street leg [index] of the journey followed, the one the
  /// rider is on, from where they are, or the leg's start, to its end. Where they are
  /// is a fix go mode's rules would read ([GoController.usableFix]): an old one, from
  /// before fixes stopped, says where they were.
  ///
  /// Completes with whether it started: not with no trip, for a leg the rider isn't
  /// on (from where they are, a later leg's way would skip the rides before it),
  /// nothing to route between, turn-by-turn already running, or no way found. What
  /// routing throws is passed on.
  Future<bool> start(int index) async {
    final chain = go.chain;
    if (chain == null ||
        (go.state != GoState.transferring &&
            go.state != GoState.waitingToLeave) ||
        go.leg != index ||
        navigation.state != NavigationState.idle) {
      return false;
    }
    final legs = chain.journey.legs;
    if (index >= legs.length || legs[index] is! StreetLeg) return false;
    final leg = legs[index] as StreetLeg;
    final shape = leg.shape;
    final fix = go.usableFix;
    final end = leg.to?.point ?? (shape.isEmpty ? null : shape.last);
    final start = shape.isEmpty ? leg.from?.point : shape.first;
    final from = fix != null
        ? LngLat(fix.lng, fix.lat)
        : start == null
        ? null
        : LngLat(start.lng, start.lat);
    final to = end != null
        ? LngLat(end.lng, end.lat)
        : index == legs.length - 1
        ? go.destination
        : null;
    if (from == null || to == null) return false;
    final mode = leg.mode == 'cycling'
        ? TravelMode.cycling
        : TravelMode.walking;
    final wheelchair = leg.mode == 'wheelchair';
    final found = await routes.routes(
      mode: mode,
      wheelchair: wheelchair,
      from: from,
      to: to,
    );
    // The trip moved on while the way was found.
    if (found.isEmpty ||
        go.chain?.journey != chain.journey ||
        _past(index) ||
        navigation.state != NavigationState.idle) {
      return false;
    }
    navigation.start(
      route: found.first,
      mode: mode,
      wheelchair: wheelchair,
      destinationName: leg.to?.name ?? go.destinationName,
    );
    _leg = index;
    _journey = chain.journey;
    return true;
  }

  /// Whether go mode has taken the rider past leg [index] of the journey followed.
  bool _past(int index) {
    final chain = go.chain;
    if (chain == null) return true;
    final legs = chain.journey.legs;
    final ride = go.ride;
    final at = switch (go.state) {
      GoState.idle || GoState.arrived => legs.length,
      GoState.transferring || GoState.waitingToLeave => go.leg,
      GoState.waiting || GoState.riding =>
        ride == null ? null : legs.indexOf(chain.rides[ride].ride),
    };
    return at != null && at > index;
  }

  void _goChanged() {
    final leg = _leg;
    if (leg == null) return;
    if (go.state != GoState.idle && go.chain?.journey != _journey) {
      _forget();
      return;
    }
    if (!_past(leg)) return;
    _forget();
    if (navigation.state != NavigationState.idle) unawaited(navigation.end());
  }

  void _navigationChanged() {
    if (navigation.state == NavigationState.idle) _forget();
  }

  void _forget() {
    _leg = null;
    _journey = null;
  }

  void dispose() {
    go.removeListener(_goChanged);
    navigation.removeListener(_navigationChanged);
    asked.dispose();
  }
}

/// Opens turn-by-turn for the leg on the streets go mode's rider is on, from wherever
/// the app is, as Directions on that leg's row does: go mode's screen shown
/// ([showGoScreen]), and its Directions asked for ([GoDirections.asked]). Turn-by-turn
/// for that leg already showing stays as it is. With no leg on the streets under way,
/// go mode's screen alone.
void openGoDirections(GoRouter router, GoDirections directions) {
  final go = directions.go;
  final leg =
      go.state == GoState.transferring || go.state == GoState.waitingToLeave
      ? go.leg
      : null;
  if (leg == null) {
    showGoScreen(router);
    return;
  }
  if (directions.leg == leg && _path(router) == goNavigationLocation) return;
  showGoScreen(router);
  directions.asked.value = leg;
}

String? _path(GoRouter router) {
  try {
    return router.state.uri.path;
  } on Object {
    return null;
  }
}
