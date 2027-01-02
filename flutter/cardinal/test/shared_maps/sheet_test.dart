import 'dart:async';
import 'dart:convert';

import 'package:cardinal/home/navigation_bar.dart';
import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/saved/saved_page.dart';
import 'package:cardinal/settings/settings_page.dart';
import 'package:cardinal/shared_maps/access_page.dart';
import 'package:cardinal/shared_maps/controller.dart';
import 'package:cardinal/shared_maps/link.dart';
import 'package:cardinal/shared_maps/map_page.dart';
import 'package:cardinal/shared_maps/maps_page.dart';
import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/place_editor.dart';
import 'package:cardinal/shared_maps/profile.dart';
import 'package:cardinal/shared_maps/sheet.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_purchases.dart';
import '../screenshots/render.dart' show loadRenderFonts;
import 'fake_maps.dart';

class _RetryEdit extends FakeMaps {
  _RetryEdit() : super([demoMap()]);

  bool failed = false;

  @override
  Future<String> act(String map, Map<String, dynamic> action) async {
    if (!failed) {
      failed = true;
      throw StateError('write failed');
    }
    return super.act(map, action);
  }
}

class _LimitedMaps extends FakeMaps {
  _LimitedMaps(
    Entitlements entitlements, {
    SharedMap? map,
    this.limit = MapActionError.places,
  }) : super([map ?? demoMap()], entitlements: entitlements);

  MapActionError? limit;

  @override
  Future<String> act(String map, Map<String, dynamic> action) async {
    if (limit != null && !entitlements.allows(PremiumFeature.sharedMaps)) {
      throw limit!;
    }
    return super.act(map, action);
  }
}

class _SlowSave extends FakeMaps {
  _SlowSave() : super([demoMap()]);
  final pending = Completer<void>();

  @override
  Future<void> updateProfile(MapProfile next) async {
    await pending.future;
    await super.updateProfile(next);
  }
}

class _SlowStart extends FakeMaps {
  _SlowStart() : super([]);
  final ready = Completer<void>();

  @override
  Future<void> start() => ready.future;
}

class _SlowDelete extends FakeMaps {
  _SlowDelete() : super([demoMap()]);
  final pending = Completer<void>();

  @override
  Future<String> act(String map, Map<String, dynamic> action) async {
    await pending.future;
    final result = await super.act(map, action);
    setMaps([]);
    return result;
  }
}

Future<void> _back(WidgetTester tester) async {
  await tester.binding.handlePopRoute();
  await tester.pumpAndSettle();
}

Future<void> _collapse(WidgetTester tester, SheetController sheet) async {
  await tester.flingFrom(
    Offset(appScreen.width / 2, appScreen.height - sheet.extent + 12),
    const Offset(0, 60),
    3000,
  );
  await tester.pumpAndSettle();
  expect(sheet.isCollapsed, isTrue);
}

Future<void> _invite(
  WidgetTester tester,
  String fragment, {
  String? query,
}) async {
  await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
    'flutter/navigation',
    SystemChannels.navigation.codec.encodeMethodCall(
      MethodCall('pushRouteInformation', {
        'location': SharedMapLink.url(fragment)
            .replace(query: query)
            .toString(),
      }),
    ),
    (_) {},
  );
  await tester.pumpAndSettle();
}

