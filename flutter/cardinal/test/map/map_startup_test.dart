import 'dart:async';

import 'package:cardinal/map/map.dart';
import 'package:cardinal/map/map_drawing.dart';
import 'package:cardinal/map/overlays.dart';
import 'package:cardinal/map/saved_layer.dart';
import 'package:cardinal/offline/downloads/bucket.dart';
import 'package:cardinal/offline/downloads/database.dart';
import 'package:cardinal/offline/downloads/engine.dart';
import 'package:cardinal/offline/downloads/transfers.dart';
import 'package:cardinal/offline/offline_area.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:drift/native.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_map.dart';

class _Transfers extends Fake implements Transfers {}

class _Bucket extends Fake implements Bucket {
  int requests = 0;
  bool connected = false;
  Completer<void>? hold;

  @override
  Future<Map<String, Object?>> releasePointer() async {
    requests++;
    await hold?.future;
    if (!connected) throw const BucketError('latest.json', null, 'offline');
    return {'map': '2026-12-01'};
  }
}

class _Map extends FakeMap {
  @override
  bool isReady = false;
}

void main() {
  late _Bucket bucket;
  late _Map controller;
  late OfflineMode mode;
  late SparkleMap map;
  late List<MapTiles> prepared;
  late int lookups;
  late OfflineAreas areas;
  MapTiles? replacement;

  setUp(() {
    bucket = _Bucket();
    replacement = null;
    controller = _Map();
    prepared = [];
    lookups = 0;
  });

  // Use the app's release lookup, replacing the file writes and GPU.
  Future<void> start(WidgetTester tester, {bool pinned = false}) async {
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    mode = OfflineMode.fixed(pinned);
    final downloads = OfflineDownloads(
      root: '/offline',
      db: OfflineDatabase(NativeDatabase.memory()),
      bucket: bucket,
      transfers: _Transfers(),
    );
    addTearDown(downloads.db.close);
    addTearDown(mode.dispose);
    if (pinned) {
      bucket.connected = true;
      await downloads.mapRelease();
      bucket.connected = false;
    }
    areas = OfflineAreas(Future.value(downloads));
    final store = fakeStore();
    addTearDown(store.close);
    await tester.pumpWidget(
      PremiumScope(
        entitlements: Entitlements(const NoPurchases()),
        child: OfflineModeScope(
          mode: mode,
          child: StoreScope(
            store: store,
            child: MapScope(
              controller: controller,
              overlays: MapOverlays(),
              drawing: MapDrawing(),
              tileChanges: areas.tileChanges,
              tiles: () {
                lookups++;
                if (replacement != null) return Future.value(replacement);
                return areas.tiles(offline: mode.current);
              },
              child: MaterialApp(
                home: SheetScaffold(
                  sheet: const SizedBox.shrink(),
                  body: CardinalMap(
                    controller: controller,
                    prepare: (layers, view, tiles) async {
                      prepared.add(tiles);
                      return [tiles.tileJson];
                    },
                    render: (widget) {
                      map = widget;
                      return const Text('Map');
                    },
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pump();
  }

  void resume(WidgetTester tester) {
    tester.binding
      ..handleAppLifecycleStateChanged(AppLifecycleState.inactive)
      ..handleAppLifecycleStateChanged(AppLifecycleState.resumed);
  }

  testWidgets('an offline first launch backs off, then recovers in place', (
    tester,
  ) async {
    await start(tester);
    expect(bucket.requests, 1);
    expect(find.textContaining('keep trying'), findsOneWidget);
    const tick = Duration(milliseconds: 1);
    for (final (i, seconds) in [2, 4, 8, 16, 30, 30].indexed) {
      await tester.pump(Duration(seconds: seconds) - tick);
      expect(bucket.requests, i + 1);
      expect(prepared, isEmpty);
      if (i == 5) bucket.connected = true;
      await tester.pump(tick);
      await tester.pump();
      expect(bucket.requests, i + 2);
    }
    expect(find.text('Map'), findsOneWidget);
    expect(find.textContaining('keep trying'), findsNothing);
    expect(prepared.single.tileJson, endsWith('/2026-12-01/planet.json'));
    expect(prepared.single.basemap, '/offline/map/2026-12-01/basemap.mbtiles');
    expect(controller.calls.where((call) => call == savedSource), hasLength(1));
    resume(tester);
    await tester.pump(const Duration(minutes: 2));
    expect(lookups, 7);
    expect(prepared, hasLength(1));
  });

  testWidgets('resume retries promptly, never during another lookup', (
    tester,
  ) async {
    await start(tester);
    bucket.hold = Completer<void>();
    resume(tester);
    await tester.pump();
    expect(bucket.requests, 2);
    resume(tester);
    await tester.pump(const Duration(minutes: 2));
    expect(lookups, 2);
    bucket.connected = true;
    bucket.hold!.complete();
    await tester.pump();
    await tester.pump();
    expect(find.text('Map'), findsOneWidget);
  });

  testWidgets('a retry due while hidden waits for resume', (tester) async {
    await start(tester);
    tester.binding
      ..handleAppLifecycleStateChanged(AppLifecycleState.inactive)
      ..handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump(const Duration(minutes: 2));
    expect(lookups, 1);
    bucket.connected = true;
    resume(tester);
    await tester.pump();
    await tester.pump();
    expect(lookups, 2);
    expect(find.text('Map'), findsOneWidget);
  });

  testWidgets('offline mode forbids the release fetch until switched off', (
    tester,
  ) async {
    await start(tester);
    bucket.connected = true;
    await mode.set(true);
    await tester.pump();
    await tester.pump();
    expect(find.textContaining('offline mode'), findsOneWidget);
    await tester.pump(const Duration(seconds: 4));
    await tester.pump();
    expect(bucket.requests, 1);
    await mode.set(false);
    await tester.pump();
    await tester.pump();
    expect(bucket.requests, 2);
    expect(find.text('Map'), findsOneWidget);
  });

  testWidgets(
    'an offline launch with a pinned map never checks for a new one',
    (tester) async {
      await start(tester, pinned: true);
      expect(find.text('Map'), findsOneWidget);
      expect(map.args, contains('--offline'));
      resume(tester);
      await tester.pump(const Duration(minutes: 2));
      expect(lookups, 1);
      expect(bucket.requests, 1);
    },
  );

  testWidgets('changing pins reopens a running map on the new release', (
    tester,
  ) async {
    bucket.connected = true;
    await start(tester);
    final first = map;
    replacement = (
      tileJson: '/2026-12-09/planet.json',
      basemap: '/offline/map/2026-12-09/basemap.mbtiles',
    );
    areas.tileChanges.value++;
    await tester.pumpAndSettle();
    expect(map.key, isNot(first.key));
    expect(prepared.last, replacement);
    first.onError!('stale failure');
    await tester.pump();
    expect(find.text('Map'), findsOneWidget);
  });

  testWidgets('only native startup failures reopen the prepared map', (
    tester,
  ) async {
    bucket.connected = true;
    await start(tester);
    final first = map;
    first.onError!('fetching planet.json');
    await tester.pump();
    expect(find.textContaining('keep trying'), findsOneWidget);
    await tester.pump(const Duration(seconds: 2));
    expect(find.text('Map'), findsOneWidget);
    expect(map.key, isNot(first.key));
    expect(map.args, first.args);
    expect(lookups, 1);
    expect(prepared, hasLength(1));
    first.onError!('stale');
    await tester.pump();
    expect(find.text('Map'), findsOneWidget);
    controller.isReady = true;
    map.onError!('drawing');
    await tester.pump();
    resume(tester);
    await tester.pump(const Duration(minutes: 2));
    expect(find.textContaining('drawing'), findsOneWidget);
  });

  for (final pending in [false, true]) {
    testWidgets(
      'dispose during ${pending ? 'lookup' : 'backoff'} stops retries',
      (tester) async {
        if (pending) bucket.hold = Completer<void>();
        await start(tester);
        final overlays = MapScope.overlaysOf(
          tester.element(find.byType(CardinalMap)),
        );
        await tester.pumpWidget(const SizedBox.shrink());
        bucket.hold?.complete();
        overlays.hide();
        await tester.pump();
        resume(tester);
        await tester.pump(const Duration(minutes: 2));
        expect(lookups, 1);
        expect(prepared, isEmpty);
        expect(
          controller.calls.where((call) => call == savedSource),
          hasLength(1),
        );
      },
    );
  }
}
