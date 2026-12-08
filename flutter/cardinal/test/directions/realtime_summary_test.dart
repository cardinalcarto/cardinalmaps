import 'package:cardinal/directions/journey_list.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:flutter_test/flutter_test.dart';

TransitPlan feeds(int applied, int reported, {required bool onDevice}) =>
    TransitPlan(
      onDevice: onDevice,
      journeys: const [],
      realtime: RealtimeLevel.degraded,
      feedsApplied: applied,
      feedsReported: reported,
    );

void main() {
  test(
    'a device plan tells of stale or missing feeds, and can be refreshed',
    () {
      String say(TransitPlan plan) {
        final s = realtimeSummary(plan);
        return '${s.text} ${s.live} ${s.refreshable}';
      }

      expect(say(feeds(0, 0, onDevice: true)), 'Scheduled times false false');
      expect(
        say(feeds(0, 2, onDevice: true)),
        'Live data out of date false true',
      );
      expect(
        say(feeds(1, 2, onDevice: true)),
        'Live times from 1 of 2 feeds true true',
      );
      expect(say(feeds(2, 2, onDevice: true)), 'Live times true false');
    },
  );

  test("a server's plan tells only whether times are live, and is never "
      'refreshed', () {
    String say(TransitPlan plan) {
      final s = realtimeSummary(plan);
      return '${s.text} ${s.live} ${s.refreshable}';
    }

    expect(say(feeds(0, 0, onDevice: false)), 'Scheduled times false false');
    expect(say(feeds(0, 2, onDevice: false)), 'Scheduled times false false');
    expect(say(feeds(1, 2, onDevice: false)), 'Live times true false');
    expect(say(feeds(2, 2, onDevice: false)), 'Live times true false');
  });
}
