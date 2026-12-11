/// Recording turn-by-turn trips to session logs (`developer/session_logs.dart`): what
/// the navigation controller tells [SessionRecorder] of a trip goes, through the
/// routing library, into the trip's file. The library records each route and what
/// navigation made of each fix itself.
library;

import 'dart:async';
import 'dart:io';

import 'package:package_info_plus/package_info_plus.dart';
import 'package:routing/routing.dart';

import '../developer/developer_mode.dart';
import '../developer/session_logs.dart';
import '../store/store.dart';

/// What the navigation controller records of a trip, so tests can fake it.
/// Every call returns at once and never throws.
abstract class SessionRecorder {
  bool get recording;

  /// Starts recording a trip, ending the one being recorded first.
  void start({required NavigationMode mode, required bool wheelchair});
  void fix(NavLocation fix);
  void command(SessionCommand command, {String detail = ''});
  void locationProblem(String problem);
  void state(String from, String to);
  void rerouteRequest(NavLocation origin);
  void spoken(String text);
  void text(SessionLogLevel level, SessionLogSource source, String message);

  /// Stops recording; does nothing when not recording.
  void end();
}

/// The routing library's session log calls, so the recorder can be tested without the
/// library.
abstract class SessionLogBridge {
  String start({
    required String dir,
    required int keep,
    required SessionLogHeader header,
  });
  void end();
  Future<bool> finished({required String path});
  void fix({required NavLocation fix});
  void command({required SessionCommand command, required String detail});
  void locationProblem({required String problem});
  void state({required String from, required String to});
  void rerouteRequest({required NavLocation origin});
  void spoken({required String text});
  void text({
    required SessionLogLevel level,
    required SessionLogSource source,
    required String message,
  });
}

/// [SessionLogBridge] on the routing library, which must be loaded.
class RustSessionLogBridge implements SessionLogBridge {
  const RustSessionLogBridge();

  @override
  String start({
    required String dir,
    required int keep,
    required SessionLogHeader header,
  }) => sessionLogStart(dir: dir, keep: keep, header: header);

  @override
  void end() => sessionLogEnd();

  @override
  Future<bool> finished({required String path}) =>
      sessionLogFinished(path: path);

  @override
  void fix({required NavLocation fix}) => sessionLogFix(fix: fix);

  @override
  void command({required SessionCommand command, required String detail}) =>
      sessionLogCommand(command: command, detail: detail);

  @override
  void locationProblem({required String problem}) =>
      sessionLogLocationProblem(problem: problem);

  @override
  void state({required String from, required String to}) =>
      sessionLogState(from: from, to: to);

  @override
  void rerouteRequest({required NavLocation origin}) =>
      sessionLogRerouteRequest(origin: origin);

  @override
  void spoken({required String text}) => sessionLogSpoken(text: text);

  @override
  void text({
    required SessionLogLevel level,
    required SessionLogSource source,
    required String message,
  }) => sessionLogText(level: level, source: source, message: message);
}

/// [SessionRecorder] through the routing library's session log, into [SessionLogs]'
/// directory, keeping as many logs as [effectiveSessionLogWindow] says.
///
/// [start] can't wait, so all it needs is looked up ahead: the directory, the app's
/// package, the routing release (looked up again after each trip starts and ends, for
/// the next) and the settings. A trip started before the directory is known isn't
/// recorded. Nothing here logs, as the app's log is recorded through [text].
class RustSessionRecorder implements SessionRecorder {
  RustSessionRecorder({
    required this._logs,
    required SettingsStore settings,
    required Future<PackageInfo> package,
    required this._routingRelease,
    required this._simulated,
    this._bridge = const RustSessionLogBridge(),
    this._clock = DateTime.now,
    String? platform,
    String? osVersion,
  }) : _platform = platform ?? Platform.operatingSystem,
       _osVersion = osVersion ?? Platform.operatingSystemVersion {
    _resolve(() async => (await _logs.directory()).path, (dir) => _dir = dir);
    _resolve(() => package, (info) => _package = info);
    _refreshRelease();
    _subscriptions = [
      settings
          .watch(developerMode)
          .listen((on) => _developerMode = on, onError: _ignore),
      settings
          .watch(sessionLogWindow)
          .listen((stored) => _window = stored, onError: _ignore),
    ];
  }

