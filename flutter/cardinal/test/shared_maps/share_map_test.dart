import 'dart:async';
import 'dart:convert';

import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/link.dart';
import 'package:cardinal/shared_maps/sheet.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:share_plus_platform_interface/share_plus_platform_interface.dart';

import 'fake_maps.dart';

final _url = SharedMapLink.url(
  base64Url.encode([1, 0, ...List.filled(128, 3)]).replaceAll('=', ''),
);

class _Maps extends FakeMaps {
  _Maps(super.entries, {this.publish});

  final Future<SharedMap> Function()? publish;
  final reads = <(String, String)>[];

  @override
  Future<String> act(String map, Fields action) async {
    await super.act(map, action);
    final current = await publish!();
    setMaps([current]);
    return current.link?.id ?? map;
  }

  @override
  Future<Uri> link(String map, String invite) async {
    reads.add((map, invite));
    return _url;
  }
}

void main() {
  final platform = SharePlatform.instance;
  final share = FakeShare();
  setUpAll(() => SharePlatform.instance = share);
  tearDownAll(() => SharePlatform.instance = platform);
  setUp(share.calls.clear);

  testWidgets(
    'Share publishes once and opens the system sheet with the current map title',
    (tester) async {
      final folder = '5' * 32;
      final lists = [demoList(folder, 'Secret list')];
      final published = Completer<SharedMap>();
      final maps = _Maps([
        demoMap(lists: lists),
      ], publish: () => published.future);
      addTearDown(maps.dispose);
      await pumpSharedPage(
        tester,
        maps,
        location: sharedMapLocation(mapId, list: folder),
      );
      final button = find.byTooltip('Share map');
      await tester.tap(button);
      await tester.pump();
      expect(maps.actions.single, {'action': 'invite'});
      expect(find.byType(SimpleDialog), findsNothing);
      expect(share.calls, isEmpty);
      await tester.tap(button);
      published.complete(
        demoMap(
          title: '🌱 Garden club',
          lists: lists,
          link: {'id': mapId, 'pending': false},
        ),
      );
      await tester.pumpAndSettle();
      final params = share.calls.single;
      expect(params.title, '🌱 Garden club');
      expect(params.subject, '🌱 Garden club');
      expect(params.text, '🌱 Garden club · Cardinal Maps\n$_url');
      expect(params.files, isNull);
      expect(
        params.sharePositionOrigin!.contains(tester.getCenter(button)),
        isTrue,
      );
      expect(maps.reads.single, (mapId, mapId));
      await tap(tester, button);
      expect(maps.actions, hasLength(1));
      expect(share.calls, hasLength(2));
      expect(share.calls.last.text, params.text);
    },
  );

  testWidgets('People and sharing copies a bare URL and confirms reset', (
    tester,
  ) async {
    final old = 'f' * 32;
    final fresh = '3' * 32;
    final maps = _Maps([
      demoMap(request: true),
    ], publish: () async => demoMap(link: {'id': fresh, 'pending': false}));
    addTearDown(maps.dispose);
    String? copied;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') {
          copied = call.arguments['text'];
        }
        return null;
      },
    );
    await pumpSharedPage(
      tester,
      maps,
      location: '${sharedMapLocation(mapId)}/people',
    );
    expect(find.textContaining(old.substring(0, 6)), findsNothing);
    await tap(tester, find.text('Copy link'));
    expect(copied, _url.toString());
    expect(maps.reads.single, (mapId, old));
    expect(share.calls, isEmpty);
    await tap(tester, find.text('Reset link'));
    expect(maps.actions, isEmpty);
    await tap(tester, find.widgetWithText(FilledButton, 'Reset link'));
    expect(maps.actions.single, {'action': 'reset_link', 'invite': old});
    expect(find.text('Review'), findsNothing);
    expect(share.calls, isEmpty);
    await tap(tester, find.byTooltip('Share map'));
    expect(maps.reads.last, (mapId, fresh));
    expect(share.calls, hasLength(1));
  });

  testWidgets('losing edit access while publishing cancels sharing', (
    tester,
  ) async {
    final maps = _Maps([
      demoMap(),
    ], publish: () async => demoMap(role: 'viewer'));
    addTearDown(maps.dispose);
    await pumpSharedPage(tester, maps);
    await tap(tester, find.byTooltip('Share map'));
    expect(find.byTooltip('Share map'), findsNothing);
    expect(maps.reads, isEmpty);
    expect(share.calls, isEmpty);
  });

  testWidgets('pasting a complete invitation opens review without joining', (
    tester,
  ) async {
    final maps = _Maps([]);
    addTearDown(maps.dispose);
    await pumpSharedPage(tester, maps);
    await tap(tester, find.text('Join with link'));
    final title = '🐢' * 128;
    await tester.enterText(
      find.byType(TextField),
      SharedMapLink.shareText(title, _url),
    );
    await tap(tester, find.text('Review'));
    expect(find.widgetWithText(FilledButton, 'Request access'), findsOneWidget);
    expect(maps.actions, isEmpty);
    expect(maps.reads, isEmpty);
    expect(share.calls, isEmpty);
  });
}
