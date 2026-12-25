import 'dart:convert';

import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoIcons;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:share_plus_platform_interface/share_plus_platform_interface.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_saved_store.dart';

class _Share extends SharePlatform {
  final requests = <ShareParams>[];

  @override
  Future<ShareResult> share(ShareParams params) async {
    requests.add(params);
    return const ShareResult('', ShareResultStatus.dismissed);
  }
}

void main() {
  const channel = MethodChannel('cardinal/saved/export');
  final share = _Share();
  final platform = SharePlatform.instance;
  setUpAll(() => SharePlatform.instance = share);
  tearDownAll(() => SharePlatform.instance = platform);
  setUp(share.requests.clear);

  Future<void> tap(WidgetTester tester, Finder item) async {
    await tester.tap(item);
    await tester.pumpAndSettle();
  }

  for (final ios in [false, true]) {
    testWidgets(
      'export via the ${ios ? 'iOS share sheet' : 'Android file picker'}',
      (tester) async {
        final store = fakeStore();
        final saved = store.saved as FakeSavedStore;
        final data = utf8.encode('{"lists":[{"name":"Café"}]}');
        final requests = <MethodCall>[];
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          (call) async {
            requests.add(call);
            return true;
          },
        );
        var calls = 0;
        saved.onExport = () async {
          calls++;
          return data;
        };
        await saved.createList('Café');
        await pumpFakeApp(
          tester,
          store: store,
          location: '/saved',
          platform: ios ? TargetPlatform.iOS : TargetPlatform.android,
        );
        final more = ios
            ? find.byIcon(CupertinoIcons.ellipsis_circle)
            : find.byTooltip('More options').first;
        final export = find.text(ios ? 'Export All' : 'Export all');
        await tap(tester, more);
        await tap(tester, export);
        expect(find.textContaining('precise locations'), findsOneWidget);
        expect(find.textContaining('only apps you trust'), findsOneWidget);
        await tap(tester, find.text('Cancel'));
        expect(calls, 0);
        expect(requests, isEmpty);
        expect(share.requests, isEmpty);

        await tap(tester, more);
        await tap(tester, export);
        await tap(tester, find.text(ios ? 'Share JSON' : 'Save JSON'));
        expect(calls, 1);
        if (ios) {
          expect(requests, isEmpty);
          final params = share.requests.single;
          expect(params.files!.single.mimeType, 'application/json');
          expect(await params.files!.single.readAsBytes(), data);
          expect(params.fileNameOverrides, ['cardinal-saved-places.json']);
          expect(
            params.sharePositionOrigin!.contains(tester.getCenter(more)),
            isTrue,
          );
        } else {
          expect(share.requests, isEmpty);
          expect(requests.single.method, 'save');
          expect(requests.single.arguments, data);
          expect(find.text('Saved places exported.'), findsOneWidget);
        }
        expect(find.textContaining('Couldn’t export'), findsNothing);

        await tap(tester, find.text('Café'));
        await tap(tester, more);
        expect(export, findsNothing);
      },
    );
  }

  testWidgets(
    'canceling the Android picker is silent and a failed write is reported',
    (tester) async {
      final store = fakeStore();
      final saved = store.saved as FakeSavedStore;
      await saved.createList('Trips');
      saved.onExport = () async => utf8.encode('{}');
      var calls = 0;
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        if (++calls == 1) return null;
        throw PlatformException(code: 'write_failed');
      });
      await pumpFakeApp(tester, store: store, location: '/saved');
      for (var attempt = 1; attempt <= 2; attempt++) {
        await tap(tester, find.byTooltip('More options').first);
        await tap(tester, find.text('Export all'));
        await tap(tester, find.text('Save JSON'));
        expect(calls, attempt);
        expect(find.text('Saved places exported.'), findsNothing);
        expect(
          find.textContaining('Couldn’t export'),
          attempt == 1 ? findsNothing : findsOneWidget,
        );
        expect(share.requests, isEmpty);
      }
    },
  );

  testWidgets('an export error leaves Saved usable and allows a retry', (
    tester,
  ) async {
    final store = fakeStore();
    final saved = store.saved as FakeSavedStore;
    await saved.createList('Trips');
    saved.onExport = () async => throw StateError('Storage unavailable');
    await pumpFakeApp(tester, store: store, location: '/saved');
    await tap(tester, find.byTooltip('More options').first);
    await tap(tester, find.text('Export all'));
    await tap(tester, find.text('Save JSON'));
    expect(share.requests, isEmpty);
    expect(find.textContaining('Couldn’t export'), findsOneWidget);
    await tap(tester, find.byTooltip('More options').first);
    await tap(tester, find.text('Export all'));
    expect(find.text('Save JSON'), findsOneWidget);
  });
}