  final SessionLogs _logs;
  final Future<String> Function() _routingRelease;
  final bool _simulated;
  final SessionLogBridge _bridge;
  final DateTime Function() _clock;
  final String _platform;
  final String _osVersion;
  late final List<StreamSubscription<Object?>> _subscriptions;

  String? _dir;
  PackageInfo? _package;
  String _release = '';
  bool? _developerMode;
  int? _window;

  /// The file the trip is being recorded to; null when not recording.
  String? _path;

  /// How many session logs to keep: the default until both settings are known.
  int get _keep => switch ((_developerMode, _window)) {
    (final on?, final stored?) => effectiveSessionLogWindow(
      developerMode: on,
      stored: stored,
    ),
    _ => defaultSessionLogWindow,
  };

  static void _ignore(Object _) {}

  /// Calls [then] with what [lookup] gives, unless it fails.
  static void _resolve<T>(
    Future<T> Function() lookup,
    void Function(T value) then,
  ) {
    try {
      unawaited(lookup().then(then, onError: _ignore));
    } on Object {
      // Not known, so not used.
    }
  }

  void _refreshRelease() =>
      _resolve(_routingRelease, (release) => _release = release);

  @override
  bool get recording => _path != null;

  @override
  void start({required NavigationMode mode, required bool wheelchair}) {
    if (recording) end();
    final dir = _dir;
    if (dir == null) return;
    final package = _package;
    final header = SessionLogHeader(
      startedUnixMs: _clock().millisecondsSinceEpoch,
      appVersion: package?.version ?? '',
      buildNumber: package?.buildNumber ?? '',
      packageName: package?.packageName ?? '',
      platform: _platform,
      osVersion: _osVersion,
      routingRelease: _release,
      mode: mode,
      wheelchair: wheelchair,
      simulated: _simulated,
    );
    final String path;
    try {
      path = _bridge.start(dir: dir, keep: _keep, header: header);
    } on Object {
      _endBridge();
      return;
    }
    _path = path;
    _logs.activePath = path;
    _refreshRelease();
  }

  @override
  void end() {
    final path = _path;
    if (path == null) return;
    _path = null;
    _endBridge();
    Future<bool> finished;
    try {
      finished = _bridge.finished(path: path);
    } on Object {
      finished = Future.value(false);
    }
    unawaited(
      finished.then<void>((_) {}, onError: _ignore).whenComplete(() {
        if (_logs.activePath == path) _logs.activePath = null;
      }),
    );
    _refreshRelease();
  }

  void _endBridge() {
    try {
      _bridge.end();
    } on Object {
      // Ended as far as this recorder is concerned.
    }
  }

  /// Makes [call] while recording; if it throws, the rest of the trip isn't recorded.
  void _record(void Function() call) {
    if (!recording) return;
    try {
      call();
    } on Object {
      end();
    }
  }

  @override
  void fix(NavLocation fix) => _record(() => _bridge.fix(fix: fix));

  @override
  void command(SessionCommand command, {String detail = ''}) =>
      _record(() => _bridge.command(command: command, detail: detail));

  @override
  void locationProblem(String problem) =>
      _record(() => _bridge.locationProblem(problem: problem));

  @override
  void state(String from, String to) =>
      _record(() => _bridge.state(from: from, to: to));

  @override
  void rerouteRequest(NavLocation origin) =>
      _record(() => _bridge.rerouteRequest(origin: origin));

  @override
  void spoken(String text) => _record(() => _bridge.spoken(text: text));

  @override
  void text(SessionLogLevel level, SessionLogSource source, String message) =>
      _record(
        () => _bridge.text(level: level, source: source, message: message),
      );

  /// Stops following the settings.
  void dispose() {
    for (final subscription in _subscriptions) {
      unawaited(subscription.cancel());
    }
  }
}
