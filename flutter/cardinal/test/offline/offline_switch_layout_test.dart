import 'dart:io';
import 'dart:ui' show SemanticsAction;

import 'package:cardinal/offline/downloads/database.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/ui/adaptive.dart' show AppSwitch, AppSwitchTile;
import 'package:flutter/rendering.dart' show RenderParagraph;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:package_info_plus/package_info_plus.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_downloads.dart';
import '../screenshots/render.dart' show materialFonts;

void main() {
  // Measure wrapping with real glyph widths in both platform styles.
  setUpAll(() async {
    final bytes = File('$materialFonts/Roboto-Regular.ttf').readAsBytesSync();
    for (final family in [
      'Roboto',
      'CupertinoSystemText',
      'CupertinoSystemDisplay',
    ]) {
      final loader = FontLoader(family)
        ..addFont(Future.value(ByteData.sublistView(bytes)));
      await loader.load();
    }
    PackageInfo.setMockInitialValues(
      appName: 'Cardinal Maps',
      packageName: 'com.cardinalcarto.cardinal',
      version: '0.7.0',
      buildNumber: '12',
      buildSignature: '',
    );
  });

  const offline = 'Offline mode';
  const transit = 'Live transit in offline mode';
  const wheelchair = 'Wheelchair routing';
  const history = 'Save search history';
  const descriptions = {
    wheelchair: 'Use for walking and transit by default.',
    history: 'Keep recent searches on this device.',
    offline: "Use only what's downloaded",
    transit: 'Get arrivals online. Trips stay on this device.',
  };

  Finder control(String title) => find.descendant(
    of: find.widgetWithText(AppSwitchTile, title),
    matching: find.byType(AppSwitch),
  );

  Future<void> reveal(WidgetTester tester, Finder finder) async {
    await tester.ensureVisible(finder);
    await tester.pumpAndSettle();
  }

  Future<void> check(
    WidgetTester tester,
    String title,
    double scale, {
    required bool on,
    required bool enabled,
  }) async {
    final label = find.text(title);
    final description = descriptions[title]!;
    final toggle = control(title);
    await reveal(tester, find.widgetWithText(AppSwitchTile, title));
    for (final text in [title, description]) {
      final paragraph = tester.renderObject<RenderParagraph>(find.text(text));
      expect(paragraph.didExceedMaxLines, isFalse, reason: text);
      expect(paragraph.textScaler.scale(16), closeTo(16 * scale, 0.01));
      for (final word in RegExp(r'\S+').allMatches(text)) {
        final boxes = paragraph.getBoxesForSelection(
          TextSelection(baseOffset: word.start, extentOffset: word.end),
        );
        expect(
          boxes.map((box) => box.top).toSet(),
          hasLength(1),
          reason: 'Split "${word.group(0)}" in "$text"',
        );
      }
    }

    final node = tester.getSemantics(label);
    expect(tester.getSemantics(find.text(description)).id, node.id);
    expect(tester.getSemantics(toggle).id, node.id);
    expect(
      node,
      isSemantics(
        label: '$title\n$description',
        isEnabled: enabled,
        hasTapAction: enabled,
        hasToggledState: true,
        isToggled: on,
      ),
    );
    expect(node.rect.height, greaterThanOrEqualTo(48));
    expect(
      tester.widget<AppSwitch>(toggle).onChanged,
      enabled ? isNotNull : isNull,
    );
  }

  for (final route in ['/offline', '/settings']) {
    for (final platform in [TargetPlatform.iOS, TargetPlatform.android]) {
      for (final width in [320.0, 390.0]) {
        for (final scale in [1.0, 2.4, 3.1]) {
          testWidgets('$route switches at ${width}px and ${scale}x', (
            tester,
          ) async {
            tester.platformDispatcher.textScaleFactorTestValue = scale;
            addTearDown(
              tester.platformDispatcher.clearTextScaleFactorTestValue,
            );
            final mode = OfflineMode.fixed(false);
            addTearDown(mode.dispose);
            await pumpFakeApp(
              tester,
              location: route,
              offlineMode: mode,
              platform: platform,
              size: Size(width, width == 320 ? 800 : 844),
              downloads: Future.value(
                FakeOfflineDownloads()
                  ..emit([fakeRegion(1, kind: RegionKind.geocoderModels)]),
              ),
            );
            await check(tester, transit, scale, on: false, enabled: false);
            await check(tester, offline, scale, on: false, enabled: true);
            await tester.tap(find.text(offline));
            await tester.pumpAndSettle();
            expect(mode.value, isTrue);
            await check(tester, transit, scale, on: false, enabled: true);
            await reveal(tester, control(transit));
            await tester.tap(control(transit));
            await tester.pumpAndSettle();
            expect(mode.liveTransit.value, isTrue);
            await check(tester, offline, scale, on: true, enabled: true);
            final node = tester.getSemantics(find.text(offline));
            node.owner!.performAction(node.id, SemanticsAction.tap);
            await tester.pumpAndSettle();
            expect(mode.value, isFalse);
            await check(tester, transit, scale, on: true, enabled: false);
            if (route == '/settings') {
              await reveal(tester, find.text('Distance units'));
              await tester.tap(find.text('Distance units'));
              await tester.pumpAndSettle();
              await tester.tap(find.text('Metric'));
              await tester.pumpAndSettle();
              expect(find.text('Metric'), findsOneWidget);
              await check(tester, wheelchair, scale, on: false, enabled: true);
              await check(tester, history, scale, on: true, enabled: true);
            }
          }, variant: TargetPlatformVariant.only(platform));
        }
      }
    }
  }
}
