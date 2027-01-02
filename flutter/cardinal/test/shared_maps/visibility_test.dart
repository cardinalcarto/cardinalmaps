import 'dart:ui' show CheckedState, SemanticsAction;

import 'package:cardinal/map/layers.dart';
import 'package:cardinal/map/place_layers_sheet.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/saved/saved_page.dart';
import 'package:cardinal/shared_maps/controller.dart';
import 'package:cardinal/shared_maps/maps_page.dart';
import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/visibility.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoIcons;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import 'fake_maps.dart';

void main() {
  late FakeMaps maps;
  late Store store;

  setUp(() async {
    maps = FakeMaps([
      demoMap(visible: false),
      SharedMap({'id': '8' * 32, 'state': 'joining'}),
    ]);
    store = fakeStore();
    await store.saved.createList('Tea shops');
    await store.places.put(
      const Place(
        id: 'poi:10',
        kind: 'poi',
        name: 'Tea house',
        center: LngLat(2, 3),
      ),
    );
    await store.saved.savePlace('poi:10');
  });
  tearDown(() => maps.dispose());

  testWidgets('My Maps has one divider before all private lists and places', (
    tester,
  ) async {
    await pumpFakeApp(
      tester,
      sharedMaps: maps,
      store: store,
      location: '/saved',
    );
    final page = find.byType(SavedPage);
    SheetScaffold.controllerOf(tester.element(page))
        .animateTo(const SheetAnchor.full());
    await tester.pumpAndSettle();
    final divider = find.descendant(of: page, matching: find.byType(Divider));
    expect(divider, findsOneWidget);
    expect(find.byType(SharedMapsEntry), findsOneWidget);
    expect(find.text('Show on map'), findsNothing);
    expect(find.text('Forest walk'), findsNothing);
    final rows = [
      find.text('Shared maps'),
      divider,
      find.text('Tea shops'),
      find.text('Tea house'),
    ];
    final tops = rows.map((row) => tester.getTopLeft(row).dy).toList();
    expect(tops, orderedEquals(tops.toList()..sort()));
    expect(find.byTooltip('Report map'), findsNothing);
    expect(find.byTooltip('Share map'), findsNothing);
    await tap(tester, find.text('Shared maps'));
    expect(find.text('Forest walk'), findsOneWidget);
    expect(find.byTooltip('Share map'), findsOneWidget);
    await tester.pageBack();
    await tester.pumpAndSettle();
    expect(maps.actions, isEmpty);
    expect((await store.saved.watch().first).shownPlaces.single.id, 'poi:10');
    await tap(tester, find.text('Tea shops'));
    expect(find.byType(SharedMapsEntry), findsNothing);
    expect(find.text('Show on map'), findsNothing);
  });

  testWidgets('top-level saves are individual places, never a list to share', (
    tester,
  ) async {
    await pumpFakeApp(
      tester,
      sharedMaps: maps,
      store: store,
      location: '/saved',
    );
    await tap(tester, find.text('Shared maps'));
    await tap(tester, find.text('Forest walk'));
    await tap(tester, find.byTooltip('Add to map'));
    await tap(tester, find.text('Add saved list'));
    expect(find.text('Top level'), findsNothing);
    expect(find.text('Tea shops'), findsNothing);
    expect(find.text('No saved lists with places yet.'), findsOneWidget);
    await tester.pageBack();
    await tester.pumpAndSettle();
    await tap(tester, find.byTooltip('Add to map'));
    await tap(tester, find.text('Add saved place'));
    expect(find.text('Tea house'), findsOneWidget);
    expect(maps.actions, isEmpty);
  });

  final parent = '5' * 32;
  final child = '6' * 32;
  SharedMap mixedMap({String role = 'viewer'}) => demoMap(
    role: role,
    visible: null,
    lists: [
      demoList(parent, 'Walks'),
      demoList(child, 'Picnics', parent: parent),
    ],
    places: [
      demoPlace(list: child, visible: true),
      demoPlace(list: child, name: 'Lake', id: 'poi:76'),
      demoPlace(list: parent),
    ],
  );

  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    testWidgets(
      'Shared layers fill the window and filter mixed lists on $platform',
      (tester) async {
        tester.view
          ..physicalSize = const Size(360, 800)
          ..devicePixelRatio = 1
          ..padding = const FakeViewPadding(top: 44, bottom: 24)
          ..viewPadding = const FakeViewPadding(top: 44, bottom: 24);
        addTearDown(tester.view.reset);
        maps.setMaps([mixedMap()]);
        await tester.pumpWidget(
          SharedMapsScope(
            maps: maps,
            child: MaterialApp(
              theme: appTheme(Brightness.light, platform: platform),
              home: Scaffold(
                body: Builder(
                  builder: (context) => TextButton(
                    onPressed: () => showSharedLayersSheet(context),
                    child: const Text('open'),
                  ),
                ),
              ),
            ),
          ),
        );
        await tap(tester, find.text('open'));
        expect(
          tester.getRect(find.byType(BottomSheet)),
          const Rect.fromLTWH(0, 0, 360, 800),
        );
        final title = platform == TargetPlatform.iOS
            ? 'Shared Map Layers'
            : 'Shared map layers';
        expect(
          tester.getTopLeft(find.text(title)).dy,
          greaterThanOrEqualTo(44),
        );
        expect(find.byTooltip('Collapse'), findsNWidgets(3));
        expect(find.text('Redwoods'), findsNWidgets(2));
        CheckedState check(Finder row) {
          final semantics = tester.getSemantics(row);
          expect(
            semantics.getSemanticsData().hasAction(SemanticsAction.tap),
            isTrue,
          );
          return semantics.flagsCollection.isChecked;
        }

        expect(check(find.text('Walks')), CheckedState.mixed);
        expect(check(find.text('Lake')), CheckedState.isFalse);
        expect(check(find.text('Redwoods').first), CheckedState.isTrue);
        if (platform == TargetPlatform.iOS) {
          expect(
            find.byIcon(CupertinoIcons.minus_circle_fill),
            findsNWidgets(3),
          );
        } else {
          expect(
            tester
                .widgetList<Checkbox>(find.byType(Checkbox))
                .map((c) => c.value),
            [null, null, null, true, false, false],
          );
        }
        await tap(tester, find.text('Walks'));
        expect(maps.actions.single, {
          'action': 'visible',
          'list': parent,
          'show': true,
        });
        await tap(tester, find.text('Picnics'));
        expect(maps.actions.last, {
          'action': 'visible',
          'list': child,
          'show': true,
        });
        await tap(tester, find.byTooltip('Collapse').first);
        expect(find.text('Picnics'), findsNothing);

        final filter = find.byType(EditableText);
        await tester.enterText(filter, 'redWOOD');
        await tester.pumpAndSettle();
        expect(find.text('Forest walk › Walks › Redwoods'), findsOneWidget);
        final nested = find.text('Forest walk › Walks › Picnics › Redwoods');
        expect(tester.getSize(nested).height, greaterThan(30));
        await tap(
          tester,
          find.text('Forest walk › Walks › Picnics › Redwoods'),
        );
        expect(maps.actions.last, {
          'action': 'visible',
          'list': child,
          'place': 'poi:42',
          'show': false,
        });
        await tester.enterText(filter, '');
        await tester.pumpAndSettle();
        expect(find.text('Picnics'), findsNothing);
        expect(find.byTooltip('Expand'), findsOneWidget);
      },
    );

    testWidgets(
      'layer filtering stays usable with a landscape keyboard on $platform',
      (tester) async {
        tester.view
          ..physicalSize = const Size(640, 320)
          ..devicePixelRatio = 1
          ..padding = const FakeViewPadding(top: 24)
          ..viewPadding = const FakeViewPadding(top: 24);
        addTearDown(tester.view.reset);
        maps.setMaps([mixedMap()]);
        await tester.pumpWidget(
          SharedMapsScope(
            maps: maps,
            child: MaterialApp(
              theme: appTheme(Brightness.light, platform: platform),
              home: Scaffold(
                body: Builder(
                  builder: (context) => TextButton(
                    onPressed: () => showSharedLayersSheet(context),
                    child: const Text('open'),
                  ),
                ),
              ),
            ),
          ),
        );
        await tap(tester, find.text('open'));
        final filter = find.byType(EditableText);
        await tester.enterText(filter, 'lake');
        tester.view.viewInsets = const FakeViewPadding(bottom: 224);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(tester.widget<EditableText>(filter).focusNode.hasFocus, isTrue);
        final result = find.text('Forest walk › Walks › Picnics › Lake');
        await tester.ensureVisible(result);
        await tester.pumpAndSettle();
        await tap(tester, result);
        expect(maps.actions.single['place'], 'poi:76');
        tester.view.viewInsets = const FakeViewPadding();
        await tester.pumpAndSettle();
        expect(result, findsOneWidget);
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets(
      'map, list and copy controls are local for a viewer on $platform',
      (tester) async {
        maps.setMaps([mixedMap()]);
        await pumpFakeApp(
          tester,
          sharedMaps: maps,
          store: store,
          platform: platform,
          location: '/saved',
        );
        await tap(tester, find.text('Shared maps'));
        await tap(tester, find.text('Forest walk'));
        if (platform == TargetPlatform.iOS) {
          final label = find.text('Show on map');
          final indicator = find.byIcon(CupertinoIcons.minus_circle_fill);
          expect(
            tester.getRect(label).left - tester.getRect(indicator).right,
            closeTo(6, .1),
          );
          expect(
            tester.getSemantics(label).flagsCollection.isChecked,
            CheckedState.mixed,
          );
          expect(
            tester.getSize(find.byType(SharedVisibilityTile)).height,
            greaterThanOrEqualTo(44),
          );
        }
        await tap(tester, find.text('Show on map'));
        expect(maps.actions.single, {'action': 'visible', 'show': true});
        await tap(tester, find.text('Walks'));
        await tap(tester, find.text('Show on map'));
        expect(maps.actions.last, {
          'action': 'visible',
          'list': parent,
          'show': true,
        });
        await tap(tester, find.text('Picnics'));
        await tap(tester, find.text('Show on map'));
        expect(maps.actions.last, {
          'action': 'visible',
          'list': child,
          'show': true,
        });
        await tap(tester, find.byTooltip('Shared place options').first);
        expect(find.text('Edit place'), findsNothing);
        await tap(tester, find.text('Hide from map'));
        expect(maps.actions.last, {
          'action': 'visible',
          'list': child,
          'place': 'poi:42',
          'show': false,
        });
        await tap(tester, find.byTooltip('Shared place options').last);
        await tap(tester, find.text('Show on map').last);
        expect(maps.actions.last, {
          'action': 'visible',
          'list': child,
          'place': 'poi:76',
          'show': true,
        });
      },
    );
    testWidgets(
      'Layers keeps shared maps separate from Saved places on $platform',
      (tester) async {
        tester.view
          ..physicalSize = const Size(640, 320)
          ..devicePixelRatio = 1;
        addTearDown(tester.view.reset);
        await tester.pumpWidget(
          PremiumScope(
            entitlements: Entitlements(const NoPurchases()),
            child: StoreScope(
              store: store,
              child: SharedMapsScope(
                maps: maps,
                child: MaterialApp(
                  theme: appTheme(Brightness.light, platform: platform),
                  home: const Scaffold(body: LayerButton()),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();
        await tap(tester, find.byType(LayerButton));
        expect(find.text('Saved places'), findsOneWidget);
        expect(find.text('Shared maps'), findsOneWidget);
        expect(find.text('Off'), findsOneWidget);
        await tap(tester, find.text('Shared maps'));
        expect(find.text('Tea house'), findsNothing);
        expect(find.text('Tea shops'), findsNothing);
        expect(find.byType(PlaceLayersSheet), findsOneWidget);
        expect(find.text('Redwoods'), findsNothing);
        expect(find.byTooltip('Report map'), findsNothing);
        expect(find.byTooltip('Share map'), findsNothing);
        expect(find.byTooltip('Expand'), findsOneWidget);
        await tap(tester, find.text('Forest walk'));
        expect(maps.actions.single, {'action': 'visible', 'show': true});
        maps.setMaps([demoMap(visible: true, role: 'viewer')]);
        await tester.pumpAndSettle();
        if (platform == TargetPlatform.iOS) {
          expect(
            find.byIcon(CupertinoIcons.checkmark_circle_fill),
            findsOneWidget,
          );
        } else {
          expect(tester.widget<Checkbox>(find.byType(Checkbox)).value, isTrue);
        }
        await tap(tester, find.byTooltip('Expand'));
        await tap(tester, find.text('Redwoods'));
        expect(maps.actions.last, {
          'action': 'visible',
          'place': 'poi:42',
          'show': false,
        });
        await tester.binding.handlePopRoute();
        await tester.pumpAndSettle();
        expect(find.text('1 on'), findsNWidgets(2));
        await tap(tester, find.text('Saved places'));
        expect(find.text('Forest walk'), findsNothing);
        expect(find.text('Tea house'), findsOneWidget);
      },
    );
  }
}
