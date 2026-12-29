import 'dart:async';

import 'package:cardinal/explore/explore.dart';
import 'package:cardinal/explore/explore_sheet.dart';
import 'package:cardinal/explore/viewport.dart';
import 'package:cardinal/home/navigation_bar.dart';
import 'package:cardinal/map/explore_layer.dart';
import 'package:cardinal/map/map.dart';
import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/place/opening_hours.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoSearchTextField;
import 'package:drift/native.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geocoder/geocoder.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart'
    show SearchBar, ActionChip, InputChip;
import 'package:sparkle/sparkle.dart' show CameraState;

import '../fakes/fake_app.dart';
import '../fakes/fake_map.dart';

class PannableMap extends FakeMap {
  EdgeInsets padding = EdgeInsets.zero;

  @override
  void setPadding(EdgeInsets padding) => this.padding = padding;

  @override
  final ValueNotifier<int> cameraMoved = ValueNotifier(0);
}

class FakeSource extends ExploreSource {
  final requests = <(List<String>, String?)>[];
  late Completer<ExplorePlan?> current;

  @override
  Future<ExploreResponse> plan(List<String> selected, String? search) async {
    requests.add((selected, search));
    current = Completer<ExplorePlan?>();
    return (plan: await current.future, results: null);
  }

  void finish(
    List<(String, String)> options, {
    String? selection,
    String? label,
  }) => current.complete(
    ExplorePlan(
      requestChips: requests.last.$1,
      selection: selection == null
          ? null
          : ExploreChoice(expression: selection, label: label!),
      choices: [
        for (final option in options)
          ExploreChoice(label: option.$1, expression: option.$2),
      ],
    ),
  );

  void suggest(String label, String expression) =>
      finish([(label, expression)]);
}

class MapSource extends ExploreSource {
  MapSource() : super(viewport: () => null);

  int calls = 0;

  @override
  Future<ExploreResponse> plan(List<String> selected, String? search) async {
    calls++;
    return (
      plan: ExplorePlan(
        requestChips: selected,
        choices: const [ExploreChoice(label: 'Coffee', expression: 'coffee')],
      ),
      results: selected.isEmpty
          ? null
          : (
              places: const [
                Place(
                  id: 'poi:1',
                  kind: 'poi',
                  name: 'Coffee House',
                  center: LngLat(1, 1),
                ),
              ],
              message: null,
            ),
    );
  }
}

class OfflineSource extends FakeSource {
  final searches = <Completer<ExploreResults>>[];

  @override
  Future<ExploreResponse> plan(List<String> chips, String? search) async {
    final response = await super.plan(chips, search);
    if (chips.isEmpty) return response;
    final request = Completer<ExploreResults>();
    searches.add(request);
    return (plan: response.plan, results: await request.future);
  }
}

Future<void> pumpExplore(
  WidgetTester tester,
  FakeSource source, {
  FakeMap? map,
  OfflineMode? offlineMode,
  TargetPlatform platform = TargetPlatform.iOS,
  double width = 390,
  Brightness brightness = Brightness.light,
}) async {
  await pumpFakeApp(
    tester,
    platform: platform,
    offlineMode: offlineMode,
    map: map,
    brightness: brightness,
    size: Size(width, 844),
    exploreSource: source,
  );
  final tab = find.descendant(
    of: find.byType(AppNavigationBar),
    matching: find.text('Explore'),
  );
  await tester.tap(tab);
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 600));
  await tester.pump(const Duration(milliseconds: 300));
  expect(find.byType(ExploreSheet), findsOneWidget);
}

Future<void> frame(WidgetTester tester) async {
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 250));
}

