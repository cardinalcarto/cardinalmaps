import 'package:flutter/foundation.dart';
import 'package:routing/routing.dart';

import '../directions/route_source.dart';

/// How far back the fixes matched with each new one go.
///
/// A fix alone can't tell two roads 15 m apart; the fixes before it can, since only one
/// of the roads goes where they went. That holds only while some of them were moving: a
/// car standing at a light gives fixes that wander around one spot, and once the window
/// holds nothing else the match can settle on a turn lane or a ramp beside it, which
/// reads as leaving the route. In simulated stops beside turn lanes and ramps over
/// Seattle's tiles that began about when the stop outlasted the window, and not before,
/// whatever the window's length (`window_stop_grid` in the routing library), so the
/// window is as long as the longest stop it should ride out: 300 s is longer than most
/// red lights.
///
/// A stop longer than this (a drawbridge, a train, a ferry queue) can still do it: an
/// open item.
///
/// A match's time grows with the window: at 300 s it is four to seven times a 30 s
/// window's, 6 to 13 ms at the 95th percentile on a desktop (`window_cost` in the routing
/// library). It hasn't been measured on a phone.
const matchWindow = Duration(seconds: 300);

/// The most fixes matched together: a second's apart over [matchWindow], as phones give
/// them while navigating, so a location service that gives them faster doesn't make each
/// match take longer.
const maxMatchFixes = 300;

/// How long fixes may stop before the window starts over.
///
/// After a tunnel, or with the phone's location off for a while, the fixes before the gap
/// say nothing about the road you're on now, and the matcher would route between the two
/// sides of the gap to join them.
const matchGap = Duration(seconds: 10);

/// Matches recent fixes to the roads, and reads routes from the same roads, so tests can
/// fake it.
abstract class RoadMatcher {
  /// Where on the roads the last of [fixes] (oldest first) was, matched together with
  /// those before it, for a trip traveling by [mode], by wheelchair if [mode] is walking
  /// and [wheelchair] is set; null if it couldn't be matched. Never throws.
  Future<MatchedPosition?> match(
    NavigationMode mode,
    List<NavLocation> fixes, {
    required bool wheelchair,
  });

  /// What the roads say of [route], traveled as for [match]: its edges and the ways off
  /// it, for the navigation session's off-route estimate. Null when there are no roads to
  /// read it from, or they can't place the route. Throws what reading them throws.
  Future<RouteContext?> routeContext(
    NavigableRoute route,
    NavigationMode mode, {
    required bool wheelchair,
  });
}

/// [RoadMatcher] over the offline area's streets, with the area's router.
class OfflineRoadMatcher implements RoadMatcher {
  OfflineRoadMatcher(this._area);

  final OfflineAreaSource _area;

  @override
  Future<MatchedPosition?> match(
    NavigationMode mode,
    List<NavLocation> fixes, {
    required bool wheelchair,
  }) async {
    try {
      final area = await _area();
      if (area == null) return null;
      return await area.useRouter(
        (router) => router.matchPosition(
          mode: mode,
          wheelchair: wheelchair,
          fixes: fixes,
        ),
      );
    } on Object catch (e) {
      debugPrint('navigation: match: $e');
      return null;
    }
  }

  @override
  Future<RouteContext?> routeContext(
    NavigableRoute route,
    NavigationMode mode, {
    required bool wheelchair,
  }) async {
    final area = await _area();
    if (area == null) return null;
    return area.useRouter(
      (router) =>
          router.routeContext(route: route, mode: mode, wheelchair: wheelchair),
    );
  }
}

/// The recent fixes, which each new one is matched with: those within [matchWindow] of
/// the newest, at most [maxMatchFixes], starting over after a [matchGap].
class MatchWindow {
  final _fixes = <NavLocation>[];

  /// The fixes in the window, oldest first.
  List<NavLocation> get fixes => List.unmodifiable(_fixes);

  void add(NavLocation fix) {
    final at = fix.timestampMs.toInt();
    if (_fixes.isNotEmpty &&
        at - _fixes.last.timestampMs.toInt() > matchGap.inMilliseconds) {
      _fixes.clear();
    }
    _fixes.add(fix);
    _fixes.removeWhere(
      (old) => at - old.timestampMs.toInt() > matchWindow.inMilliseconds,
    );
    if (_fixes.length > maxMatchFixes) {
      _fixes.removeRange(0, _fixes.length - maxMatchFixes);
    }
  }

  void clear() => _fixes.clear();
}
