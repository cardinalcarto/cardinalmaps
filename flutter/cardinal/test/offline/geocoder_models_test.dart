import 'package:cardinal/offline/downloads/database.dart';
import 'package:cardinal/offline/geocoder_models.dart';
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

    testWidgets('starts the models in the background, without asking, once', (
      tester,
    ) async {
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
      // The device's language, as the release names the file.
      expect(downloads.plannedModels, ['eng']);
      expect(downloads.startedModels, hasLength(1));
      expect(await store.settings.get(geocoderModelsOffered), isTrue);

      // Drawing goes on as without them.
      expect(find.text('Draw around the area you want'), findsOneWidget);
    });

    testWidgets('a later one asks for nothing', (tester) async {
      final store = fakeStore();
      await store.settings.set(geocoderModelsOffered, true);
      final downloads = FakeOfflineDownloads();
      await pumpFakeApp(
        tester,
        store: store,
        location: '/offline',
        downloads: Future.value(downloads),
      );
      await tester.tap(find.text('Download an area'));
      await tester.pumpAndSettle();
      expect(downloads.plannedModels, isEmpty);
      expect(downloads.startedModels, isEmpty);
    });

    testWidgets("starts nothing when they're on their way already", (
      tester,
    ) async {
      final store = fakeStore();
      final downloads = FakeOfflineDownloads()
        ..emit([
          fakeRegion(
            7,
            kind: RegionKind.geocoderModels,
            state: RegionState.downloading,
          ),
        ]);
      await pumpFakeApp(
        tester,
        store: store,
        location: '/offline',
        downloads: Future.value(downloads),
      );
      await tester.tap(find.text('Download an area'));
      await tester.pumpAndSettle();
      expect(downloads.startedModels, isEmpty);
      expect(await store.settings.get(geocoderModelsOffered), isTrue);
    });

    testWidgets("tries again next time if the release can't be read", (
      tester,
    ) async {
      final store = fakeStore();
      final downloads = FakeOfflineDownloads()
        ..onPlanModels = (_) async => throw Exception('offline');
      await pumpFakeApp(
        tester,
        store: store,
        location: '/offline',
        downloads: Future.value(downloads),
      );
      await tester.tap(find.text('Download an area'));
      await tester.pumpAndSettle();
      expect(downloads.startedModels, isEmpty);
      expect(await store.settings.get(geocoderModelsOffered), isFalse);
    });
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