// Reveal controls below the initial 30% sheet before interacting with them.
Future<void> raiseExplore(WidgetTester tester) async {
  final sheet = SheetScaffold.controllerOf(
    tester.element(find.byType(ExploreSheet)),
  );
  sheet.animateTo(const SheetAnchor.full());
  await tester.pumpAndSettle();
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    testWidgets(
      'Explore restores height on cancel and stays full after search on ${platform.name}',
      (tester) async {
        final source = FakeSource();
        await pumpExplore(tester, source, platform: platform);
        source.suggest('Coffee', 'coffee');
        await tester.pumpAndSettle();
        final context = tester.element(find.byType(ExploreSheet));
        final size = MediaQuery.sizeOf(context);
        final sheet = SheetScaffold.controllerOf(context);
        final range = sheet.ranges.single;
        expect(range.lower, closeTo(size.height * .3, 1));
        expect(range.upper, closeTo(size.height, 1));
        expect(sheet.extent, closeTo(range.lower, 1));
        await tester.timedDragFrom(
          Offset(size.width / 2, size.height - sheet.extent + 12),
          const Offset(0, -120),
          const Duration(seconds: 2),
        );
        final released = sheet.extent;
        await tester.pumpAndSettle();
        expect(sheet.extent, closeTo(released, 5));
        expect(sheet.extent, greaterThan(range.lower + 60));
        expect(sheet.restingIn, range.range);
        final height = sheet.extent;
        final android = platform == TargetPlatform.android;
        final field = find.byType(
          android ? SearchBar : CupertinoSearchTextField,
        );
        await tester.tap(field);
        await tester.pumpAndSettle();
        expect(sheet.extent, closeTo(range.upper, 1));
        await tester.tap(
          android ? find.byTooltip('Cancel') : find.text('Cancel'),
        );
        await tester.pumpAndSettle();
        expect(sheet.extent, closeTo(height, 1));
        await tester.tap(field);
        await tester.pumpAndSettle();
        await tester.enterText(field, 'coffee');
        await tester.testTextInput.receiveAction(TextInputAction.search);
        await frame(tester);
        expect(sheet.extent, closeTo(range.upper, 1));
        source.finish([], selection: 'coffee', label: 'Coffee');
        await tester.pumpAndSettle();
        expect(sheet.extent, closeTo(range.upper, 1));
      },
    );
    testWidgets('Explore appends and wraps filters on ${platform.name}', (
      tester,
    ) async {
      final source = FakeSource();
      await pumpExplore(tester, source, platform: platform, width: 360);
      source.suggest('Gym', 'gym');
      await tester.pumpAndSettle();
      await raiseExplore(tester);
      await tester.tap(find.text('Gym'));
      await frame(tester);
      source.suggest('Pool', 'pool');
      await tester.pumpAndSettle();
      await tester.tap(find.text('Pool'));
      await frame(tester);
      source.suggest('Wheelchair accessible', 'accessible');
      await tester.pumpAndSettle();
      await tester.tap(find.text('Wheelchair accessible'));
      await frame(tester);
      source.finish([]);
      await tester.pumpAndSettle();

      final gym = tester.getCenter(find.text('Gym'));
      final pool = tester.getCenter(find.text('Pool'));
      final accessible = find.text('Wheelchair accessible');
      expect(pool.dy, closeTo(gym.dy, 1));
      expect(pool.dx, greaterThan(gym.dx));
      expect(tester.getCenter(accessible).dy, greaterThan(pool.dy));
      await tester.tap(accessible);
      await frame(tester);
      expect(source.requests.last.$1, ['gym', 'pool']);
    });

    testWidgets('Explore remembers the tab on ${platform.name}', (
      tester,
    ) async {
      final source = MapSource();
      final map = PannableMap();
      await pumpFakeApp(
        tester,
        platform: platform,
        location: '/explore',
        size: const Size(390, 844),
        exploreSource: source,
        map: map,
      );
      await tester.pumpAndSettle();
      final context = tester.element(find.byType(ExploreSheet));
      final sheet = SheetScaffold.controllerOf(context);
      final overlays = MapScope.overlaysOf(context);
      final range = sheet.ranges.single;
      expect(sheet.extent, closeTo(844 * .3, 1));
      sheet.animateWithin(range.range, .6);
      await tester.pumpAndSettle();
      final height = sheet.extent;
      await tester.tap(find.text('Coffee'));
      await tester.pumpAndSettle();
      expect(overlays.explorePlaces!.single.id, 'poi:1');
      Future<void> tab(String name) async {
        await tester.tap(
          find.descendant(
            of: find.byType(AppNavigationBar),
            matching: find.text(name),
          ),
        );
        await tester.pumpAndSettle();
      }

      await tab('My Maps');
      expect(overlays.exploring, isFalse);
      final calls = source.calls;
      map.cameraMoved.value++;
      await tester.pump(const Duration(seconds: 1));
      expect(source.calls, calls);
      await tab('Explore');
      expect(sheet.extent, closeTo(height, 1));
      expect(find.text('Coffee House'), findsOneWidget);
      expect(overlays.explorePlaces!.single.id, 'poi:1');
      expect(source.calls, greaterThan(calls));

      await tester.tap(find.text('Coffee'));
      await tester.pumpAndSettle();
      await tab('Search');
      await tab('Explore');
      expect(find.text('Coffee House'), findsNothing);
      expect(overlays.exploring, isFalse);
    });
  }

  testWidgets('Explore keeps an unsubmitted draft without searching it', (
    tester,
  ) async {
    final source = FakeSource();
    await pumpExplore(tester, source);
    source.suggest('Coffee', 'coffee');
    await tester.pumpAndSettle();
    final field = find.byType(CupertinoSearchTextField);
    await tester.enterText(field, 'court');
    final router = GoRouter.of(tester.element(field));
    router.go('/saved');
    await tester.pumpAndSettle();
    router.go('/explore');
    await frame(tester);
    expect(source.requests.last.$2, isNull);
    source.suggest('Coffee', 'coffee');
    await tester.pumpAndSettle();
    expect(find.text('court'), findsOneWidget);
    expect(tester.testTextInput.isVisible, isFalse);
  });

  testWidgets('Android search offers choices and keeps prior filters', (
    tester,
  ) async {
    final source = FakeSource();
    await pumpExplore(
      tester,
      source,
      platform: TargetPlatform.android,
      width: 360,
    );
    source.suggest('Open now', 'open_now');
    await tester.pumpAndSettle();
    await raiseExplore(tester);
    await tester.tap(find.byType(ActionChip));
    await frame(tester);
    source.finish([]);
    await tester.pumpAndSettle();

    final field = find.byType(SearchBar);
    await tester.tap(field);
    await tester.pumpAndSettle();
    await tester.enterText(field, 'bouldering gym');
    await tester.testTextInput.receiveAction(TextInputAction.search);
    await frame(tester);
    expect(source.requests.last.$1, ['open_now']);
    expect(source.requests.last.$2, 'bouldering gym');
    source.finish([
      ('Climbing gym', 'climbing & sports_center'),
      ('Climbing', 'climbing'),
      ('Gym', 'gym'),
    ]);
    await tester.pumpAndSettle();
    expect(find.text('Did you mean…'), findsOneWidget);
    expect(find.byTooltip('Cancel'), findsOneWidget);
    await tester.tap(find.text('Climbing gym'));
    await frame(tester);
    expect(source.requests.last.$1, ['open_now', 'climbing & sports_center']);
    source.suggest('Indoors', 'indoor');
    await tester.pumpAndSettle();
    expect(find.byType(InputChip), findsNWidgets(2));
    expect(tester.widget<SearchBar>(field).controller!.text, isEmpty);
    expect(find.text('Open now'), findsOneWidget);
    expect(find.text('Climbing gym'), findsOneWidget);
    await tester.tap(find.text('Climbing gym'));
    await frame(tester);
    expect(source.requests.last.$1, ['open_now']);
    source.finish([]);
    await tester.pumpAndSettle();
  });

  test('hours use the place clock, including overnight and closing soon', () {
    final friday = DateTime(2026, 12, 18, 23, 59);
    final saturday = DateTime(2026, 12, 19, 0, 55);
    final weekly = OpeningHours.parse('Fr 17:00-01:00; Sa 10:00-17:00');
    expect(ExploreHours.openNow.matches(weekly, friday), isTrue);
    expect(ExploreHours.openNow.matches(weekly, saturday), isTrue);
    expect(
      ExploreHours.openNow.matches(weekly, DateTime(2026, 12, 19, 1)),
      isFalse,
    );
    expect(ExploreHours.open24Hours.matches(weekly, saturday), isFalse);
    for (final filter in ExploreHours.values) {
      expect(filter.matches(null, friday), isFalse);
      expect(
        filter.matches(OpeningHours.parse('sunrise-sunset'), friday),
        isFalse,
      );
      expect(filter.matches(OpeningHours.parse('24/7'), friday), isTrue);
      expect(
        filter.matches(OpeningHours.parse('Mo-Su 00:00-24:00'), friday),
        isTrue,
      );
    }
  });

  test('personalization reads current data, respects history deletion and deduplicates Saved', () async {
    final store = Store(CardinalDatabase(NativeDatabase.memory()));
    addTearDown(store.close);
    final source = ExploreSource(store: store);
    final a = Place(
      id: 'a',
      kind: 'poi',
      center: const LngLat(0, 0),
      tags: const {
        'amenity': 'restaurant',
        'name': 'Private name',
        'diet:vegan': 'yes',
      },
    );
    final b = Place(
      id: 'b',
      kind: 'poi',
      center: const LngLat(0, 0),
      tags: const {'shop': 'bakery'},
    );
    for (final place in [a, b]) {
      await store.places.put(place);
      await store.recentSearches.record(place);
    }
    await store.saved.savePlace(a.id);
    source.remember(['coffee']);
    final first = await source.context(const {'amenity', 'shop'});
    expect(first.saved, [
      {'amenity': 'restaurant'},
    ]);
    expect(first.recent, [b.tags]);
    expect(first.selections, hasLength(1));
    await store.settings.set(saveSearchHistory, false);
    final second = await source.context(const {'amenity', 'shop'});
    expect(second.saved, [
      {'amenity': 'restaurant'},
    ]);
    expect(second.recent, isEmpty);
    expect(second.selections, isEmpty);
    await store.settings.set(saveSearchHistory, true);
    expect(
      (await source.context(const {'amenity', 'shop'})).selections,
      isEmpty,
    );
  });

  testWidgets('a failed refinement keeps pins only for the same viewport', (
    tester,
  ) async {
    final source = OfflineSource();
    final map = PannableMap();
    await pumpExplore(tester, source, map: map);
    source.suggest('Coffee', 'coffee');
    await frame(tester);
    await tester.tap(find.text('Coffee'));
    source.finish([]);
    await frame(tester);
    source.searches.single.complete((
      places: const [
        Place(id: 'poi:1', kind: 'poi', name: 'Cafe', center: LngLat(1, 1)),
      ],
      message: null,
    ));
    await tester.pumpAndSettle();
    final field = find.byType(CupertinoSearchTextField);
    await tester.tap(field);
    await tester.enterText(field, 'draft');
    await tester.testTextInput.receiveAction(TextInputAction.search);
    await frame(tester);
    List pins() => (map.geoJson[exploreSource] as Map)['features'] as List;
    expect(pins(), hasLength(1));
    expect(find.text('Cafe'), findsOneWidget);
    map.cameraMoved.value++;
    await tester.pump(const Duration(seconds: 1));
    source.current.completeError(StateError('lookup failed'));
    await tester.pumpAndSettle();
    expect(find.text('Try again'), findsOneWidget);
    expect(find.text('Cafe'), findsNothing);
    expect(pins(), isEmpty);
  });

  testWidgets(
    'a pan supersedes a place search and the new result opens its place card',
    (tester) async {
      final source = OfflineSource();
      final map = PannableMap();
      await pumpExplore(tester, source, map: map);
      source.suggest('Coffee', 'coffee');
      await frame(tester);
      await tester.tap(find.text('Coffee'));
      await frame(tester);
      source.finish([]);
      await frame(tester);
      expect(source.searches, hasLength(1));
      map.cameraMoved.value++;
      await tester.pump(const Duration(seconds: 1));
      source.finish([]);
      await frame(tester);
      expect(source.searches, hasLength(2));
      final place = Place(
        id: 'poi:101',
        kind: 'poi',
        name: 'Coffee House',
        center: const LngLat(-122.326, 47.613),
        tags: const {'amenity': 'cafe'},
      );
      source.searches.last.complete((places: [place], message: null));
      await frame(tester);
      source.searches.first.complete((
        places: <Place>[],
        message: "Old viewport",
      ));
      await tester.pumpAndSettle();
      expect(find.text('Old viewport'), findsNothing);
      expect(find.text('Places in this area'), findsOneWidget);
      final overlays = MapScope.overlaysOf(
        tester.element(find.byType(ExploreSheet)),
      );
      List pins() => (map.geoJson[exploreSource] as Map)['features'] as List;
      expect(pins().single['properties']['place'], place.id);
      expect(overlays.shown, isFalse);
      await tester.tap(find.text('Coffee House'));
      await tester.pumpAndSettle();
      expect(find.widgetWithText(PlacePage, 'Coffee House'), findsOneWidget);
      expect(pins(), isEmpty);
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(find.text('Coffee'), findsOneWidget);
      expect(pins().single['properties']['place'], place.id);

      // Crossing the edge of a download should change the list and pins together.
      map.cameraMoved.value++;
      await tester.pump(const Duration(seconds: 1));
      source.finish([]);
      await frame(tester);
      source.searches.last.complete((
        places: const <Place>[],
        message: 'Download this area to explore offline',
      ));
      await tester.pumpAndSettle();
      expect(
        find.text('Download this area to explore offline'),
        findsOneWidget,
      );
      expect(find.text('Coffee House'), findsNothing);
      expect(pins(), isEmpty);

      map.cameraMoved.value++;
      await tester.pump(const Duration(seconds: 1));
      source.finish([]);
      await frame(tester);
      source.searches.last.complete((places: [place], message: null));
      await tester.pumpAndSettle();
      expect(find.text('Coffee House'), findsOneWidget);
      expect(pins().single['properties']['place'], place.id);
      await tester.tap(find.text('Coffee'));
      await frame(tester);
      expect(overlays.shown, isTrue);
      expect(pins(), isEmpty);
      source.finish([]);
      await tester.pumpAndSettle();
    },
  );

  for (final fromPin in [false, true]) {
    testWidgets(
      'X restores Explore after opening a ${fromPin ? "map pin over a collapsed sheet" : "list result"}',
      (tester) async {
        final source = OfflineSource();
        final map = PannableMap();
        await pumpExplore(
          tester,
          source,
          map: map,
          platform: TargetPlatform.android,
        );
        final context = tester.element(find.byType(ExploreSheet));
        final router = GoRouter.of(context);
        final sheet = SheetScaffold.controllerOf(context);
        source.suggest('Coffee', 'coffee');
        await tester.pumpAndSettle();
        await raiseExplore(tester);
        await tester.tap(find.text('Coffee'));
        await tester.pump();
        source.finish([]);
        await tester.pump();
        const place = Place(
          id: 'poi:101',
          kind: 'poi',
          name: 'Coffee House',
          center: LngLat(-122.326, 47.613),
          tags: {'amenity': 'cafe'},
        );
        source.searches.single.complete((places: [place], message: null));
        await tester.pumpAndSettle();
        if (fromPin) {
          sheet.animateTo(const SheetAnchor.collapsed());
          await tester.pumpAndSettle();
          expect(sheet.isCollapsed, isTrue);
          await StoreScope.of(context).places.put(place);
          openPlaceFromMap(router, place.id);
        } else {
          sheet.animateTo(const SheetAnchor.full());
          await tester.pumpAndSettle();
          await tester.tap(find.text('Coffee House'));
        }
        await tester.pumpAndSettle();
        expect(find.byType(PlacePage), findsOneWidget);
        await tester.tap(find.byTooltip('Close'));
        await tester.pumpAndSettle();
        expect(router.state.uri.path, '/explore');
        expect(sheet.isCollapsed, isFalse);
        expect(find.text('Coffee'), findsOneWidget);
        expect(MapScope.overlaysOf(context).explorePlaces!.single.id, place.id);
      },
    );
  }

  for (final (width, height) in [
    (390.0, 844.0),
    (390.0, 568.0),
    (900.0, 844.0),
  ]) {
    testWidgets('Explore uses the map under system bars at $width × $height', (
      tester,
    ) async {
      final map = FakeMap()
        ..hasGround = true
        ..cameraState = const CameraState(
          lng: 0,
          lat: 0,
          zoom: 15,
          bearing: 0,
          pitch: 0,
        );
      final source = FakeSource();
      await pumpExplore(
        tester,
        source,
        map: map,
        width: width,
        platform: TargetPlatform.android,
      );
      source.finish([]);
      final view = tester.view;
      view.physicalSize = Size(width, height) * view.devicePixelRatio;
      view.padding = view.viewPadding = const FakeViewPadding(
        top: 96,
        right: 32,
        bottom: 48,
      );
      await tester.pumpAndSettle();
      final context = tester.element(find.byType(ExploreSheet));
      final viewport = exploreViewport(context);
      final sheet = SheetScaffold.controllerOf(context);
      sheet.animateTo(sheet.ranges.single.range.from);
      await tester.pumpAndSettle();
      // FakeMap projects each screen pixel to a hundredth of a degree.
      final bar = tester.getRect(find.byType(AppNavigationBar));
      final bounds = viewport()!;
      expect(bounds.south, 0);
      expect(bounds.east, width / 100);
      if (bar.width == width) {
        expect(bounds.west, 0);
        if (height == 568) expect(sheet.extent, greaterThan(height * .3));
        expect(bounds.north, (height - sheet.extent) / 100);
        sheet.animateTo(const SheetAnchor.full());
        await tester.pumpAndSettle();
        expect(viewport(), bounds);
        view.viewInsets = const FakeViewPadding(bottom: 450);
        await tester.pumpAndSettle();
        expect(viewport(), bounds);
        view.resetViewInsets();
        await tester.pumpAndSettle();
      } else {
        // A docked sheet leaves the full height visible to its right.
        expect(bounds.west, bar.right / 100);
        expect(bounds.north, height / 100);
      }
      sheet.animateTo(const SheetAnchor.collapsed());
      await tester.pumpAndSettle();
      expect(viewport()!.west, 0);
      expect(viewport()!.north, (bar.width == width ? bar.top : height) / 100);
    });
  }

  testWidgets('raising Explore keeps the minimum inset, pins and query area', (
    tester,
  ) async {
    final map = PannableMap()
      ..hasGround = true
      ..cameraState = const CameraState(
        lng: 0,
        lat: 0,
        zoom: 15,
        bearing: 0,
        pitch: 0,
      );
    final source = MapSource();
    await pumpFakeApp(
      tester,
      location: '/explore',
      map: map,
      platform: TargetPlatform.android,
      exploreSource: source,
      mapBody: CardinalMap(
        controller: map,
        prepare: (_, _, _) async => [],
        render: (_) => const SizedBox.expand(),
      ),
    );
    await tester.pumpAndSettle();
    final context = tester.element(find.byType(ExploreSheet));
    final sheet = SheetScaffold.controllerOf(context);
    final range = sheet.ranges.single;
    final viewport = exploreViewport(context);
    await raiseExplore(tester);
    await tester.tap(find.text('Coffee'));
    await tester.pumpAndSettle();
    sheet.animateTo(range.range.from);
    await tester.pumpAndSettle();
    await tester.pump(const Duration(seconds: 1));
    final minimum = viewport()!;
    expect(map.padding.bottom, range.lower);
    final calls = source.calls;

    for (final fraction in [.5, 1.0, 0.0]) {
      sheet.animateWithin(range.range, fraction);
      await tester.pumpAndSettle();
      await tester.pump(const Duration(seconds: 1));
      expect(sheet.extent, closeTo(range.extentAt(fraction), 1));
      expect(viewport(), minimum);
      expect(map.padding.bottom, range.lower);
      expect(source.calls, calls, reason: 'fraction $fraction');
      expect(MapScope.overlaysOf(context).explorePlaces!.single.id, 'poi:1');
      expect(find.text('Coffee'), findsOneWidget);
    }
    map.cameraMoved.value++;
    await tester.pump(const Duration(seconds: 1));
    expect(source.calls, calls + 1);
    await tester.pumpAndSettle();

    // The place card still moves the camera with its own height.
    sheet.animateTo(const SheetAnchor.full());
    await tester.pumpAndSettle();
    await tester.tap(find.text('Coffee House'));
    await tester.pumpAndSettle();
    expect(find.byType(PlacePage), findsOneWidget);
    expect(map.padding.bottom, sheet.extent);
    await tester.tap(find.byTooltip('Close'));
    await tester.pumpAndSettle();
    expect(map.padding.bottom, range.lower);
    expect(viewport(), minimum);
  });

  testWidgets('a docked pan while editing refreshes only accepted filters', (
    tester,
  ) async {
    final source = FakeSource();
    final map = PannableMap();
    await pumpExplore(tester, source, map: map, width: 1200);
    source.suggest('Coffee', 'coffee');
    await tester.pumpAndSettle();
    await tester.tap(find.text('Coffee'));
    await frame(tester);
    source.suggest('Wi-Fi', 'wifi');
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(CupertinoSearchTextField), 'draft');
    await frame(tester);
    map.cameraMoved.value++;
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('draft'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await frame(tester);
    expect(source.requests, hasLength(3));
    expect(source.requests.last.$1, ['coffee']);
    expect(source.requests.last.$2, isNull);
    source.suggest('Takeout', 'takeout');
    await tester.pumpAndSettle();
    expect(find.text('Takeout'), findsOneWidget);
  });

  testWidgets('pans refresh once per second and once for the last position', (
    tester,
  ) async {
    final source = FakeSource();
    final map = PannableMap();
    await pumpExplore(tester, source, map: map);
    source.suggest('Coffee', 'coffee');
    await tester.pumpAndSettle();
    for (var tick = 1; tick <= 21; tick++) {
      map.cameraMoved.value++;
      await tester.pump(const Duration(milliseconds: 100));
      expect(source.requests, hasLength(1 + tick ~/ 10));
      if (tick % 10 == 0) {
        source.suggest('Coffee', 'coffee');
        await tester.pump();
      }
    }
    await tester.pump(const Duration(milliseconds: 900));
    expect(source.requests, hasLength(4));
    source.suggest('Coffee', 'coffee');
    await tester.pump(const Duration(seconds: 1));
    expect(source.requests, hasLength(4));
  });

  testWidgets(
    'online and offline places follow camera movements and mode changes',
    (tester) async {
      final mode = OfflineMode.fixed(false);
      addTearDown(mode.dispose);
      final source = FakeSource();
      final map = PannableMap();
      await pumpExplore(tester, source, map: map, offlineMode: mode);
      source.suggest('Trailhead', 'trailhead');
      await tester.pumpAndSettle();
      await tester.tap(find.text('Trailhead'));
      await frame(tester);
      source.suggest('No fee', 'free');
      await tester.pumpAndSettle();
      map.cameraMoved.value++;
      await tester.pump(const Duration(seconds: 1));
      expect(source.requests, hasLength(3));
      source.suggest('No fee', 'free');
      await mode.set(true);
      await frame(tester);
      expect(source.requests.last.$1, ['trailhead']);
      expect(source.requests, hasLength(4));
      source.finish([]);
      await tester.pumpAndSettle();
      await mode.set(false);
      await frame(tester);
      source.suggest('No fee', 'free');
      await tester.pumpAndSettle();
      expect(find.text('No fee'), findsOneWidget);
      expect(source.requests.last.$1, ['trailhead']);
    },
  );

  testWidgets(
    'a mid-pan refresh preserves selections and ignores stale results',
    (tester) async {
      final source = FakeSource();
      final map = PannableMap();
      await pumpExplore(tester, source, map: map);
      source.suggest('Coffee', 'coffee');
      await frame(tester);
      await tester.tap(find.text('Coffee'));
      await frame(tester);
      source.suggest('Wi-Fi', 'wifi');
      await frame(tester);
      await raiseExplore(tester);
      map.cameraMoved.value++;
      await tester.pump(const Duration(milliseconds: 900));
      map.cameraMoved.value++;
      await tester.pump(const Duration(milliseconds: 99));
      expect(source.requests, hasLength(2));
      await tester.pump(const Duration(milliseconds: 1));
      expect(source.requests, hasLength(3));
      expect(source.requests.last.$1, ['coffee']);
      expect(find.text('Wi-Fi'), findsOneWidget);
      final old = source.current;
      await tester.tap(find.text('Wi-Fi'));
      await frame(tester);
      old.complete(
        const ExplorePlan(
          requestChips: [],
          choices: [ExploreChoice(label: 'Stale', expression: 'stale')],
        ),
      );
      source.suggest('Open now', 'open_now');
      await tester.pumpAndSettle();
      expect(find.text('Stale'), findsNothing);
      expect(find.text('Open now'), findsOneWidget);
      expect(source.requests.last.$1, ['coffee', 'wifi']);
    },
  );

  testWidgets(
    'a typed failure retries the same search, an empty plan does not retry',
    (tester) async {
      final source = FakeSource();
      await pumpExplore(tester, source);
      source.finish([]);
      await frame(tester);
      expect(find.text('Try again'), findsNothing);
      final field = find.byType(CupertinoSearchTextField);
      await tester.enterText(field, 'pizza');
      await tester.testTextInput.receiveAction(TextInputAction.search);
      await frame(tester);
      source.current.completeError(StateError('failed'));
      await tester.pumpAndSettle();
      await raiseExplore(tester);
      await tester.tap(find.text('Try again'));
      await frame(tester);
      expect(source.requests.last.$2, 'pizza');
      source.finish([], selection: 'pizza', label: 'Pizza');
      await tester.pumpAndSettle();
      expect(source.requests, hasLength(3));
      expect(find.text('Try again'), findsNothing);
      expect(
        tester.widget<CupertinoSearchTextField>(field).controller!.text,
        isEmpty,
      );
    },
  );

  testWidgets('an inferred destination stays a choice until tapped', (
    tester,
  ) async {
    final source = FakeSource();
    await pumpExplore(tester, source);
    source.suggest('Open now', 'open_now');
    await frame(tester);
    await tester.tap(find.text('Open now'));
    await frame(tester);
    source.finish([]);
    await frame(tester);
    final field = find.byType(CupertinoSearchTextField);
    await tester.enterText(field, 'bouldering gym');
    await tester.testTextInput.receiveAction(TextInputAction.search);
    await frame(tester);
    source.finish([
      ('Climbing gym', 'climbing & sports_center'),
      ('Climbing', 'climbing'),
      ('Gym', 'gym'),
    ]);
    await tester.pumpAndSettle();
    expect(find.text('Did you mean…'), findsOneWidget);
    expect(find.text('Gym'), findsOneWidget);
    expect(find.text('Climbing'), findsOneWidget);
    expect(
      tester.widget<CupertinoSearchTextField>(field).controller!.text,
      'bouldering gym',
    );
    expect(find.text('Open now'), findsOneWidget);
    await raiseExplore(tester);
    await tester.tap(find.text('Climbing gym'));
    await frame(tester);
    expect(source.requests.last.$1, ['open_now', 'climbing & sports_center']);
    expect(source.requests.last.$2, isNull);
    expect(
      tester.widget<CupertinoSearchTextField>(field).controller!.text,
      isEmpty,
    );
    source.finish([]);
    await tester.pumpAndSettle();
    expect(find.text('Did you mean…'), findsNothing);
    expect(find.text('Open now'), findsOneWidget);
    expect(find.text('Climbing gym'), findsOneWidget);
  });

  testWidgets('a confident match shows its actual label and refinements', (
    tester,
  ) async {
    final source = FakeSource();
    await pumpExplore(tester, source);
    source.finish([]);
    await frame(tester);
    final field = find.byType(CupertinoSearchTextField);
    await tester.enterText(field, 'bouldering');
    await tester.testTextInput.receiveAction(TextInputAction.search);
    await frame(tester);
    source.finish(
      [('Outdoors', 'outdoor')],
      selection: 'climbing',
      label: 'Climbing',
    );
    await tester.pumpAndSettle();
    expect(find.text('Climbing'), findsOneWidget);
    expect(find.text('Outdoors'), findsOneWidget);
    expect(find.text('Did you mean…'), findsNothing);
    expect(
      tester.widget<CupertinoSearchTextField>(field).controller!.text,
      isEmpty,
    );
  });

  testWidgets('cancel a choice without changing the active filters', (
    tester,
  ) async {
    final source = FakeSource();
    await pumpExplore(tester, source, width: 320, brightness: Brightness.dark);
    source.suggest('Open now', 'open_now');
    await frame(tester);
    await tester.tap(find.text('Open now'));
    await frame(tester);
    source.finish([]);
    await frame(tester);
    final field = find.byType(CupertinoSearchTextField);
    await tester.enterText(field, 'bouldering gym');
    await tester.testTextInput.receiveAction(TextInputAction.search);
    await frame(tester);
    source.finish([
      ('Climbing gym', 'climbing & sports_center'),
      ('Climbing', 'climbing'),
      ('Gym', 'gym'),
    ]);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Cancel'));
    await frame(tester);
    expect(source.requests.last.$1, ['open_now']);
    expect(source.requests.last.$2, isNull);
    source.suggest('Coffee', 'coffee');
    await tester.pumpAndSettle();
    expect(find.text('Climbing gym'), findsNothing);
    expect(find.text('Did you mean…'), findsNothing);
    expect(find.text('Coffee'), findsOneWidget);
    expect(find.text('Open now'), findsOneWidget);
  });

  testWidgets('hours remain selected when a typed destination is added', (
    tester,
  ) async {
    final source = FakeSource();
    await pumpExplore(tester, source);
    source.finish([
      ('Open now', 'open_now'),
      ('Open 24 hours', 'open_24_hours'),
    ]);
    await frame(tester);
    expect(find.text('Open 24 hours'), findsOneWidget);
    expect(find.text('Airmail query'), findsNothing);
    await tester.tap(find.text('Open now'));
    await frame(tester);
    expect(source.requests.last.$1, ['open_now']);
    await tester.enterText(find.byType(CupertinoSearchTextField), 'coffee');
    await tester.testTextInput.receiveAction(TextInputAction.search);
    await frame(tester);
    source.finish([], selection: 'coffee', label: 'Coffee');
    await tester.pumpAndSettle();
    expect(find.text('Open now'), findsOneWidget);
    expect(find.text('Coffee'), findsOneWidget);
  });

  test(
    'device hour is sampled on each request and no query text is retained',
    () async {
      var now = DateTime(2026, 12, 19, 8, 30);
      final source = ExploreSource(clock: () => now);
      expect((await source.context(const {'amenity', 'shop'})).hour, 8);
      now = DateTime(2026, 12, 20, 17, 5);
      source.remember(['coffee', 'vegan_options']);
      final context = await source.context(const {'amenity', 'shop'});
      expect(context.hour, 17);
      expect(context.selections, [
        ['coffee', 'vegan_options'],
      ]);
    },
  );

  testWidgets(
    'collapsing preserves active chips and reopening keeps the same suggestions',
    (tester) async {
      final source = FakeSource();
      await pumpExplore(tester, source);
      source.suggest('Coffee', 'coffee');
      await frame(tester);
      await tester.tap(find.text('Coffee'));
      await frame(tester);
      source.suggest('Wi-Fi', 'wifi');

      await tester.pumpAndSettle();
      final sheet = SheetScaffold.controllerOf(
        tester.element(find.byType(ExploreSheet)),
      );
      sheet.animateTo(const SheetAnchor.collapsed());
      await tester.pumpAndSettle();
      expect(sheet.isCollapsed, isTrue);
      await tester.tap(
        find.descendant(
          of: find.byType(AppNavigationBar),
          matching: find.text('Explore'),
        ),
      );
      await tester.pumpAndSettle();
      expect(sheet.isCollapsed, isFalse);
      expect(find.text('Coffee'), findsOneWidget);
      expect(source.requests, hasLength(2));
    },
  );

  testWidgets(
    'deduplicates and refreshes for each selection, removal and clear',
    (tester) async {
      final source = FakeSource();
      await pumpExplore(tester, source);
      expect(source.requests.single.$1, isEmpty);
      source.finish([
        ('Coffee', 'coffee'),
        ('Museums', 'museum'),
        ('Duplicate', 'coffee'),
      ]);
      await frame(tester);
      expect(find.text('Duplicate'), findsNothing);
      await tester.tap(find.text('Museums'));
      await frame(tester);
      expect(source.requests.last.$1, ['museum']);
      expect(find.text('Museums'), findsOneWidget);
      source.finish([
        ('Museums', 'museum'),
        ('Accessible', 'wheelchair_accessible'),
      ]);
      await frame(tester);
      expect(find.text('Museums'), findsOneWidget);

      await raiseExplore(tester);
      await tester.tap(find.text('Accessible'));
      await frame(tester);
      expect(source.requests.last.$1, ['museum', 'wheelchair_accessible']);
      await tester.tap(find.text('Museums'));
      await frame(tester);
      expect(source.requests.last.$1, ['wheelchair_accessible']);
      source.suggest('Coffee', 'coffee');
      await frame(tester);
      await tester.tap(find.text('Coffee'));
      await frame(tester);
      await tester.tap(find.text('Clear all'));
      await frame(tester);
      expect(source.requests.last.$1, isEmpty);
      expect(find.text('Airmail query'), findsNothing);
      expect(source.requests, hasLength(6));
      await tester.tap(
        find.descendant(
          of: find.byType(AppNavigationBar),
          matching: find.text('My Maps'),
        ),
      );
      await tester.pumpAndSettle();
      source.suggest('Late', 'coffee');
      await frame(tester);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'typed requests preserve prior chips and display the inferred destination',
    (tester) async {
      final source = FakeSource();
      await pumpExplore(tester, source);
      source.suggest('Accessible', 'wheelchair_accessible');
      await frame(tester);
      await tester.tap(find.text('Accessible'));
      await frame(tester);
      final field = find.byType(CupertinoSearchTextField);
      final sheet = SheetScaffold.controllerOf(tester.element(field));
      final previousHeight = sheet.extent;
      await tester.tap(field);
      await frame(tester);
      expect(sheet.extent, greaterThan(previousHeight));
      await tester.enterText(field, 'take-out');
      await tester.testTextInput.receiveAction(TextInputAction.search);
      await frame(tester);
      expect(source.requests.last.$2, 'take-out');
      expect(find.text('Accessible'), findsOneWidget);
      source.finish(
        [('Open now', 'open_now')],
        selection: 'takeout',
        label: 'Takeout',
      );

      await tester.pumpAndSettle();
      expect(sheet.extent, closeTo(sheet.ranges.single.upper, 1));
      expect(find.text('Takeout'), findsOneWidget);
      expect(find.text('Accessible'), findsOneWidget);
      expect(find.text('Open now'), findsOneWidget);
      expect(find.text('Airmail query'), findsNothing);
      await tester.tap(find.text('Takeout'));
      await frame(tester);
      expect(source.requests.last.$1, ['wheelchair_accessible']);
    },
  );

  testWidgets(
    'unsupported searches stay editable, changing the input cancels a pending search',
    (tester) async {
      final source = FakeSource();
      await pumpExplore(tester, source);
      final field = find.byType(CupertinoSearchTextField);
      await tester.enterText(field, 'something else');
      await tester.testTextInput.receiveAction(TextInputAction.search);
      await frame(tester);
      source.current.complete(null);
      await tester.pumpAndSettle();
      expect(
        find.text('Try describing the place another way.'),
        findsOneWidget,
      );
      expect(find.text('something else'), findsOneWidget);
      expect(find.text('Airmail query'), findsNothing);
      await tester.enterText(field, 'coffee');
      await tester.testTextInput.receiveAction(TextInputAction.search);
      await frame(tester);
      final old = source.current;
      await tester.enterText(field, 'park');
      await frame(tester);
      old.complete(
        const ExplorePlan(
          requestChips: [],
          selection: ExploreChoice(label: 'Coffee', expression: 'coffee'),
          choices: [],
        ),
      );
      source.finish([]);
      await frame(tester);
      expect(find.text('park'), findsOneWidget);
      expect(find.text('Airmail query'), findsNothing);
    },
  );

  testWidgets(
    'failed ranking can retry and long labels fit a narrow dark sheet',
    (tester) async {
      final source = FakeSource();
      await pumpExplore(
        tester,
        source,
        width: 320,
        brightness: Brightness.dark,
      );
      source.current.completeError(StateError('failed'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Couldn’t load suggestions'), findsOneWidget);
      await raiseExplore(tester);
      await tester.tap(find.text('Try again'));
      await frame(tester);
      expect(source.requests, hasLength(2));
      tester.platformDispatcher.textScaleFactorTestValue = 2.0;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      source.suggest('Accessible museums and galleries', 'museum');

      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
    },
  );
}
