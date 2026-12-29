import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_map.dart';

/// The headway style's credits, as the map gives them.
const styleCredits =
    '<a href="https://github.com/headwaymaps/headway">Map style &copy; Headway '
    'authors</a> <a href="https://openmaptiles.org/">&copy; OpenMapTiles</a> '
    '<a href="https://www.openstreetmap.org/copyright">&copy; OpenStreetMap '
    'contributors</a>';

/// The map's credits, including the links as rendered.
InlineSpan shownCredits(WidgetTester tester) => tester
    .widget<RichText>(
      find.byWidgetPredicate(
        (w) => w is RichText && w.text.toPlainText().contains('OpenMapTiles'),
      ),
    )
    .text;

void main() {
  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    testWidgets('${platform.name}: the map links only the style credits', (
      tester,
    ) async {
      final map = FakeMap()..attributions.value = [styleCredits];
      await pumpFakeApp(
        tester,
        map: map,
        attribution: true,
        platform: platform,
      );
      final credits = shownCredits(tester);
      expect(
        credits.toPlainText(),
        'Map style © Headway authors © OpenMapTiles © OpenStreetMap '
        'contributors',
      );
      final opened = <String>[];
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('plugins.flutter.io/url_launcher'),
        (call) async {
          opened.add(call.arguments['url'] as String);
          return true;
        },
      );
      credits.visitChildren((span) {
        if (span case TextSpan(recognizer: final TapGestureRecognizer tap)) {
          tap.onTap!();
        }
        return true;
      });
      await tester.pump();
      expect(opened, [
        'https://github.com/headwaymaps/headway',
        'https://openmaptiles.org/',
        'https://www.openstreetmap.org/copyright',
      ]);
    });
  }

  testWidgets('credits move clear of search when the iPhone Duo unfolds', (
    tester,
  ) async {
    await pumpFakeApp(
      tester,
      map: FakeMap()..attributions.value = [styleCredits],
      attribution: true,
      platform: TargetPlatform.iOS,
      size: const Size(466, 678),
    );
    final credits = find.textContaining('OpenMapTiles', findRichText: true);
    final search = find.byType(EditableText);
    expect(
      tester.getBottomLeft(credits).dy,
      lessThan(tester.getTopLeft(search).dy),
    );

    tester.view.physicalSize =
        const Size(951, 669) * tester.view.devicePixelRatio;
    await tester.pumpAndSettle();
    expect(
      tester.getTopLeft(credits).dx,
      greaterThan(tester.getTopRight(search).dx),
    );
  });

  testWidgets('without style credits, nothing is shown', (tester) async {
    await pumpFakeApp(tester, attribution: true);
    expect(find.bySemanticsLabel('Show map credits'), findsNothing);
    expect(find.bySemanticsLabel('Hide map credits'), findsNothing);
  });
}
