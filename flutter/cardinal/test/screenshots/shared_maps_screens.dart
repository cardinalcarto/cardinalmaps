// Render representative shared map screens with local sample data.
// See render.dart. No sharing keys or real invitations are used.
import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/shared_maps/link.dart';
import 'package:cardinal/shared_maps/maps_page.dart';
import 'package:cardinal/shared_maps/visibility.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../shared_maps/fake_maps.dart';
import 'render.dart';

void main() {
  setUpAll(() async {
    await loadRenderFonts();
    // flutter_tester has no platform emoji fallback. Supply a local font
    // for visual review without adding it to the app bundle.
    final path = Platform.environment['CARDINAL_EMOJI_FONT'];
    if (path != null) {
      final loader = FontLoader('Noto Color Emoji')
        ..addFont(
          Future.value(ByteData.sublistView(File(path).readAsBytesSync())),
        );
      await loader.load();
    }
  });

  for (final mode in Brightness.values) {
    final name = 'shared-${mode.name}';
    testWidgets('My Maps and collaboration in ${mode.name} mode', (
      tester,
    ) async {
      final parent = '5' * 32;
      final child = '6' * 32;
      final maps = FakeMaps([
        demoMap(
          request: true,
          visible: false,
          lists: [
            demoList(parent, 'Weekend trips'),
            demoList(child, 'Picnics', parent: parent),
          ],
        ),
      ]);
      final store = fakeStore();
      await store.places.put(
        Place(
          id: 'poi:42',
          kind: 'poi',
          name: 'Redwoods',
          center: const LngLat(-123.42, 41.17),
          tags: const {'opening_hours': '24/7', 'leisure': 'park'},
        ),
      );
      addTearDown(maps.dispose);
      debugDisableShadows = false;
      try {
        await pumpFakeApp(
          tester,
          platform: TargetPlatform.android,
          location: '/saved',
          size: const Size(360, 800),
          sharedMaps: maps,
          store: store,
          brightness: mode,
        );
        final sheet = SheetScaffold.controllerOf(
          tester.element(find.byType(SharedMapsEntry)),
        );
        sheet.animateTo(const SheetAnchor.full());
        await screenshot(tester, '$name-tab');
        await tap(tester, find.text('Shared maps'));
        await screenshot(tester, '$name-home');
        sheet.animateTo(const SheetAnchor.fraction(.4));
        await screenshot(tester, '$name-home-peek');
        sheet.animateTo(const SheetAnchor.full());
        await tester.pumpAndSettle();
        await tap(tester, find.byTooltip('Edit profile'));
        await screenshot(tester, '$name-profile');
        await tester.pageBack();
        await tester.pumpAndSettle();
        await tap(tester, find.text('Join with link'));
        final fragment = base64Url
            .encode([1, 0, ...List.filled(128, 3)])
            .replaceAll('=', '');
        await tester.enterText(
          find.byType(TextField),
          SharedMapLink.url(fragment).toString(),
        );
        await tap(tester, find.text('Review'));
        await screenshot(tester, '$name-review');
        await tester.pageBack();
        await tester.pumpAndSettle();
        await tap(tester, find.text('Forest walk'));
        await screenshot(tester, '$name-list');
        sheet.animateTo(const SheetAnchor.fraction(.4));
        await screenshot(tester, '$name-list-peek');
        await tap(tester, find.text('Weekend trips'));
        sheet.animateTo(const SheetAnchor.fraction(.4));
        await screenshot(tester, '$name-sublist-peek');
        await tester.pageBack();
        await tester.pumpAndSettle();
        sheet.animateTo(const SheetAnchor.full());
        await tester.pumpAndSettle();
        await tap(tester, find.text('Redwoods'));
        await screenshot(tester, '$name-glance');
        sheet.animateTo(PlacePage.endAnchor);
        await screenshot(tester, '$name-place');
        maps.setMaps([
          demoMap(
            request: true,
            visible: null,
            lists: [
              demoList(parent, 'Weekend trips'),
              demoList(child, 'Picnics', parent: parent),
            ],
            places: [
              demoPlace(),
              demoPlace(
                list: child,
                id: 'poi:103',
                name: 'Pine Lake',
                visible: true,
              ),
              demoPlace(
                list: child,
                op: '7' * 32,
                note:
                    'The tables near the trailhead are shady in the afternoon.',
                author: me,
              ),
            ],
          ),
          demoMap(
            id: '8' * 32,
            title: 'Summer road trip',
            places: [demoPlace(note: '')],
          ),
        ]);
        await tester.pumpAndSettle();
        sheet.animateTo(PlacePage.endAnchor);
        await screenshot(tester, '$name-social');
        unawaited(
          showSharedLayersSheet(tester.element(find.byType(PlacePage))),
        );
        await screenshot(tester, '$name-layers');
        await tester.binding.handlePopRoute();
        await tester.pumpAndSettle();
        maps.setMaps([demoMap(request: true)]);
        await tester.pumpAndSettle();
        await tap(tester, find.byTooltip('Shared place options'));
        await tap(tester, find.text('Report'));
        await screenshot(tester, '$name-report');
        await tap(tester, find.text('Cancel'));
        await tap(tester, find.text('Forest walk'));
        await tap(tester, find.text('People and sharing'));
        await screenshot(tester, '$name-members');
        await tap(tester, find.text('Review'));
        await screenshot(tester, '$name-request');
        await tester.binding.handlePopRoute();
        await tester.pumpAndSettle();
        await tap(tester, find.text('Reset link'));
        await screenshot(tester, '$name-reset');
      } finally {
        debugDisableShadows = true;
      }
    });
  }
}
