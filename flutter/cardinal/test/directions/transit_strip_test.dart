import 'package:cardinal/directions/journey_list.dart';
import 'package:cardinal/directions/option_row.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_transit.dart';

void main() {
  Future<int Function()> pumpStrip(
    WidgetTester tester, {
    required double textScale,
    TransitAccess access = TransitAccess.walking,
    bool refreshable = true,
  }) async {
    var taps = 0;
    await tester.pumpWidget(
      MaterialApp(
        theme: appTheme(Brightness.light, platform: TargetPlatform.android),
        home: MediaQuery(
          data: MediaQueryData(textScaler: TextScaler.linear(textScale)),
          child: Scaffold(
            body: Align(
              alignment: Alignment.topLeft,
              child: SizedBox(
                width: 400,
                child: TransitStrip(
                  // One of its two feeds is live: it can be refreshed.
                  plan: fakePlan(journeys: 2),
                  axis: null,
                  access: access,
                  onAccess: (_) {},
                  onRefresh: refreshable ? () => taps++ : null,
                ),
              ),
            ),
          ),
        ),
      ),
    );
    return () => taps;
  }

  testWidgets('with the status on a line to itself, it is as tall to tap '
      'as the control, and as tall when it cannot be tapped', (tester) async {
    final taps = await pumpStrip(tester, textScale: roomyTextScale);
    final metrics = OptionRowMetrics.of(
      tester.element(find.byType(TransitStrip)),
    );
    expect(metrics.roomy, isTrue);
    final control = tester.getRect(find.text('Walking to stops'));
    final status = tester.getRect(find.text('Live times from 1 of 2 feeds'));
    // Under the status's text, above the control's box.
    final strip = tester.getTopLeft(find.byType(TransitStrip));
    expect(status.bottom + 2, lessThan(strip.dy + 36));
    await tester.tapAt(Offset(status.left + 4, status.bottom + 2));
    expect(taps(), 1);
    final tappable = control.top;
    await pumpStrip(tester, textScale: roomyTextScale, refreshable: false);
    expect(tester.getRect(find.text('Walking to stops')).top, tappable);
  });

  testWidgets('beside the control, taps anywhere down the line reach the '
      'status', (tester) async {
    final taps = await pumpStrip(tester, textScale: 1);
    final strip = tester.getRect(find.byType(TransitStrip));
    final status = tester.getRect(find.text('Live times from 1 of 2 feeds'));
    await tester.tapAt(Offset(status.left + 4, strip.top + 2));
    expect(taps(), 1);
  });
}
