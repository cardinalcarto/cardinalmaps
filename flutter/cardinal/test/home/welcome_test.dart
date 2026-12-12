import 'package:cardinal/home/welcome.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geolocator/geolocator.dart' show LocationPermission;
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_downloads.dart';
import '../fakes/fake_location.dart';

const _title = 'Use maps safely';

void main() {
  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    testWidgets('requires agreement on ${platform.name}', (tester) async {
      final store = fakeStore();
      await pumpFakeApp(
        tester,
        store: store,
        offerWelcome: true,
        platform: platform,
      );
      expect(find.text(_title), findsOneWidget);
      expect(find.textContaining('own judgment'), findsOneWidget);
      expect(find.textContaining('offline maps'), findsNothing);
      expect(find.text('Next'), findsNothing);
      expect(find.text('Back'), findsNothing);
      expect(await store.settings.get(welcomeAccepted), isFalse);

      await tester.tapAt(const Offset(10, 10));
      await tester.pumpAndSettle();
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(find.text(_title), findsOneWidget);
      expect(await store.settings.get(welcomeAccepted), isFalse);

      await tester.tap(find.text('I agree'));
      await tester.pumpAndSettle();
      expect(find.text(_title), findsNothing);
      expect(await store.settings.get(welcomeAccepted), isTrue);
      await tester.tap(find.text('Offline'));
      await tester.pumpAndSettle();
      expect(find.text('Offline maps'), findsOneWidget);
    });
  }

  testWidgets('does not reappear after acceptance', (tester) async {
    final store = fakeStore();
    await store.settings.set(welcomeAccepted, true);
    await pumpFakeApp(tester, store: store, offerWelcome: true);
    expect(find.text(_title), findsNothing);
  });

  testWidgets('precedes the location offer', (tester) async {
    await pumpFakeApp(
      tester,
      offerWelcome: true,
      locationButton: true,
      locationSource: FakeLocation(permission: LocationPermission.denied),
      downloads: Future.value(FakeOfflineDownloads()),
    );
    expect(find.text(_title), findsOneWidget);
    expect(find.text('Enable location?'), findsNothing);
    await tester.tap(find.text('I agree'));
    await tester.pumpAndSettle();
    expect(find.text('Enable location?'), findsOneWidget);
    await tester.tap(find.text('No'));
    await tester.pumpAndSettle();
    // Offline search's models aren't offered at startup.
    expect(find.text('Search offline'), findsNothing);
  });
}
