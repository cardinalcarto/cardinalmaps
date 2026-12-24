// Widget renders of both possible search outcomes. The native bridge tests
// independently check the actual predictions for these inputs.
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart' show SearchBar;
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoSearchTextField;
import 'package:flutter_test/flutter_test.dart';

import '../explore/explore_test.dart' show FakeSource, frame, pumpExplore;
import 'render.dart';

void main() {
  setUpAll(() async {
    await loadRenderFonts();
    // Substitute for Apple's typefaces on the Linux renderer.
    for (final family in [
      'CupertinoSystemText',
      'CupertinoSystemDisplay',
      'monospace',
    ]) {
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
    final android = platform == TargetPlatform.android;
    for (final mode in Brightness.values) {
      final name = '${android ? "android-" : ""}${mode.name}';
      testWidgets('Explore destinations in $name', (tester) async {
        final source = FakeSource();
        await pumpExplore(
          tester,
          source,
          platform: platform,
          width: android ? 360 : 390,
          brightness: mode,
        );
        source.finish([]);
        await frame(tester);
        final field = find.byType(
          android ? SearchBar : CupertinoSearchTextField,
        );
        await tester.enterText(field, 'bouldering gym');
        await tester.testTextInput.receiveAction(TextInputAction.search);
        await frame(tester);
        source.finish([
          ('Climbing gym', 'climbing & sports_center'),
          ('Climbing', 'climbing'),
          ('Gym', 'gym'),
        ]);
        await screenshot(tester, 'explore-choices-$name');
        await tester.enterText(field, 'bouldering');
        await tester.testTextInput.receiveAction(TextInputAction.search);
        await frame(tester);
        source.finish(
          [
            ('Sports centers', 'sports_center'),
            ('Indoors', 'indoor'),
            ('Outdoors', 'outdoor'),
            ('No fee', 'free'),
            ('Open now', 'open_now'),
            ('Gym', 'gym'),
            ('With lighting', 'lit'),
          ],
          selection: 'climbing',
          label: 'Climbing',
        );
        await screenshot(tester, 'explore-automatic-$name');
      });
    }
  }
}
