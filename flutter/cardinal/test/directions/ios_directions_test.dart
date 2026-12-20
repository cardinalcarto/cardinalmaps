import 'package:cardinal/directions/journey_list.dart';
import 'package:cardinal/directions/option_row.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoIcons;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'picker_harness.dart';

void main() {
  test('the scroll edge protects the tabs and recedes into the footer', () {
    double depth(double aboveFooter) => heldScrollEdgeDepth(
      aboveFooter: aboveFooter,
      pastHeader: aboveFooter - 180,
      headerGap: 10,
    );

    expect(depth(215), 30);
    expect(depth(185), 15);
    expect(depth(180), 10);
    expect(depth(175), 15);
    expect(depth(90), 30);
    expect(depth(8), 8);
    expect(depth(0), 0);
    expect(depth(-5), 0);
  });

  testWidgets(
    'Switching to transit lifts a low sheet just enough for its controls',
    (tester) async {
      await Picker().open(tester, platform: TargetPlatform.iOS);
      await moveTo(tester, headerAnchor);
      final sheet = sheetOf(tester);
      final header = sheet.extent;
      await showMode(tester, TravelMode.transit);
      final strip = tester.getRect(find.byType(TransitStrip));
      expect(sheet.extent, closeTo(header + strip.height, 0.1));
      expect(find.text('Walking to stops').hitTestable(), findsOneWidget);
      expect(
        find.byIcon(CupertinoIcons.chevron_down).hitTestable(),
        findsOneWidget,
      );

      await moveTo(tester, const SheetAnchor.full());
      final full = sheet.extent;
      await showMode(tester, TravelMode.driving);
      await showMode(tester, TravelMode.transit);
      expect(sheet.extent, full);
    },
  );

  testWidgets('Close and Swap align with the centers of From and To', (
    tester,
  ) async {
    await Picker().open(tester, platform: TargetPlatform.iOS);
    double center(Finder finder) => tester.getCenter(finder).dy;
    expect(
      center(find.byIcon(CupertinoIcons.xmark)),
      closeTo(center(find.text('From')), 1),
    );
    expect(
      center(find.byIcon(CupertinoIcons.arrow_up_arrow_down)),
      closeTo(center(find.text('To')), 1),
    );
  });
}
