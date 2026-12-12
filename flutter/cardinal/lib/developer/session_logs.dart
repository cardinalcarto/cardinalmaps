/// Session logs: each turn-by-turn session recorded to a file of its own,
/// `nav-<Unix milliseconds>.cnavlog`, in a directory of the app's that isn't backed up.
/// Developer mode lists and shares them (`session_logs_page.dart`); whatever records
/// them writes the files and keeps the window of them ([sessionLogWindow]).
library;

import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:path_provider/path_provider.dart';
import 'package:share_plus/share_plus.dart';

import 'developer_mode.dart' show sessionLogWindow;

/// One recorded session.
class SessionLogFile {
  const SessionLogFile({
    required this.path,
    required this.started,
    required this.bytes,
  });

  final String path;

  /// From the 13-digit Unix-millisecond number in the file name, in local time.
  final DateTime started;

  final int bytes;
}

/// Shares a file through the operating system's share sheet, so tests can fake it.
abstract class SessionLogSharer {
  /// [origin] is the on-screen rectangle of what was tapped, which the iPad's share
  /// popover needs.
  Future<void> share(String path, {Rect? origin});
}

/// The share sheet, through `share_plus`: the file itself, as bytes of no particular
/// type, with no text or subject. A sheet dismissed is no error.
class PlatformSessionLogSharer implements SessionLogSharer {
  const PlatformSessionLogSharer();

  @override
  Future<void> share(String path, {Rect? origin}) async {
    await SharePlus.instance.share(
      ShareParams(
        files: [XFile(path, mimeType: 'application/octet-stream')],
        sharePositionOrigin: origin,
      ),
    );
  }
}

/// A file directly in a directory: where it is and how many bytes it has.
typedef SessionLogEntry = ({String path, int bytes});

/// The files directly in a directory, or none if it's missing: [listDirectoryFiles], or a fake
/// in tests.
typedef SessionLogLister = Future<List<SessionLogEntry>> Function(
  Directory directory,
);

/// The files directly in [directory], not its directories or links, or none if it's
/// missing. A file gone between being listed and measured is left out.
Future<List<SessionLogEntry>> listDirectoryFiles(Directory directory) async {
  final files = <SessionLogEntry>[];
  try {
    await for (final entity in directory.list(followLinks: false)) {
      if (entity is! File) continue;
      try {
        files.add((path: entity.path, bytes: await entity.length()));
      } on FileSystemException {
        continue;
      }
    }
  } on PathNotFoundException {
    return const [];
  }
  return files;
}

/// A session log's name: `nav-`, exactly 13 ASCII digits of Unix milliseconds,
/// `.cnavlog`.
final _sessionLogName = RegExp(r'^nav-([0-9]{13})\.cnavlog$');

/// The last part of [path].
String _fileName(String path) =>
    path.substring(path.lastIndexOf(Platform.pathSeparator) + 1);

/// The session logs: where they're written, which one is being written, and the
/// finished ones, to list and share.
class SessionLogs extends ChangeNotifier {
  /// [lister] lists the directory: [listDirectoryFiles], unless a test fakes it.
  SessionLogs({
    required this._directory,
    required this._sharer,
    this._lister = listDirectoryFiles,
  });

  final Future<Directory> Function() _directory;
  final SessionLogSharer _sharer;
  final SessionLogLister _lister;

  /// The directory session logs are written to (created by whoever records, not by
  /// this class).
  Future<Directory> directory() => _directory();

  // An ended session may still be draining while another starts. Match by
  // filename as the recorder and directory listing can spell the folder differently.
  final _writing = <Object, String>{};

  /// Hide a log until the returned callback is called. A delayed callback for an
  /// earlier file with the same name must not expose its replacement.
  VoidCallback markWriting(String path) {
    final token = Object();
    _writing[token] = _fileName(path);
    notifyListeners();
    return () {
      if (_writing.remove(token) != null) notifyListeners();
    };
  }

  /// Re-list if deferred pruning changed the directory after a writer finished.
  void refresh() => notifyListeners();

  bool isWriting(String path) => _writing.containsValue(_fileName(path));

  /// The finished session logs, newest first: files in [directory] named
  /// `nav-<13 digits>.cnavlog`, except files still being written. Anything else
  /// in the directory is ignored. A missing directory is an empty list.
  Future<List<SessionLogFile>> list() async {
    final entries = await _lister(await directory());
    final logs = <SessionLogFile>[];
    for (final entry in entries) {
      final match = _sessionLogName.firstMatch(_fileName(entry.path));
      if (match == null || isWriting(entry.path)) continue;
      logs.add(
        SessionLogFile(
          path: entry.path,
          started: DateTime.fromMillisecondsSinceEpoch(int.parse(match[1]!)),
          bytes: entry.bytes,
        ),
      );
    }
    logs.sort((a, b) => b.started.compareTo(a.started));
    return logs;
  }

  /// Opens the share sheet for [file], from [origin] on the iPad. Throws a
  /// [StateError] for the file being recorded.
  Future<void> share(SessionLogFile file, {Rect? origin}) async {
    if (isWriting(file.path)) {
      throw StateError('${file.path} is still being recorded');
    }
    await _sharer.share(file.path, origin: origin);
  }
}

/// Where session logs are written on this device: a directory that's never backed up
/// ([sessionLogDirectoryPath]).
Future<Directory> sessionLogDirectory() async => Directory(
  await sessionLogDirectoryPath(
    defaultTargetPlatform,
    support: () async => (await getApplicationSupportDirectory()).path,
    cache: () async => (await getApplicationCacheDirectory()).path,
  ),
);

/// Where session logs are written on [platform], given path_provider's [support] and
/// [cache] directories, of which only the one needed is asked for:
///
/// - Android: `no_backup/nav-sessions` beside [support], which is the app's `files`
///   directory; Android never backs up `no_backup`.
/// - iOS: `nav-sessions` in [cache], Library/Caches, which isn't backed up.
/// - Elsewhere: `nav-sessions` in [support].
@visibleForTesting
Future<String> sessionLogDirectoryPath(
  TargetPlatform platform, {
  required Future<String> Function() support,
  required Future<String> Function() cache,
}) async => switch (platform) {
  TargetPlatform.android =>
    '${Directory(await support()).parent.path}/no_backup/nav-sessions',
  TargetPlatform.iOS => '${await cache()}/nav-sessions',
  _ => '${await support()}/nav-sessions',
};

/// Provides the app's [SessionLogs] to the widgets below it, rebuilding those that
/// depend on it when it changes.
class SessionLogsScope extends InheritedNotifier<SessionLogs> {
  const SessionLogsScope({
    super.key,
    required SessionLogs logs,
    required super.child,
  }) : super(notifier: logs);

  /// The session logs, depending on them.
  static SessionLogs of(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<SessionLogsScope>()!.notifier!;

  /// The session logs, without rebuilding when they change.
  static SessionLogs read(BuildContext context) =>
      context.getInheritedWidgetOfExactType<SessionLogsScope>()!.notifier!;
}
