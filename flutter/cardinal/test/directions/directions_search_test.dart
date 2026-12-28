import 'dart:async';

import 'package:cardinal/directions/directions_page.dart';
import 'package:cardinal/geocoder/geocoder.dart' show Viewport;
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/settings/settings_page.dart' show settingsLocation;
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart' hide Viewport;

import '../fakes/fake_app.dart';
import '../fakes/fake_geocoder.dart';
import '../fakes/fake_location.dart';
import '../fakes/fake_place_store.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_saved_store.dart';
import '../fakes/fake_transit.dart';
import 'picker_harness.dart' show destination, here, viaFreeway;

const _garage = Place(
  id: 'poi:2',
  kind: 'poi',
  name: 'Parkside garage',
  center: LngLat(1, 3),
);
const _hotel = Place(
  id: 'poi:3',
  kind: 'poi',
  name: 'Parkside hotel',
  center: LngLat(1, 3.5),
);

/// The test can answer searches in any order, even for identical queries.
class _Geocoder extends FakeGeocoder {
  final answers = <Completer<List<Place>>>[];

  @override
  Future<List<Place>> search(
    String query, {
    LngLat? focus,
    Viewport? viewport,
    String? lang,
    bool prefix = false,
    bool typos = false,
    int? limit,
    Future<void>? abort,
  }) {
    asked.add(query);
    final answer = Completer<List<Place>>();
    answers.add(answer);
    return answer.future;
  }
}

class _Places extends FakePlaceStore {
  final chosen = <Place>[];
  Completer<void>? writing;

  @override
  Future<Place> put(Place place, {bool Function(Place)? replaceIf}) async {
    chosen.add(place);
    await writing?.future;
    return super.put(place, replaceIf: replaceIf);
  }
}

