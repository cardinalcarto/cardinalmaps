import 'dart:io';

import 'package:cardinal/developer/session_logs.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

/// A sharer that keeps what it was asked to share.
class _Sharer implements SessionLogSharer {
  final shared = <String>[];

  @override
  Future<void> share(String path, {Rect? origin}) async => shared.add(path);
}

void main() {
  group('SessionLogs.list', () {
    late Directory temp;
    late Directory logs;

    setUp(() async {
      temp = await Directory.systemTemp.createTemp('session_logs_test');
      logs = Directory('${temp.path}/nav-sessions');
    });
    tearDown(() => temp.delete(recursive: true));

    SessionLogs sessionLogs() =>
        SessionLogs(directory: () async => logs, sharer: _Sharer());

    Future<void> write(String name, int bytes) =>
        File('${logs.path}/$name').writeAsBytes(List.filled(bytes, 0));

    test('is the session logs, newest first, and nothing else', () async {
      await logs.create();
      await write('nav-1765395045123.cnavlog', 10);
      await write('nav-1765481445123.cnavlog', 2000);
      await write('nav-1765308645123.cnavlog', 0);
      for (final name in [
        'notes.txt',
        'nav-abc.cnavlog',
        'nav-123.cnavlog',
        'nav-17653950451234.cnavlog',
        'nav-1765395045123.cnavlog.tmp',
        'xnav-1765395045123.cnavlog',
      ]) {
        await write(name, 1);
      }
      await Directory('${logs.path}/nav-1765567845123.cnavlog').create();
      await Directory('${logs.path}/sub').create();

      final files = await sessionLogs().list();
      expect(
        [for (final f in files) f.path],
        [
          '${logs.path}/nav-1765481445123.cnavlog',
          '${logs.path}/nav-1765395045123.cnavlog',
          '${logs.path}/nav-1765308645123.cnavlog',
        ],
      );
      expect([for (final f in files) f.bytes], [2000, 10, 0]);
      expect(
        files[1].started,
        DateTime.fromMillisecondsSinceEpoch(1765395045123),
      );
    });

    test('leaves out the one being recorded', () async {
      await logs.create();
      await write('nav-1765395045123.cnavlog', 10);
      await write('nav-1765481445123.cnavlog', 20);
      final sessions = sessionLogs();
      final release = sessions.markWriting(
        '${logs.path}/nav-1765481445123.cnavlog',
      );
      expect(
        [for (final f in await sessions.list()) f.path],
        ['${logs.path}/nav-1765395045123.cnavlog'],
      );
      release();
      expect(await sessions.list(), hasLength(2));
    });

    test('is empty without the directory', () async {
      expect(await logs.exists(), isFalse);
      expect(await sessionLogs().list(), isEmpty);
    });

    test('a late finish cannot expose a new writer with the same name', () {
      final sessions = sessionLogs();
      final path = '${logs.path}/nav-1765395045123.cnavlog';
      final earlier = sessions.markWriting(path);
      final later = sessions.markWriting(path);
      earlier();
      expect(sessions.isWriting(path), isTrue);
      later();
      expect(sessions.isWriting(path), isFalse);
    });

    test(
      'hides both draining and current files from listing and sharing',
      () async {
        await logs.create();
        await write('nav-1765395045123.cnavlog', 10);
        await write('nav-1765481445123.cnavlog', 20);
        final sessions = sessionLogs();
        final files = await sessions.list();
        final release = sessions.markWriting(files.last.path);
        sessions.markWriting(files.first.path);
        expect(await sessions.list(), isEmpty);
        await expectLater(sessions.share(files.last), throwsStateError);
        release();
        expect((await sessions.list()).single.path, files.last.path);
        await expectLater(sessions.share(files.first), throwsStateError);
      },
    );

    test('shares through its sharer, but not the one being recorded', () async {
      final sharer = _Sharer();
      final sessions = SessionLogs(directory: () async => logs, sharer: sharer);
      final file = SessionLogFile(
        path: '${logs.path}/nav-1765395045123.cnavlog',
        started: DateTime.fromMillisecondsSinceEpoch(1765395045123),
        bytes: 1,
      );
      await sessions.share(file);
      expect(sharer.shared, [file.path]);
      sessions.markWriting(file.path);
      await expectLater(sessions.share(file), throwsStateError);
      expect(sharer.shared, [file.path]);
    });
  });

  group('sessionLogDirectoryPath', () {
    Future<String> path(TargetPlatform platform) => sessionLogDirectoryPath(
      platform,
      support: () async => '/data/user/0/app/files',
      cache: () async => '/var/mobile/Library/Caches',
    );

    test("on Android is no_backup beside the support directory", () async {
      expect(
        await path(TargetPlatform.android),
        '/data/user/0/app/no_backup/nav-sessions',
      );
    });

    test('on iOS is in the caches directory', () async {
      expect(
        await path(TargetPlatform.iOS),
        '/var/mobile/Library/Caches/nav-sessions',
      );
    });

    test('elsewhere is in the support directory', () async {
      for (final platform in [
        TargetPlatform.linux,
        TargetPlatform.macOS,
        TargetPlatform.windows,
        TargetPlatform.fuchsia,
      ]) {
        expect(
          await path(platform),
          '/data/user/0/app/files/nav-sessions',
          reason: '$platform',
        );
      }
    });

    test('asks only for the directory it needs', () async {
      Future<String> never() => throw StateError('not this one');
      expect(
        await sessionLogDirectoryPath(
          TargetPlatform.android,
          support: () async => '/a/files',
          cache: never,
        ),
        '/a/no_backup/nav-sessions',
      );
      expect(
        await sessionLogDirectoryPath(
          TargetPlatform.iOS,
          support: never,
          cache: () async => '/c',
        ),
        '/c/nav-sessions',
      );
    });
  });
}
