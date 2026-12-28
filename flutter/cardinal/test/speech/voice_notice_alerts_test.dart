import 'dart:async';

import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/shared_maps/sheet.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/speech/voice_moderation.dart';
import 'package:cardinal/speech/voice_share.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

class _Service implements VoiceSharing {
  bool identity = true;
  int fetches = 0;
  int linkReads = 0;
  bool fail = false;
  Completer<void>? pending;
  VoiceInbox result = _warning(1);

  @override
  Future<bool> hasIdentity() async => identity;

  @override
  Future<VoiceInbox> inbox() async {
    fetches++;
    await pending?.future;
    if (fail) throw const SharingError('Unavailable');
    return result;
  }

  @override
  Future<List<SharedLink>> links() async {
    linkReads++;
    return [];
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

VoiceInbox _warning(int day) => (
  banned: false,
  notices: [
    (
      id: null,
      kind: 'warn',
      message: 'Private message $day',
      date: DateTime.utc(2026, 1, day),
    ),
  ],
);

class _App {
  final navigator = GlobalKey<NavigatorState>();
  final settings = SettingsStore.inMemory();
  final service = _Service();
  final mode = OfflineMode.fixed(false);
  bool onTrip = false;

  Future<void> launch(WidgetTester tester) async {
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    final router = GoRouter(
      navigatorKey: navigator,
      initialLocation: '/notices-test',
      routes: [
        ShellRoute(
          builder: (_, _, child) => Scaffold(
            body: SheetScaffold(body: const SizedBox.expand(), sheet: child),
          ),
          routes: [
            GoRoute(
              path: '/notices-test',
              pageBuilder: (_, state) => SheetPage<void>(
                key: state.pageKey,
                child: SheetContent(
                  anchors: const [SheetAnchor.full()],
                  slivers: const [
                    SliverToBoxAdapter(child: ModerationNoticesTile()),
                  ],
                ),
              ),
            ),
            ...sheetRoutes(),
          ],
        ),
      ],
    );
    addTearDown(router.dispose);
    await tester.pumpWidget(
      OfflineModeScope(
        mode: mode,
        child: VoiceNoticeAlerts(
          navigator: navigator,
          service: service,
          settings: settings,
          onTrip: (_) => onTrip,
          child: MaterialApp.router(routerConfig: router),
        ),
      ),
    );
    await tester.pumpAndSettle();
  }
}

Future<void> closeApp(WidgetTester tester) async {
  await tester.pumpWidget(const SizedBox.shrink());
  tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
}

void main() {
  testWidgets(
    'the inbox appears for real notices and stays unread until opened',
    (tester) async {
      final app = _App();
      final title = find.text('Moderation notices');
      bool unread() => tester.widget<Badge>(find.byType(Badge)).isLabelVisible;
      app.service.result = (banned: false, notices: []);
      await app.launch(tester);
      expect(title, findsNothing);

      app.service.result = _warning(1);
      await tester.pump(const Duration(hours: 1));
      await tester.pumpAndSettle();
      expect(title, findsOneWidget);
      expect(unread(), isTrue);
      expect(
        tester.widget<Badge>(find.byType(Badge)).backgroundColor,
        Colors.red,
      );
      await tester.pump(const Duration(seconds: 8));
      await tester.pumpAndSettle();
      expect(find.text('View'), findsNothing);
      expect(unread(), isTrue);
      await closeApp(tester);
      await app.launch(tester);
      expect(unread(), isTrue);
      expect(find.text('View'), findsNothing);

      await tester.tap(title);
      await tester.pumpAndSettle();
      expect(find.text('Private message 1'), findsOneWidget);
      expect(app.service.fetches, 3);
      expect(app.service.linkReads, 0);
      await tester.pageBack();
      await tester.pumpAndSettle();
      expect(title, findsOneWidget);
      expect(unread(), isFalse);
      await closeApp(tester);
      await app.launch(tester);
      expect(unread(), isFalse);

      app.service.result = _warning(2);
      await tester.pump(const Duration(hours: 1));
      await tester.pumpAndSettle();
      expect(unread(), isTrue);
      app.service.result = (banned: false, notices: []);
      await tester.pump(const Duration(hours: 1));
      await tester.pumpAndSettle();
      expect(title, findsNothing);
      await closeApp(tester);
    },
  );

  testWidgets(
    'map warnings open the inbox without voice-link expiry or deletion',
    (tester) async {
      final app = _App();
      app.service.result = (
        banned: false,
        notices: [
          (
            id: 'a' * 32,
            kind: 'map-warning',
            message: 'Private moderation message',
            date: DateTime.utc(2026, 1, 1),
          ),
        ],
      );
      await app.launch(tester);
      expect(find.text('Shared map warning'), findsOneWidget);
      expect(find.text('Private moderation message'), findsNothing);
      await tester.tap(find.text('View'));
      await tester.pumpAndSettle();
      expect(find.text('Moderation notices'), findsOneWidget);
      expect(find.byType(SharedSheet), findsOneWidget);
      expect(find.text('Private moderation message'), findsOneWidget);
      expect(find.textContaining('Links expire'), findsNothing);
      expect(find.text('My shared links'), findsNothing);
      expect(app.service.linkReads, 0);
      await closeApp(tester);
    },
  );

  testWidgets(
    'warning is private until View, refreshes in place and stays seen after restart',
    (tester) async {
      final app = _App();
      await app.launch(tester);
      expect(find.text('Voice sharing warning'), findsOneWidget);
      expect(find.textContaining('Private message'), findsNothing);
      await tester.tap(find.text('View'));
      await tester.pumpAndSettle();
      expect(find.text('My shared links'), findsOneWidget);
      expect(find.text('Private message 1'), findsOneWidget);
      expect(app.service.fetches, 1);
      app.service.result = _warning(2);
      await tester.pump(const Duration(minutes: 59));
      expect(app.service.fetches, 1);
      expect(find.text('Private message 1'), findsOneWidget);
      await tester.pump(const Duration(minutes: 1));
      await tester.pumpAndSettle();
      expect(find.text('Private message 2'), findsOneWidget);
      expect(find.text('View'), findsNothing);
      await closeApp(tester);
      await app.launch(tester);
      expect(find.text('Voice sharing warning'), findsNothing);
      expect(app.service.fetches, 3);
      await closeApp(tester);
    },
    variant: TargetPlatformVariant({
      TargetPlatform.iOS,
      TargetPlatform.android,
    }),
  );

  testWidgets(
    'no identity, offline mode, trips and background suppress requests',
    (tester) async {
      final app = _App();
      app.service.identity = false;
      await app.launch(tester);
      expect(app.service.fetches, 0);
      app.service.identity = true;
      app.onTrip = true;
      await tester.pump(const Duration(hours: 1));
      expect(app.service.fetches, 0);
      await app.mode.set(true);
      app.onTrip = false;
      await tester.pump(const Duration(hours: 1));
      expect(app.service.fetches, 0);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await app.mode.set(false);
      await tester.pump(const Duration(hours: 1));
      expect(app.service.fetches, 0);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      expect(app.service.fetches, 1);
      expect(find.text('Voice sharing warning'), findsOneWidget);
      await tester.pump(const Duration(seconds: 6));
      await tester.pumpAndSettle();
      expect(find.text('View'), findsNothing);
      await tester.pump(const Duration(hours: 1));
      await tester.pumpAndSettle();
      expect(app.service.fetches, 2);
      expect(find.text('View'), findsNothing);
      await closeApp(tester);
    },
  );

  testWidgets(
    'a failed check or a result arriving in the background does not consume a warning',
    (tester) async {
      final app = _App();
      app.service.fail = true;
      await app.launch(tester);
      expect(find.text('View'), findsNothing);
      app.service.fail = false;
      app.service.pending = Completer<void>();
      await tester.pump(const Duration(hours: 1));
      await tester.pump(const Duration(hours: 1));
      expect(app.service.fetches, 2);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      app.service.pending!.complete();
      await tester.pump();
      expect(find.text('View'), findsNothing);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      expect(find.text('View'), findsOneWidget);
      await closeApp(tester);
    },
  );

  testWidgets(
    'manual inbox viewing suppresses the toast until a newer warning arrives',
    (tester) async {
      final app = _App();
      app.service.result = (banned: false, notices: []);
      await app.launch(tester);
      expect(find.text('View'), findsNothing);
      app.service.result = _warning(3);
      unawaited(
        app.navigator.currentState!.push(
          MaterialPageRoute<void>(
            builder: (_) => SharedLinksPage(service: app.service),
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Private message 3'), findsOneWidget);
      await tester.pageBack();
      await tester.pumpAndSettle();
      await tester.pump(const Duration(hours: 1));
      await tester.pumpAndSettle();
      expect(find.text('View'), findsNothing);
      app.service.result = _warning(4);
      await tester.pump(const Duration(hours: 1));
      await tester.pumpAndSettle();
      expect(find.text('View'), findsOneWidget);
      await closeApp(tester);
    },
  );
}