void main() {
  const debounce = Duration(milliseconds: 300);
  final input = find.byType(EditableText);
  late _Places places;
  late _Geocoder offline;
  late _Geocoder online;
  late OfflineMode mode;
  late FakeRoutes routes;
  late GoRouter router;

  Future<void> edit(WidgetTester tester, String field) async {
    await tester.tap(find.text(field));
    await tester.pumpAndSettle();
    expect(input, findsOneWidget);
  }

  Future<void> open(
    WidgetTester tester, {
    TargetPlatform platform = TargetPlatform.iOS,
    String field = 'To',
  }) async {
    offline = _Geocoder();
    online = _Geocoder();
    mode = OfflineMode.fixed(true);
    routes = FakeRoutes(immediately: [viaFreeway]);
    places = _Places();
    await places.put(destination);
    router = await pumpFakeApp(
      tester,
      platform: platform,
      store: Store.withoutDatabase(
        places: places,
        saved: FakeSavedStore(places),
      ),
      locationSource: FakeLocation(now: here),
      routes: routes,
      transit: FakeTransit(immediately: fakePlan(journeys: 1)),
      offline: offline,
      online: online,
      offlineMode: mode,
    );
    await tester.pumpAndSettle();
    unawaited(router.push(directionsLocation(destination.id)));
    await tester.pumpAndSettle();
    await edit(tester, field);
    places.chosen.clear();
    routes.asked.clear();
  }

  Future<void> submit(WidgetTester tester) async {
    await tester.showKeyboard(input);
    await tester.testTextInput.receiveAction(TextInputAction.search);
    await tester.pump();
  }

  Future<void> showGarage(WidgetTester tester) async {
    await tester.enterText(input, 'Parkside');
    await tester.pump(debounce);
    offline.answers.single.complete([_garage]);
    await tester.pump();
    expect(find.text('Parkside garage'), findsOneWidget);
  }

  void stillEditing() {
    expect(input, findsOneWidget);
    expect(places.chosen, isEmpty);
    expect(routes.asked, isEmpty);
  }

  for (final platform in [TargetPlatform.iOS, TargetPlatform.android]) {
    testWidgets(
      'Search ignores retained results after failure on ${platform.name}',
      (tester) async {
        await open(tester, platform: platform);
        await showGarage(tester);
        await tester.enterText(input, 'Parkside hotel');
        await tester.pump(debounce);
        offline.answers.last.completeError(StateError('offline'));
        await tester.pump(const Duration(seconds: 30));
        expect(find.textContaining('Search failed'), findsOneWidget);
        expect(find.text('Parkside garage'), findsOneWidget);
        await submit(tester);
        stillEditing();
        expect(offline.asked, ['Parkside', 'Parkside hotel']);

        // An explicit tap on a retained row still chooses it.
        await tester.tap(find.text('Parkside garage'));
        await tester.pumpAndSettle();
        expect(places.chosen, [_garage]);
        expect(routes.asked.last.to, _garage.center);
      },
    );

    testWidgets('Search waits through debounce on ${platform.name}', (
      tester,
    ) async {
      await open(tester, platform: platform);
      await showGarage(tester);
      await tester.enterText(input, 'Parkside hotel');
      await submit(tester);
      stillEditing();
      await tester.pump(debounce);
      expect(offline.asked, ['Parkside', 'Parkside hotel']);
      offline.answers.last.complete([_hotel, _garage]);
      await tester.pumpAndSettle();
      expect(places.chosen, [_hotel]);
      expect(routes.asked.last.to, _hotel.center);
      expect(input, findsNothing);
    });
  }

  testWidgets('only the newest request can satisfy a queued Search', (
    tester,
  ) async {
    await open(tester, field: 'From');
    await tester.enterText(input, 'Parkside');
    await tester.pump(debounce);
    await tester.enterText(input, 'Parkside hotel');
    await tester.pump(debounce);
    await submit(tester);
    offline.answers.first.complete([_garage]);
    await tester.pump();
    stillEditing();
    await submit(tester);
    await tester.pump(const Duration(milliseconds: 999));
    offline.answers.last.complete([_hotel]);
    await tester.pump();
    expect(places.chosen, [_hotel]);
    expect(routes.asked.last.from, _hotel.center);
    expect(offline.asked, ['Parkside', 'Parkside hotel']);
  });

  testWidgets(
    'Search expires one second after the first press even if pressed again',
    (tester) async {
      await open(tester);
      await tester.enterText(input, 'Parkside');
      await submit(tester);
      await tester.pump(const Duration(milliseconds: 600));
      await submit(tester);
      await tester.pump(const Duration(milliseconds: 400));
      offline.answers.single.complete([_garage, _hotel]);
      await tester.pump();
      stillEditing();
      // Once results have arrived a fresh press acts immediately.
      await submit(tester);
      expect(places.chosen, [_garage]);
      expect(routes.asked.last.to, _garage.center);
    },
  );

  testWidgets('after expiry a new press can wait for the same lookup', (
    tester,
  ) async {
    await open(tester);
    await tester.enterText(input, 'Parkside hotel');
    await submit(tester);
    await tester.pump(const Duration(milliseconds: 1001));
    stillEditing();
    await submit(tester);
    await tester.pump(debounce);
    offline.answers.single.complete([_hotel]);
    await tester.pumpAndSettle();
    expect(places.chosen, [_hotel]);
    expect(routes.asked.last.to, _hotel.center);
    expect(offline.asked, ['Parkside hotel']);
  });

  testWidgets('an earlier error during debounce leaves the new Search queued', (
    tester,
  ) async {
    await open(tester);
    await tester.enterText(input, 'Parkside');
    await tester.pump(debounce);
    await submit(tester);
    await tester.enterText(input, 'Parkside hotel');
    await submit(tester);
    offline.answers.first.completeError(StateError('offline'));
    await tester.pump(debounce);
    stillEditing();
    offline.answers.last.complete([_hotel]);
    await tester.pump();
    expect(places.chosen, [_hotel]);
    expect(routes.asked.last.to, _hotel.center);
  });

  for (final failed in [true, false]) {
    testWidgets(
      'a queued Search ends on ${failed ? 'failure' : 'no matches'}',
      (tester) async {
        await open(tester);
        await showGarage(tester);
        await tester.enterText(input, 'Parkside hotel');
        await tester.pump(debounce);
        await submit(tester);
        final answer = offline.answers.last;
        if (failed) {
          answer.completeError(StateError('offline'));
        } else {
          answer.complete([]);
        }
        await tester.pump();
        stillEditing();
        expect(
          find.textContaining(failed ? 'Search failed' : 'No results'),
          findsOneWidget,
        );
        await tester.enterText(input, 'Parkside hotels');
        await tester.pump(debounce);
        offline.answers.last.complete([_hotel]);
        await tester.pump();
        stillEditing();
      },
    );
  }

  for (final change in ['Parkside hotel', '', '   ']) {
    testWidgets(
      'typing "$change" retires Search even if the same query returns',
      (tester) async {
        await open(tester);
        await tester.enterText(input, 'Parkside');
        await tester.pump(debounce);
        await submit(tester);
        await tester.enterText(input, change);
        await tester.enterText(input, 'Parkside');
        await tester.pump(debounce);
        offline.answers.last.complete([_hotel]);
        offline.answers.first.complete([_garage]);
        await tester.pump();
        stillEditing();
        expect(find.text('Parkside hotel'), findsOneWidget);
      },
    );
  }

  testWidgets(
    'clearing the endpoint cancels Search before the request is sent',
    (tester) async {
      await open(tester, platform: TargetPlatform.android);
      await tester.enterText(input, 'Parkside');
      await submit(tester);
      await tester.tap(find.byTooltip('Clear'));
      await tester.pump(debounce);
      expect(offline.asked, isEmpty);
      await submit(tester);
      await tester.enterText(input, 'Parkside');
      await tester.pump(debounce);
      offline.answers.single.complete([_garage]);
      await tester.pump();
      stillEditing();
    },
  );

  for (final cancel in [true, false]) {
    testWidgets(
      '${cancel ? 'Cancel' : 'Back'} discards the query before changing search modes',
      (tester) async {
        await open(tester);
        await tester.enterText(input, 'Parkside');
        if (cancel) await tester.pump(debounce);
        await submit(tester);
        if (cancel) {
          await tester.tap(find.text('Cancel'));
        } else {
          await tester.binding.handlePopRoute();
        }
        await tester.pumpAndSettle();
        expect(input, findsNothing);
        await mode.set(false);
        await tester.pump(debounce);
        expect(online.asked, isEmpty);
        expect(offline.asked, cancel ? ['Parkside'] : isEmpty);
        await edit(tester, 'From');
        if (cancel) offline.answers.single.complete([_garage]);
        await tester.enterText(input, 'Parkside');
        await tester.pump(debounce);
        online.answers.single.complete([_hotel]);
        await tester.pump();
        stillEditing();
      },
    );
  }

  testWidgets('changing search modes retires Search for the same text', (
    tester,
  ) async {
    await open(tester);
    await tester.enterText(input, 'Parkside');
    await tester.pump(debounce);
    await submit(tester);
    await mode.set(false);
    offline.answers.single.complete([_garage]);
    await tester.pump(debounce);
    stillEditing();
    expect(online.asked, ['Parkside']);
    online.answers.single.complete([_hotel]);
    await tester.pump();
    stillEditing();
    await submit(tester);
    expect(places.chosen, [_hotel]);
  });

  testWidgets('covering the picker discards the pending keyboard action', (
    tester,
  ) async {
    await open(tester);
    await tester.enterText(input, 'Parkside');
    await tester.pump(debounce);
    await submit(tester);
    unawaited(router.push(settingsLocation));
    await tester.pump();
    offline.answers.single.complete([_garage]);
    await tester.pump();
    expect(places.chosen, isEmpty);
    expect(routes.asked, isEmpty);
  });

  testWidgets('Cancel also discards a query typed without pressing Search', (
    tester,
  ) async {
    await open(tester);
    await showGarage(tester);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    unawaited(router.push(settingsLocation));
    await tester.pumpAndSettle();
    await mode.set(false);
    await tester.pump(debounce);
    expect(online.asked, isEmpty);
    expect(routes.asked, isEmpty);
  });

  testWidgets(
    'tapping a row wins even if the new answer arrives while saving',
    (tester) async {
      await open(tester);
      await showGarage(tester);
      await tester.enterText(input, 'Parkside hotel');
      await tester.pump(debounce);
      places.writing = Completer();
      await submit(tester);
      await tester.tap(find.text('Parkside garage'));
      offline.answers.last.complete([_hotel]);
      await tester.pump();
      places.writing!.complete();
      await tester.pumpAndSettle();
      expect(places.chosen, [_garage]);
      expect(routes.asked.last.to, _garage.center);
    },
  );

  testWidgets(
    'a queued choice being saved cannot replace an edit after Cancel',
    (tester) async {
      await open(tester);
      await tester.enterText(input, 'Parkside');
      await submit(tester);
      await tester.pump(debounce);
      places.writing = Completer();
      offline.answers.single.complete([_garage]);
      await tester.pump();
      await submit(tester);
      expect(places.chosen, [_garage]);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      await edit(tester, 'To');
      places.writing!.complete();
      await tester.pump();
      expect(input, findsOneWidget);
      expect(routes.asked, isEmpty);
    },
  );

  testWidgets('typing more supersedes a choice still being saved', (
    tester,
  ) async {
    await open(tester);
    await showGarage(tester);
    places.writing = Completer();
    await tester.tap(find.text('Parkside garage'));
    await tester.pump();
    expect(places.chosen, [_garage]);
    await tester.enterText(input, 'Parkside hotel');
    places.writing!.complete();
    await tester.pump();
    expect(input, findsOneWidget);
    expect(routes.asked, isEmpty);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(find.text(destination.name!), findsOneWidget);
    expect(routes.asked, isEmpty);
  });

  const failedWrite = "Couldn't save this place. Try again.";
  testWidgets('a failed write leaves the result available for a retry', (
    tester,
  ) async {
    await open(tester);
    await tester.enterText(input, 'Parkside');
    await submit(tester);
    await tester.pump(debounce);
    places.writing = Completer();
    offline.answers.single.complete([_garage]);
    await tester.pump();
    places.writing!.completeError(StateError('write failed'));
    await tester.pump();
    expect(find.text(failedWrite), findsOneWidget);
    expect(routes.asked, isEmpty);
    places.writing = null;
    await submit(tester);
    expect(places.chosen, [_garage, _garage]);
    expect(routes.asked.last.to, _garage.center);
    expect(offline.asked, ['Parkside']);
  });

  testWidgets('a canceled write failing cannot disturb a newer choice', (
    tester,
  ) async {
    await open(tester);
    await tester.enterText(input, 'Parkside');
    await submit(tester);
    await tester.pump(debounce);
    final previous = places.writing = Completer();
    offline.answers.single.complete([_garage]);
    await tester.pump();
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await edit(tester, 'From');
    places.writing = Completer();
    await tester.enterText(input, 'Parkside hotel');
    await submit(tester);
    await tester.pump(debounce);
    offline.answers.last.complete([_hotel]);
    await tester.pump();
    previous.completeError(StateError('write failed'));
    await tester.pump();
    expect(find.text(failedWrite), findsNothing);
    expect(routes.asked, isEmpty);
    places.writing!.complete();
    await tester.pump();
    expect(places.chosen, [_garage, _hotel]);
    expect(routes.asked.last.from, _hotel.center);
  });

  testWidgets('disposing Directions leaves no queued selection or timer', (
    tester,
  ) async {
    await open(tester);
    await tester.enterText(input, 'Parkside');
    await tester.pump(debounce);
    await submit(tester);
    await tester.pumpWidget(const SizedBox.shrink());
    expect(find.byType(DirectionsPage), findsNothing);
    offline.answers.single.complete([_garage]);
    await tester.pump();
    expect(places.chosen, isEmpty);
    expect(routes.asked, isEmpty);
  });
}
