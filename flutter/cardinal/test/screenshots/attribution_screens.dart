// Screenshots of the map's credits, for review: see `render.dart`. Shown as the map
// opens, and collapsed to the ⓘ, on Android and on iOS, in light and dark, and shown on
// a narrow screen, where they wrap.
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_map.dart';
import '../map/attribution_test.dart' show styleCredits;
import 'render.dart';

void main() {
  setUpAll(() async {
    await loadRenderFonts();
    // iOS's system font isn't here: Roboto stands in for it, so the text shows.
    for (final family in ['CupertinoSystemText', 'CupertinoSystemDisplay']) {
      final loader = FontLoader(family);
      for (final weight in ['Regular', 'Medium', 'Bold']) {
        final bytes = File('$materialFonts/Roboto-$weight.ttf')
            .readAsBytesSync();
        loader.addFont(Future.value(ByteData.sublistView(bytes)));
      }
      await loader.load();
    }
  });

  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    final os = platform == TargetPlatform.iOS ? 'ios' : 'android';
    for (final brightness in Brightness.values) {
      testWidgets('$os ${brightness.name}', (tester) async {
        await pumpFakeApp(
          tester,
          map: FakeMap()..attributions.value = [styleCredits],
          attribution: true,
          platform: platform,
          brightness: brightness,
        );
        await screenshot(tester, 'attribution-$os-${brightness.name}-1-shown');
        await tester.tap(
          find.descendant(
            of: find.byType(SparkleAttribution),
            matching: find.byType(GestureDetector),
          ),
        );
        await screenshot(
          tester,
          'attribution-$os-${brightness.name}-2-collapsed',
        );
      });
    }

    testWidgets('$os narrow', (tester) async {
      await pumpFakeApp(
        tester,
        map: FakeMap()..attributions.value = [styleCredits],
        attribution: true,
        platform: platform,
        size: const Size(320, 640),
      );
      await screenshot(tester, 'attribution-$os-3-narrow');
    });
  }
}
