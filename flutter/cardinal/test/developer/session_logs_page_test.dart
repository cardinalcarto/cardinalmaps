import 'dart:async';
import 'dart:io';

import 'package:cardinal/developer/session_logs.dart';
import 'package:cardinal/developer/session_logs_page.dart';
import 'package:cardinal/ui/adaptive.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoNavigationBar;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';

/// A sharer that keeps what it was asked to share, and throws [error] if there is one.
class _FakeSharer implements SessionLogSharer {
  _FakeSharer({this.error});

  final Object? error;
  final shared = <({String path, Rect? origin})>[];

  @override
  Future<void> share(String path, {Rect? origin}) async {
    shared.add((path: path, origin: origin));
    if (error case final error?) throw error;
  }
}

/// Unix milliseconds of [when] in local time, as a session log's name has them.
int _ms(DateTime when) => when.millisecondsSinceEpoch;

String _path(DateTime when) => '/logs/nav-${_ms(when)}.cnavlog';

void main() {
  final first = DateTime(2026, 12, 9, 8, 5);
  final second = DateTime(2026, 12, 10, 15, 42);
  final third = DateTime(2026, 12, 10, 21, 7);

  /// The directory's files, as the fake lister answers: out of order, and with what
  /// isn't a session log.
  List<SessionLogEntry> entries() => [
    (path: _path(second), bytes: 1234567),
    (path: '/logs/notes.txt', bytes: 5),
    (path: _path(first), bytes: 900),
    (path: _path(third), bytes: 0),
  ];

  Future<void> pumpPage(
    WidgetTester tester,
    SessionLogs logs, {
    TargetPlatform? platform,
  }) async {
    tester.view
      ..physicalSize = appScreen * 2
      ..devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      SessionLogsScope(
        logs: logs,
        child: MaterialApp(
          theme: platform == null
              ? null
              : appTheme(Brightness.light, platform: platform),
          home: const SessionLogsPage(),
        ),
      ),
    );
    await tester.pumpAndSettle();
  }

  /// The directories the fake lister was asked to list.
  final listed = <String>[];
  setUp(listed.clear);

  SessionLogs logsOf(
    Future<List<SessionLogEntry>> Function() lister, {
    SessionLogSharer? sharer,
  }) => SessionLogs(
    directory: () async => Directory('/logs'),
    sharer: sharer ?? _FakeSharer(),
    lister: (directory) {
      listed.add(directory.path);
      return lister();
    },
  );

  Finder row(String title) => find.widgetWithText(AppListTile, title);

  for (final platform in [null, TargetPlatform.iOS]) {
    final on = platform == TargetPlatform.iOS ? 'iOS' : 'Android';

    testWidgets('on $on: lists the logs newest first, with when and size', (
      tester,
    ) async {
      await pumpPage(tester, logsOf(() async => entries()), platform: platform);
      expect(find.text('Session logs'), findsOneWidget);
      if (platform == TargetPlatform.iOS) {
        expect(find.byType(CupertinoNavigationBar), findsOneWidget);
        expect(find.byType(AppBar), findsNothing);
      } else {
        expect(find.byType(AppBar), findsOneWidget);
      }
      final titles = [
        'Dec 10, 2026, 9:07 PM',
        'Dec 10, 2026, 3:42 PM',
        'Dec 9, 2026, 8:05 AM',
      ];
      expect(find.byType(AppListTile), findsNWidgets(3));
      final tops = [for (final t in titles) tester.getTopLeft(row(t)).dy];
      expect(tops, orderedEquals([...tops]..sort()));
      for (final (title, size) in [
        (titles[0], '0 KB'),
        (titles[1], '1.2 MB'),
        (titles[2], '0.9 KB'),
      ]) {
        expect(
          find.descendant(of: row(title), matching: find.text(size)),
          findsOneWidget,
          reason: title,
        );
      }
      expect(find.text('notes.txt'), findsNothing);
      expect(listed, ['/logs']);
    });
  }

  testWidgets('says the time on a 24-hour clock where that is the setting', (
    tester,
  ) async {
    tester.platformDispatcher.alwaysUse24HourFormatTestValue = true;
    addTearDown(tester.platformDispatcher.clearAlwaysUse24HourTestValue);
    await pumpPage(tester, logsOf(() async => entries()));
    expect(find.text('Dec 10, 2026, 15:42'), findsOneWidget);
  });

  testWidgets('leaves out the log being recorded', (tester) async {
    final logs = logsOf(() async => entries())..markWriting(_path(third));
    await pumpPage(tester, logs);
    expect(find.byType(AppListTile), findsNWidgets(2));
    expect(find.text('Dec 10, 2026, 9:07 PM'), findsNothing);
  });

  testWidgets('lists again when the log being recorded changes', (
    tester,
  ) async {
    final logs = logsOf(() async => entries());
    final release = logs.markWriting(_path(third));
    await pumpPage(tester, logs);
    expect(find.byType(AppListTile), findsNWidgets(2));
    // The recording finishes.
    release();
    await tester.pumpAndSettle();
    expect(listed, hasLength(2));
    expect(find.byType(AppListTile), findsNWidgets(3));
    expect(find.text('Dec 10, 2026, 9:07 PM'), findsOneWidget);
  });

  for (final platform in [null, TargetPlatform.iOS]) {
    final on = platform == TargetPlatform.iOS ? 'iOS' : 'Android';

    testWidgets('on $on: tapping a row shares it, from where it is', (
      tester,
    ) async {
      final sharer = _FakeSharer();
      await pumpPage(
        tester,
        logsOf(() async => entries(), sharer: sharer),
        platform: platform,
      );
      final title = row('Dec 10, 2026, 3:42 PM');
      await tester.tap(title);
      await tester.pumpAndSettle();
      expect(sharer.shared, [
        (path: _path(second), origin: tester.getRect(title)),
      ]);
      // A share sheet dismissed, or used, says nothing.
      expect(find.text("Couldn't share the session log"), findsNothing);
    });
  }

  testWidgets('a share that fails says so', (tester) async {
    final sharer = _FakeSharer(error: Exception('no share sheet'));
    await pumpPage(tester, logsOf(() async => entries(), sharer: sharer));
    await tester.tap(row('Dec 9, 2026, 8:05 AM'));
    await tester.pump();
    expect(sharer.shared.single.path, _path(first));
    expect(find.text("Couldn't share the session log"), findsOneWidget);
    await tester.pump(const Duration(seconds: 5));
    await tester.pumpAndSettle();
  });

  testWidgets('with no logs, says so', (tester) async {
    await pumpPage(
      tester,
      logsOf(() async => [(path: '/logs/notes.txt', bytes: 1)]),
    );
    expect(find.text('No session logs yet'), findsOneWidget);
    expect(find.byType(AppListSection), findsNothing);
  });

  testWidgets('shows nothing while listing', (tester) async {
    final listing = Completer<List<SessionLogEntry>>();
    await pumpPage(tester, logsOf(() => listing.future));
    expect(find.text('No session logs yet'), findsNothing);
    expect(find.byType(AppListSection), findsNothing);
    expect(find.byType(ProgressIndicator), findsNothing);
    listing.complete(entries());
    await tester.pumpAndSettle();
    expect(find.byType(AppListTile), findsNWidgets(3));
  });
}
