import 'package:flutter/foundation.dart';
import 'package:routing/routing.dart';

import '../directions/route_source.dart';

/// Keep the approach to a stop in view. Once only stationary fixes remain,
/// GPS drift can put the car on an adjacent ramp or turn lane.
const matchWindow = Duration(seconds: 300);

/// Keep recent turns in detail. At 1 Hz this gives 20 recent fixes plus 56
/// older samples. See crates/nav_replay/match-window.md.
const _recentWindow = Duration(seconds: 20);
const _sampleInterval = Duration(seconds: 5);

/// Safety bound for unusually fast streams and repeated timestamps.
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
    // Keep the first arrival in each older clock interval. Anchoring to
    // timestamps keeps the samples stable as the window slides.
    final sampled = <int>{};
    _fixes.removeWhere((old) {
      final time = old.timestampMs.toInt();
      final age = at - time;
      if (age >= matchWindow.inMilliseconds) return true;
      if (age < _recentWindow.inMilliseconds) return false;
      return !sampled.add(time ~/ _sampleInterval.inMilliseconds);
    });
    if (_fixes.length > maxMatchFixes) {
      _fixes.removeRange(0, _fixes.length - maxMatchFixes);
    }
  }

  void clear() => _fixes.clear();
}