void main() {
  setUpAll(loadRenderFonts);
  final first = '5' * 32;
  final second = '6' * 32;
  late FakeMaps maps;
  setUp(
    () => maps = FakeMaps([
      demoMap(
        lists: [
          demoList(first, 'Weekend trips'),
          demoList(second, 'Picnics', parent: first),
        ],
        places: [demoPlace(list: second)],
      ),
    ]),
  );
  tearDown(() => maps.dispose());

  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    testWidgets('Maps and nested lists share the Saved sheet on $platform', (
      tester,
    ) async {
      var mapTaps = 0;
      final router = await pumpFakeApp(
        tester,
        location: '/saved',
        sharedMaps: maps,
        platform: platform,
        mapBody: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: () => mapTaps++,
          child: const SizedBox.expand(),
        ),
      );
      final sheet = SheetScaffold.controllerOf(
        tester.element(find.byType(SavedPage)),
      );
      expect(sheet.extent, appScreen.height * .3);
      final peek = appScreen.height * .4;
      Future<void> open(String name, String location, double extent) async {
        final row = find.text(name).hitTestable();
        expect(row, findsOneWidget);
        await tester.tap(row);
        await tester.pumpAndSettle();
        expect(router.state.uri.path, location);
        expect(find.byType(AppNavigationBar), findsOneWidget);
        expect(find.byType(SharedSheet), findsOneWidget);
        expect(
          SheetScaffold.controllerOf(tester.element(find.byType(SharedSheet))),
          same(sheet),
        );
        expect(sheet.extent, closeTo(extent, .01));
      }

      await open('Shared maps', sharedMapsLocation, peek);
      await open('Forest walk', sharedMapLocation(mapId), peek);
      await open('Weekend trips', sharedMapLocation(mapId, list: first), peek);
      await open('Picnics', sharedMapLocation(mapId, list: second), peek);
      await tester.tapAt(const Offset(80, 125));
      await tester.pumpAndSettle();
      expect(mapTaps, 1);
      // The normal place card still opens at minimum, with Back returning
      // to the exact list and sheet position.
      await tester.tap(find.text('Redwoods').hitTestable());
      await tester.pumpAndSettle();
      expect(find.byType(PlacePage), findsOneWidget);
      expect(sheet.extent, sheet.anchors.last.extent);
      await _back(tester);
      expect(
        tester.widget<SharedMapPage>(find.byType(SharedMapPage)).listId,
        second,
      );
      expect(sheet.extent, peek);
      await tester.timedDrag(
        find.text('Picnics'),
        const Offset(0, -145),
        const Duration(seconds: 2),
      );
      await tester.pumpAndSettle();
      final height = sheet.extent;
      expect(height, inExclusiveRange(peek, appScreen.height));
      for (final list in [first, null]) {
        await _back(tester);
        expect(router.state.uri.path, sharedMapLocation(mapId, list: list));
        expect(sheet.extent, closeTo(height, .01));
      }
      await open(
        'People and sharing',
        '${sharedMapLocation(mapId)}/people',
        height,
      );
      expect(find.byType(MapAccessPage), findsOneWidget);
      await tester.pageBack();
      await tester.pumpAndSettle();
      await _back(tester);
      expect(find.byType(SharedMapsPage), findsOneWidget);
      expect(sheet.extent, closeTo(height, .01));
      await _back(tester);
      expect(find.byType(SavedPage), findsOneWidget);
      expect(sheet.extent, closeTo(height, .01));
      await open('Shared maps', sharedMapsLocation, height);
      // Returning exactly at the other page's minimum also preserves the
      // dragged height, even if we left My Maps fully expanded.
      sheet.animateTo(const SheetAnchor.full());
      await tester.pumpAndSettle();
      await _back(tester);
      expect(sheet.extent, appScreen.height);
      await open('Shared maps', sharedMapsLocation, appScreen.height);
      sheet.animateTo(const SheetAnchor.fraction(.4));
      await tester.pumpAndSettle();
      await _back(tester);
      expect(sheet.extent, closeTo(peek, .01));
      await open('Shared maps', sharedMapsLocation, peek);
      sheet.animateTo(const SheetAnchor.fraction(.4));
      await tester.pumpAndSettle();
      await _collapse(tester, sheet);
      expect(router.state.uri.path, '/');
    });
  }

  testWidgets('a shared note stacks above its list and stays the same size', (
    tester,
  ) async {
    const screen = Size(384, 740);
    tester.platformDispatcher.textScaleFactorTestValue = 1.15;
    addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
    final location = sharedMapLocation(mapId, list: second);
    final router = await pumpFakeApp(
      tester,
      location: location,
      sharedMaps: maps,
      size: screen,
    );
    final sheet = SheetScaffold.controllerOf(
      tester.element(find.byType(SharedMapPage)),
    );
    final originalHeight = sheet.extent;

    await tester.tap(find.byTooltip('Shared place options').hitTestable());
    await tester.pumpAndSettle();
    await tap(tester, find.text('Edit place'));
    expect(router.state.uri.path, '$sharedMapsLocation/action');
    expect(find.text('Forest walk › Weekend trips › Picnics'), findsOneWidget);
    expect(
      SheetScaffold.controllerOf(tester.element(find.byType(SharedSheet))),
      same(sheet),
    );
    expect(find.byType(AlertDialog), findsNothing);
    final field = find.byType(TextField).last;
    final size = tester.getSize(field);
    final height = sheet.extent;
    expect(field.hitTestable(), findsOneWidget);
    expect(height, greaterThan(originalHeight));
    expect(height, lessThan(screen.height));

    await tester.showKeyboard(field);
    tester.view.viewInsets = FakeViewPadding(
      bottom: tester.view.physicalSize.height * .4,
    );
    await tester.pumpAndSettle();
    final editing = sheet.extent;
    expect(tester.getBottomLeft(field).dy, lessThan(screen.height * .6));

    for (final note in [
      '',
      'Excellent lunch',
      'Line of text\n' * 30,
      '🐢' * 1025,
    ]) {
      await tester.enterText(field, note);
      await tester.pumpAndSettle();
      expect(tester.getSize(field), size);
      expect(sheet.extent, closeTo(editing, .01));
    }
    tester.view.resetViewInsets();
    await tester.pumpAndSettle();
    await tap(tester, find.text('Save'));
    expect(find.text('Please shorten this text'), findsOneWidget);
    expect(sheet.extent, closeTo(height, .01));
    await _back(tester);
    expect(router.state.uri.path, location);
    expect(sheet.extent, closeTo(originalHeight, .01));
    expect(maps.actions, isEmpty);
  });

  testWidgets('a failed save keeps the note ready to retry', (tester) async {
    final retry = _RetryEdit();
    addTearDown(retry.dispose);
    final location = sharedMapLocation(mapId);
    final router = await pumpFakeApp(
      tester,
      location: location,
      sharedMaps: retry,
    );
    await tap(tester, find.byTooltip('Shared place options'));
    await tap(tester, find.text('Edit place'));
    final field = find.byType(TextField).last;
    await tester.enterText(field, 'Try the weekend menu');
    await tap(tester, find.text('Save'));
    expect(retry.actions, isEmpty);
    expect(
      tester.widget<TextField>(field).controller!.text,
      'Try the weekend menu',
    );
    await tap(tester, find.text('Save'));
    expect(router.state.uri.path, location);
    expect(retry.actions.single['expected_op'], itemOp);
    expect(retry.actions.single['place'], {
      'id': 'poi:42',
      'lat': 41.17,
      'lon': -123.42,
      'name': 'Redwoods',
      'note': 'Try the weekend menu',
      'emoji': '🌲',
    });
  });

  testWidgets('a cancelled upgrade keeps the note and a trial saves it once', (
    tester,
  ) async {
    final store = FakePurchases();
    final large = _LimitedMaps(await fakeEntitlements(store));
    addTearDown(large.dispose);
    await pumpSharedPage(tester, large, location: sharedMapLocation(mapId));
    await tap(tester, find.byTooltip('Shared place options'));
    await tap(tester, find.text('Edit place'));
    final field = find.byType(TextField).last;
    await tester.enterText(field, 'Try the weekend menu');
    await tap(tester, find.text('Save'));
    expect(find.textContaining('more than 10 places'), findsOneWidget);
    expect(find.textContaining('Start a free trial'), findsNothing);
    await tap(tester, find.text('Upgrade'));
    expect(find.text(PremiumFeature.sharedMaps.pitch), findsOneWidget);
    await _back(tester);
    expect(large.actions, isEmpty);
    expect(
      tester.widget<TextField>(field).controller!.text,
      'Try the weekend menu',
    );
    expect(tester.widget<TextField>(field).readOnly, isFalse);
    await tester.enterText(field, 'Go on Sundays');
    await tap(tester, find.text('Save'));
    await tap(tester, find.text('Upgrade'));
    await tester.tap(find.text('Start free trial'));
    await tester.pump();
    expect(large.actions, isEmpty);
    store.purchaseSucceeds();
    await tester.pumpAndSettle();
    expect(large.actions.single['expected_op'], itemOp);
    expect(large.actions.single['place']['note'], 'Go on Sundays');
    expect(find.byType(SharedMapPage), findsOneWidget);
  });

  testWidgets('a sync can make a pending edit free before checkout', (
    tester,
  ) async {
    final store = FakePurchases();
    SharedMap withPlaces(int count) => demoMap(
      places: [
        demoPlace(),
        for (var i = 1; i < count; i++) demoPlace(id: 'poi:$i'),
      ],
    );
    final app = _LimitedMaps(
      await fakeEntitlements(store),
      map: withPlaces(11),
    );
    addTearDown(app.dispose);
    await pumpSharedPage(tester, app, location: sharedMapLocation(mapId));
    await tap(tester, find.byTooltip('Shared place options').first);
    await tap(tester, find.text('Edit place'));
    await tester.enterText(find.byType(TextField).last, 'Go on Sundays');
    await tap(tester, find.text('Save'));
    app.limit = null;
    app.setMaps([withPlaces(10)]);
    await tester.pumpAndSettle();
    await tap(tester, find.text('Upgrade'));
    expect(store.offers, 0);
    expect(app.actions.single['place']['note'], 'Go on Sundays');
  });

  testWidgets('a changed member never opens checkout for a stale promotion', (
    tester,
  ) async {
    final store = FakePurchases();
    final app = _LimitedMaps(
      await fakeEntitlements(store),
      map: demoMap(otherRole: 'viewer'),
      limit: MapActionError.grantAdmin,
    );
    addTearDown(app.dispose);
    await pumpSharedPage(tester, app, location: sharedMapLocation(mapId));
    await tap(tester, find.text('People and sharing'));
    await tap(tester, find.text('Sunny Turtle'));
    await tap(tester, find.text('Make editor'));
    await tap(tester, find.text('Change role'));
    expect(find.textContaining('Viewer access is free.'), findsOneWidget);
    expect(find.textContaining('Start a free trial'), findsNothing);
    app.limit = MapActionError.invalid;
    app.setMaps([demoMap(otherRole: 'admin')]);
    await tester.pumpAndSettle();
    await tap(tester, find.text('Upgrade'));
    expect(store.offers, 0);
    expect(app.actions, isEmpty);
  });

  testWidgets('a changed list stays intact while a subscription loads', (
    tester,
  ) async {
    final store = FakePurchases();
    final list = demoList(first, 'Weekend trips');
    final app = _LimitedMaps(Entitlements(store), map: demoMap(lists: [list]));
    addTearDown(app.dispose);
    await pumpSharedPage(
      tester,
      app,
      location: sharedMapLocation(mapId, list: first),
    );
    await tap(tester, find.byTooltip('List options'));
    await tap(tester, find.text('Delete list'));
    await tap(tester, find.widgetWithText(FilledButton, 'Delete list'));
    app.setMaps([
      demoMap(
        lists: [list],
        places: [demoPlace(list: first)],
      ),
    ]);
    app.entitlements.apply(const PremiumInfo(active: true));
    await tester.pumpAndSettle();
    expect(app.actions, isEmpty);
    expect(store.offers, 0);
    expect(find.text('Upgrade'), findsNothing);
    expect(find.text('Redwoods'), findsOneWidget);
  });

  testWidgets('list deletion needs fresh confirmation after checkout', (
    tester,
  ) async {
    final store = FakePurchases();
    final list = demoList(first, 'Weekend trips');
    final app = _LimitedMaps(
      await fakeEntitlements(store),
      map: demoMap(lists: [list]),
    );
    addTearDown(app.dispose);
    await pumpSharedPage(
      tester,
      app,
      location: sharedMapLocation(mapId, list: first),
    );
    await tap(tester, find.byTooltip('List options'));
    await tap(tester, find.text('Delete list'));
    await tap(tester, find.widgetWithText(FilledButton, 'Delete list'));
    await tap(tester, find.text('Upgrade'));
    await tester.tap(find.text('Start free trial'));
    await tester.pump();
    app.setMaps([
      demoMap(
        lists: [
          list,
          demoList(second, 'Picnics', parent: first),
        ],
        places: [demoPlace(list: second)],
      ),
    ]);
    store.purchaseSucceeds();
    await tester.pumpAndSettle();
    expect(app.actions, isEmpty);
    expect(find.text('Delete this list?'), findsOneWidget);
    await tap(tester, find.text('Cancel'));
    expect(find.text('Picnics'), findsOneWidget);
    expect(app.actions, isEmpty);
  });

  testWidgets('a changed or removed copy keeps an unsaved note selectable', (
    tester,
  ) async {
    maps.setMaps([demoMap()]);
    await pumpSharedPage(tester, maps, location: sharedMapLocation(mapId));
    await tap(tester, find.byTooltip('Shared place options'));
    await tap(tester, find.text('Edit place'));
    final field = find.byType(TextField).last;
    await tester.enterText(field, 'Try the weekend menu');
    for (final places in [
      [demoPlace(op: '8' * 32, note: 'Another review')],
      <Map<String, dynamic>>[],
    ]) {
      maps.setMaps([demoMap(places: places)]);
      await tester.pumpAndSettle();
      expect(find.textContaining('Copy any changes'), findsOneWidget);
      expect(
        tester.widget<TextField>(field).controller!.text,
        'Try the weekend menu',
      );
      expect(tester.widget<TextField>(field).readOnly, isTrue);
      expect(
        tester
            .widget<FilledButton>(find.widgetWithText(FilledButton, 'Save'))
            .onPressed,
        isNull,
      );
    }
    await tap(tester, find.text('Cancel'));
    expect(maps.actions, isEmpty);
  });

  testWidgets('editing a profile waits for the saved identity', (tester) async {
    final slow = _SlowStart();
    addTearDown(slow.dispose);
    await pumpSharedPage(tester, slow);
    await tap(tester, find.byTooltip('Edit profile'));
    expect(find.byType(TextField), findsNothing);
    slow.profile = const MapProfile('Riley', '🐢');
    slow.ready.complete();
    await tester.pumpAndSettle();
    expect(
      tester.widget<TextField>(find.byType(TextField)).controller!.text,
      'Riley',
    );
  });

  testWidgets('an incoming invitation over Settings belongs to the map sheet', (
    tester,
  ) async {
    final location = sharedMapLocation(mapId, list: second);
    final router = await pumpFakeApp(
      tester,
      sharedMaps: maps,
      location: location,
    );
    router.push<void>(settingsLocation);
    await tester.pumpAndSettle();
    expect(find.byType(SettingsPage), findsOneWidget);
    final fragment = base64Url
        .encode([1, 0, ...List.filled(128, 3)])
        .replaceAll('=', '');
    await _invite(tester, fragment);
    expect(find.byType(JoinMapPage), findsOneWidget);
    expect(find.text('Shared map invitation').hitTestable(), findsOneWidget);
    expect(find.byType(SheetScaffold), findsOneWidget);
    await _back(tester);
    expect(find.byType(JoinMapPage), findsNothing);
    expect(router.state.uri.path, location);
    expect(maps.actions, isEmpty);
  });

  testWidgets('the latest invite waits for a recording over Settings', (
    tester,
  ) async {
    final router = await pumpFakeApp(tester, sharedMaps: maps);
    router.push<void>(settingsLocation);
    await tester.pumpAndSettle();
    final root = router.routerDelegate.navigatorKey.currentState!;
    root.push(
      MaterialPageRoute<void>(
        builder: (_) => const Scaffold(body: Text('Voice preview')),
      ),
    );
    await tester.pumpAndSettle();
    String fragment(int n) =>
        base64Url.encode([1, 0, ...List.filled(128, n)]).replaceAll('=', '');
    await _invite(tester, fragment(3));
    await _invite(tester, fragment(5), query: 'open=1');
    expect(find.text('Voice preview'), findsOneWidget);
    expect(find.byType(JoinMapPage, skipOffstage: false), findsNothing);
    root.pop();
    await tester.pumpAndSettle();
    final invitation = tester.widget<JoinMapPage>(find.byType(JoinMapPage));
    expect(invitation.link?.fragment, fragment(5));
    expect(find.text('Request access'), findsOneWidget);
    await _back(tester);
    expect(find.byType(JoinMapPage), findsNothing);
    expect(router.state.uri.path, '/');
  });

  testWidgets('a deletion under a place closes the map when uncovered', (
    tester,
  ) async {
    final slow = _SlowDelete();
    addTearDown(slow.dispose);
    final router = await pumpFakeApp(
      tester,
      sharedMaps: slow,
      location: sharedMapLocation(mapId),
    );
    await tap(tester, find.byTooltip('Map options'));
    await tap(tester, find.text('Delete map'));
    await tap(tester, find.widgetWithText(FilledButton, 'Delete map'));
    openPlaceFromMap(router, 'poi:42');
    await tester.pumpAndSettle();
    slow.pending.complete();
    await tester.pumpAndSettle();
    expect(slow.actions.single, {'action': 'close'});
    expect(find.byType(PlacePage), findsOneWidget);
    await _back(tester);
    expect(find.byType(SharedMapsPage), findsOneWidget);
    expect(find.text('Map unavailable'), findsNothing);
  });

  testWidgets('opening a place during a save keeps the newer sheet open', (
    tester,
  ) async {
    final slow = _SlowSave();
    addTearDown(slow.dispose);
    final router = await pumpFakeApp(
      tester,
      sharedMaps: slow,
      location: sharedMapsLocation,
    );
    await tap(tester, find.byTooltip('Edit profile'));
    await tester.enterText(find.byType(TextField), 'Ash');
    await tap(tester, find.text('Save'));
    openPlaceFromMap(router, 'poi:42');
    await tester.pumpAndSettle();
    expect(find.byType(PlacePage), findsOneWidget);
    slow.pending.complete();
    await tester.pumpAndSettle();
    expect(slow.profile.name, 'Ash');
    expect(find.byType(PlacePage), findsOneWidget);
    await _back(tester);
    expect(find.byType(SharedMapsPage), findsOneWidget);
    expect(find.text('Ash'), findsOneWidget);
  });

  testWidgets('an editor can drag a nested copy without moving the sheet', (
    tester,
  ) async {
    maps.setMaps([
      demoMap(
        lists: [demoList(first, 'Weekend trips')],
        places: [
          demoPlace(list: first),
          demoPlace(id: 'poi:43', list: first, name: 'Lake', op: '7' * 32),
          demoPlace(id: 'poi:44', list: first, name: 'Park', op: '8' * 32),
        ],
      ),
    ]);
    await pumpSharedPage(
      tester,
      maps,
      location: sharedMapLocation(mapId, list: first),
    );
    final gesture = await tester.startGesture(
      tester.getCenter(find.byIcon(Icons.drag_handle).first),
    );
    await tester.pump();
    for (var i = 0; i < 7; i++) {
      await gesture.moveBy(const Offset(0, 14));
      await tester.pump(const Duration(milliseconds: 16));
    }
    await gesture.up();
    await tester.pumpAndSettle();
    expect(maps.actions.single, {
      'action': 'move',
      'list': first,
      'id': 'poi:42',
      'expected_op': itemOp,
      'before': 'poi:44',
    });
    expect(
      SheetScaffold.controllerOf(tester.element(find.byType(SharedSheet)))
          .isAtMax,
      isTrue,
    );
  });

  testWidgets(
    'a remote reorder cancels a drag before it can move someone else',
    (tester) async {
      final a = demoPlace();
      final b = demoPlace(id: 'poi:43', name: 'Lake', op: '7' * 32);
      final c = demoPlace(id: 'poi:44', name: 'Park', op: '8' * 32);
      maps.setMaps([
        demoMap(places: [a, b, c]),
      ]);
      await pumpSharedPage(tester, maps, location: sharedMapLocation(mapId));
      final gesture = await tester.startGesture(
        tester.getCenter(find.byIcon(Icons.drag_handle).first),
      );
      await tester.pump();
      await gesture.moveBy(const Offset(0, 28));
      await tester.pump(const Duration(milliseconds: 16));
      maps.setMaps([
        demoMap(places: [b, a, c]),
      ]);
      await tester.pump();
      for (var i = 0; i < 7; i++) {
        await gesture.moveBy(const Offset(0, 14));
        await tester.pump(const Duration(milliseconds: 16));
      }
      await gesture.up();
      await tester.pumpAndSettle();
      expect(maps.actions, isEmpty);
    },
  );

  testWidgets(
    'review opens with the destination, places and confirmation visible',
    (tester) async {
      final router = await pumpFakeApp(
        tester,
        sharedMaps: maps,
        location: sharedMapLocation(mapId),
        size: const Size(360, 800),
      );
      final entry = tester.element(find.byType(SharedSheet));
      final sheet = SheetScaffold.controllerOf(entry);
      expect(sheet.extent, 320);
      final review = openScreen<void>(
        entry,
        ReviewSavedList(
          mapId: mapId,
          places: [
            for (int i = 1; i <= 5; i++)
              Place(
                id: 'poi:$i',
                kind: 'poi',
                name: 'Square $i',
                center: const LngLat(0, 0),
              ),
          ],
        ),
      );
      await tester.pumpAndSettle();
      expect(sheet.extent, inExclusiveRange(320, 800));
      expect(find.text('Forest walk').hitTestable(), findsOneWidget);
      expect(find.text('Square 3').hitTestable(), findsOneWidget);
      expect(find.text('Add 5 places').hitTestable(), findsOneWidget);
      final info = router.routeInformationParser.restoreRouteInformation(
        router.routerDelegate.currentConfiguration,
      )!;
      expect(jsonEncode(info.state), isNot(contains('Square 1')));
      await _back(tester);
      await review;
      expect(maps.actions, isEmpty);
    },
  );

  testWidgets(
    'a share link opens from a collapsed sheet without persisting its fragment',
    (tester) async {
      final router = await pumpFakeApp(tester, sharedMaps: maps);
      final sheet = SheetScaffold.controllerOf(
        tester.element(find.byType(AppNavigationBar)),
      );
      await _collapse(tester, sheet);
      final fragment = base64Url
          .encode([1, 0, ...List.filled(128, 3)])
          .replaceAll('=', '');
      await _invite(tester, fragment);
      expect(find.byType(JoinMapPage), findsOneWidget);
      expect(sheet.isCollapsed, isFalse);
      expect(find.text('Shared map invitation').hitTestable(), findsOneWidget);
      expect(find.text('Request access').hitTestable(), findsOneWidget);
      final info = router.routeInformationParser.restoreRouteInformation(
        router.routerDelegate.currentConfiguration,
      )!;
      expect(info.uri.toString(), isNot(contains(fragment)));
      expect(jsonEncode(info.state), isNot(contains(fragment)));
      expect(jsonEncode(info.state), isNot(contains(maps.profile.name)));
      final restored = await router.routeInformationParser
          .parseRouteInformationWithDependencies(
            info,
            tester.element(find.byType(JoinMapPage)),
          );
      router.restore(restored);
      await tester.pumpAndSettle();
      expect(router.state.uri.path, '/');
      expect(find.text('Request access'), findsNothing);
      expect(maps.actions, isEmpty);
    },
  );
}
