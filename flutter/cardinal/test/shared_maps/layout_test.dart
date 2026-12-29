import 'package:cardinal/shared_maps/common.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../screenshots/render.dart' show loadRenderFonts;
import 'fake_maps.dart';

Future<FakeMaps> _open(
  WidgetTester tester,
  String location,
  Size size,
  double scale,
) async {
  tester.platformDispatcher.textScaleFactorTestValue = scale;
  addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);

  final maps = FakeMaps([demoMap(request: true)]);
  addTearDown(maps.dispose);
  await pumpSharedPage(tester, maps, location: location, size: size);
  return maps;
}

void main() {
  setUpAll(loadRenderFonts);
  for (final (size, scale) in [
    (const Size(320, 568), 2.0),
    (const Size(640, 320), 1.3),
  ]) {
    testWidgets('Reset link and request controls fit $size at $scale', (
      tester,
    ) async {
      final maps = await _open(
        tester,
        '${sharedMapLocation(mapId)}/people',
        size,
        scale,
      );
      await tap(tester, find.text('Reset link'));
      expect(find.text('Reset invitation link?'), findsOneWidget);
      await tap(tester, find.text('Cancel'));
      expect(maps.actions, isEmpty);
      await tester.scrollUntilVisible(
        find.text('Review'),
        120,
        scrollable: find.byType(Scrollable).first,
      );
      await tap(tester, find.text('Review'));
      final viewer = find.widgetWithText(FilledButton, 'Approve as Viewer');
      final editor = find.widgetWithText(FilledButton, 'Approve as Editor');
      // Wrapped labels can fill the entire tap target at large text sizes.
      expect(
        tester.getRect(viewer).bottom,
        lessThan(tester.getRect(editor).top),
      );
      for (final action in [
        viewer,
        editor,
        find.widgetWithText(OutlinedButton, 'Decline'),
        find.widgetWithText(OutlinedButton, 'Block'),
        find.widgetWithText(OutlinedButton, 'Report request'),
      ]) {
        await tester.ensureVisible(action);
        await tester.pumpAndSettle();
        expect(action.hitTestable(), findsOneWidget);
        expect(tester.getSize(action).height, greaterThanOrEqualTo(48));
      }
      await tap(tester, find.text('Approve as Viewer'));
      expect(maps.actions.last['role'], 'viewer');
    });

    testWidgets('Report a map from a place at $size and $scale', (
      tester,
    ) async {
      final maps = await _open(tester, sharedMapLocation(mapId), size, scale);
      expect(find.text(unverified), findsNothing);
      await tester.scrollUntilVisible(
        find.byTooltip('Shared place options'),
        120,
        scrollable: find.byType(Scrollable).first,
      );
      await tap(tester, find.byTooltip('Shared place options'));
      await tap(tester, find.text('Report'));
      await tap(tester, find.text('Shared without permission'));
      await tester.enterText(find.byType(TextField), 'Additional details');
      tester.view.viewInsets = FakeViewPadding(
        bottom: tester.view.physicalSize.height * 0.4,
      );
      await tester.pumpAndSettle();
      await tap(tester, find.text('Send report'));
      expect(maps.actions.single, {
        'action': 'report_map',
        'reason': 'consent',
        'details': 'Additional details',
      });
    });

    testWidgets('Edit a shared note with keyboard at $size and $scale', (
      tester,
    ) async {
      final maps = await _open(tester, sharedMapLocation(mapId), size, scale);
      await tester.scrollUntilVisible(
        find.byTooltip('Shared place options'),
        120,
        scrollable: find.byType(Scrollable).first,
      );
      await tap(tester, find.byTooltip('Shared place options'));
      await tap(tester, find.text('Edit place'));
      final note = find.byType(TextField).last;
      expect(tester.widget<TextField>(note).autocorrect, isTrue);
      expect(tester.widget<TextField>(note).enableSuggestions, isTrue);
      await tester.ensureVisible(note);
      await tester.enterText(note, 'A new shared note');
      tester.view.viewInsets = FakeViewPadding(
        bottom: tester.view.physicalSize.height * 0.4,
      );
      await tester.pumpAndSettle();
      final review = 'A new shared note\n' * 20 + 'Great view!';
      await tester.enterText(note, review);
      await tester.pumpAndSettle();
      final editable = tester
          .state<EditableTextState>(find.byType(EditableText).last)
          .renderEditable;
      final caret = editable.getLocalRectForCaret(
        TextPosition(offset: review.length),
      );
      expect(
        editable.localToGlobal(caret.bottomLeft).dy,
        lessThan(size.height * .6),
      );
      await tap(tester, find.text('Save'));
      expect(maps.actions.single['place']['note'], review);
    });
  }
}
