import 'package:cardinal/offline/downloads/database.dart';
import 'package:cardinal/offline/downloads/engine.dart' show RegionProgress;
import 'package:cardinal/offline/geocoder_models.dart';
import 'package:cardinal/store/store.dart' show SettingsStore;
import 'package:flutter_test/flutter_test.dart';
import 'package:geolocator/geolocator.dart' show LocationPermission;

import '../fakes/fake_app.dart';
import '../fakes/fake_downloads.dart';
import '../fakes/fake_location.dart';

const _title = 'Search offline';

void main() {
  group('the first Download an area', () {
    testWidgets('nothing is offered or planned at startup', (tester) async {
      final downloads = FakeOfflineDownloads();
      await pumpFakeApp(
        tester,
        downloads: Future.value(downloads),
        locationButton: true,
        locationSource: FakeLocation(permission: LocationPermission.denied),
      );
      await tester.tap(find.text('No'));
      await tester.pumpAndSettle();
      expect(find.text(_title), findsNothing);
      expect(downloads.plannedModels, isEmpty);
    });

    testWidgets('tapping Download an area starts nothing: the area does, once '
        "it's downloading (see download_page_test)", (tester) async {
      final store = fakeStore();
      final downloads = FakeOfflineDownloads();
      await pumpFakeApp(
        tester,
        store: store,
        location: '/offline',
        downloads: Future.value(downloads),
      );
      await tester.tap(find.text('Download an area'));
      await tester.pumpAndSettle();
      expect(find.text(_title), findsNothing);
      expect(downloads.startedModels, isEmpty);
      expect(await store.settings.get(geocoderModelsOffered), isFalse);
      expect(find.text('Draw around the area you want'), findsOneWidget);
    });

    test('requested with a plan, it starts that one, once', () async {
      final settings = SettingsStore.inMemory();
      final downloads = FakeOfflineDownloads();
      final plan = fakeModelsPlan(categories: false);
      await requestGeocoderModels(settings, downloads, plan: plan);
      expect(downloads.plannedModels, isEmpty);
      expect(downloads.startedModels, [plan]);
      expect(await settings.get(geocoderModelsOffered), isTrue);
      await requestGeocoderModels(settings, downloads, plan: plan);
      expect(downloads.startedModels, hasLength(1));
    });
  });

  group('an install with areas from before', () {
    test('requests them as the app starts', () async {
      final settings = SettingsStore.inMemory();
      final downloads = FakeOfflineDownloads()..emit([fakeRegion(3)]);
      await requestGeocoderModelsForAreas(
        settings,
        downloads,
        offline: () async => false,
      );
      expect(downloads.plannedModels, ['eng']);
      expect(downloads.startedModels, hasLength(1));
      expect(await settings.get(geocoderModelsOffered), isTrue);
    });

    test(
      'asks nothing without an area, once asked, or in offline mode',
      () async {
        Future<FakeOfflineDownloads> start({
          List<RegionProgress> regions = const [],
          bool offered = false,
          bool offline = false,
        }) async {
          final settings = SettingsStore.inMemory();
          await settings.set(geocoderModelsOffered, offered);
          final downloads = FakeOfflineDownloads()..emit(regions);
          await requestGeocoderModelsForAreas(
            settings,
            downloads,
            offline: () async => offline,
          );
          expect(await settings.get(geocoderModelsOffered), offered);
          return downloads;
        }

        // The routing tiles fetched for routes aren't an area.
        final none = await start(
          regions: [fakeRegion(1, kind: RegionKind.onDemand)],
        );
        final offered = await start(regions: [fakeRegion(3)], offered: true);
        final offline = await start(regions: [fakeRegion(3)], offline: true);
        for (final downloads in [none, offered, offline]) {
          expect(downloads.plannedModels, isEmpty);
          expect(downloads.startedModels, isEmpty);
        }
      },
    );
  });

  group("the Offline tab's row", () {
    testWidgets('offers the download again', (tester) async {
      final store = fakeStore();
      await store.settings.set(geocoderModelsOffered, true);
      final downloads = FakeOfflineDownloads();
      await pumpFakeApp(
        tester,
        store: store,
        location: '/offline',
        downloads: Future.value(downloads),
      );
      expect(find.text('Offline search'), findsOneWidget);
      expect(find.text('One-time download'), findsOneWidget);

      await tester.tap(find.text('Download'));
      await tester.pumpAndSettle();
      expect(find.text(_title), findsOneWidget);
      await tester.tap(find.text('Download · 161 MB'));
      await tester.pumpAndSettle();
      expect(downloads.startedModels, hasLength(1));
    });

    testWidgets('shows progress, Retry when failed, and goes once ready', (
      tester,
    ) async {
      final downloads = FakeOfflineDownloads()
        ..emit([
          fakeRegion(
            7,
            kind: RegionKind.geocoderModels,
            state: RegionState.downloading,
            bytesDone: 80 * 1000 * 1000,
            bytesTotal: 161 * 1000 * 1000,
          ),
        ]);
      await pumpFakeApp(
        tester,
        location: '/offline',
        downloads: Future.value(downloads),
      );
      expect(find.text('Downloading · 80 MB of 161 MB'), findsOneWidget);
      // Not an area.
      expect(find.text('Download an area'), findsOneWidget);

      downloads.emit([
        fakeRegion(
          7,
          kind: RegionKind.geocoderModels,
          state: RegionState.failed,
        ),
      ]);
      await tester.pumpAndSettle();
      expect(find.text('Download failed'), findsOneWidget);
      await tester.tap(find.text('Retry'));
      await tester.pump();
      expect(downloads.retried, [7]);

      downloads.emit([fakeRegion(7, kind: RegionKind.geocoderModels)]);
      await tester.pumpAndSettle();
      expect(find.text('Offline search'), findsNothing);
    });

    testWidgets("says so when the release can't be read", (tester) async {
      final downloads = FakeOfflineDownloads()
        ..onPlanModels = (_) async => null;
      await pumpFakeApp(
        tester,
        location: '/offline',
        downloads: Future.value(downloads),
      );
      await tester.tap(find.text('Download'));
      await tester.pumpAndSettle();
      expect(find.text(_title), findsNothing);
      expect(find.text("Couldn't reach the download server"), findsOneWidget);
      // The toast fades by itself.
      await tester.pump(const Duration(seconds: 10));
      await tester.pumpAndSettle();
    });
  });
}
