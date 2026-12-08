import 'package:cardinal/directions/journey_list.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:flutter_test/flutter_test.dart';

TransitPlan feeds(int applied, int reported) => TransitPlan(
  journeys: const [],
  realtime: RealtimeLevel.degraded,
  feedsApplied: applied,
  feedsReported: reported,
);

void main() {
  test('offline, stale or missing feeds are told of, and can be refreshed', () {
    String say(TransitPlan plan) {
      final s = realtimeSummary(plan, offlineMode: true);
      return '${s.text} ${s.live} ${s.refreshable}';
    }

    expect(say(feeds(0, 0)), 'Scheduled times false false');
    expect(say(feeds(0, 2)), 'Live data out of date false true');
    expect(say(feeds(1, 2)), 'Live times from 1 of 2 feeds true true');
    expect(say(feeds(2, 2)), 'Live times true false');
  });

  test('online, only whether times are live is told, and never refreshed', () {
    String say(TransitPlan plan) {
      final s = realtimeSummary(plan, offlineMode: false);
      return '${s.text} ${s.live} ${s.refreshable}';
    }

    expect(say(feeds(0, 0)), 'Scheduled times false false');
    expect(say(feeds(0, 2)), 'Scheduled times false false');
    expect(say(feeds(1, 2)), 'Live times true false');
    expect(say(feeds(2, 2)), 'Live times true false');
  });
}
