import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/directions/transit_sheet.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  group('readableTextColor', () {
    test("keeps the feed's when it reads", () {
      expect(readableTextColor('005DAA', 'ffffff'), 'FFFFFF');
      expect(readableTextColor('FDB71A', '000000'), '000000');
    });

    test("overrides the feed's when it doesn't", () {
      // White on a yellow badge, as the Live Activity showed it.
      expect(readableTextColor('F0B840', 'FFFFFF'), '000000');
      expect(readableTextColor('1A1A1A', '333333'), 'FFFFFF');
    });

    test("overrides an agency's own pair when it falls short", () {
      // White on a mid blue: 2.9:1, a common agency look.
      expect(readableTextColor('3AA0D8', 'FFFFFF'), '000000');
    });

    test("without the feed's, white where it reads, else black", () {
      expect(readableTextColor('005DAA', null), 'FFFFFF');
      // Orange: white still reads, as badges have had it.
      expect(readableTextColor('E66B21', null), 'FFFFFF');
      // A light blue, luminance about 0.31: white is under 3:1.
      expect(readableTextColor('00A0DF', null), '000000');
      expect(readableTextColor('F0B840', null), '000000');
      expect(readableTextColor('005DAA', 'nope'), 'FFFFFF');
    });

    test('leaves it alone without a color', () {
      expect(readableTextColor(null, 'FFFFFF'), 'FFFFFF');
      expect(readableTextColor(null, null), isNull);
    });
  });

  test("a route's colors are RRGGBB however the feed writes them", () {
    final route = TransitRoute.fromJson({
      'route_id': '5',
      'color': ' #f0b840',
      'text_color': 'FFF',
    });
    expect(route.color, 'F0B840');
    expect(route.textColor, isNull);
  });
}
