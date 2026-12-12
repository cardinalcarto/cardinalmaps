import 'dart:async';

import 'package:cardinal/navigation/session_recorder.dart';
import 'package:routing/routing.dart';

/// A recorder that writes each call down, readably: `start driving`, `command start`,
/// `state idle>acquiring`, `fix 1000` (the fix's timestamp), `reroute 42.5,1.52`,
/// `spoken Turn left`, `problem denied`, `text info dart hello`, `end`.
///
/// It records whatever it's told, as if always recording, so tests see each call.
class FakeSessionRecorder implements SessionRecorder {
  final calls = <String>[];
  final fixes = <NavLocation>[];

  bool _recording = false;

  @override
  bool get recording => _recording;

  @override
  void start({required NavigationMode mode, required bool wheelchair}) {
    _recording = true;
    calls.add('start ${mode.name}${wheelchair ? ' wheelchair' : ''}');
  }

  @override
  void fix(NavLocation fix) {
    fixes.add(fix);
    calls.add('fix ${fix.timestampMs}');
  }

  @override
  void command(SessionCommand command, {String detail = ''}) =>
      calls.add('command ${command.name}${detail.isEmpty ? '' : ' $detail'}');

  @override
  void locationProblem(String problem) => calls.add('problem $problem');

  @override
  void state(String from, String to) => calls.add('state $from>$to');

  @override
  void rerouteRequest(NavLocation origin) =>
      calls.add('reroute ${origin.lat},${origin.lng}');

  @override
  void spoken(String text) => calls.add('spoken $text');

  @override
  void text(SessionLogLevel level, SessionLogSource source, String message) =>
      calls.add('text ${level.name} ${source.name} $message');

  @override
  void end() {
    _recording = false;
    calls.add('end');
  }
}

/// A bridge that writes each call down as [FakeSessionRecorder] does, answers
/// [path] for each start (with the start's count after it), and finishes each file when
/// the test says.
class FakeSessionLogBridge implements SessionLogBridge {
  final calls = <String>[];

  /// The headers sessions started with, and how many logs each kept.
  final headers = <SessionLogHeader>[];
  final kept = <int?>[];
  final dirs = <String>[];

  /// The calls that throw, by name, such as `fix`.
  final throwing = <String>{};

  /// What [finished] answers for each path, completed by the test.
  final finishing = <String, Completer<bool>>{};

  int _started = 0;

  void _call(String name, String call) {
    calls.add(call);
    if (throwing.contains(name)) throw StateError('$name failed');
  }

  @override
  String start({
    required String dir,
    required int? keep,
    required SessionLogHeader header,
  }) {
    _call('start', 'start');
    headers.add(header);
    kept.add(keep);
    dirs.add(dir);
    _started++;
    return '$dir/nav-$_started.cnavlog';
  }

  @override
  Future<bool> prune({required String dir, required int keep}) async {
    _call('prune', 'prune $dir $keep');
    return true;
  }

  @override
  void end() => _call('end', 'end');

  @override
  Future<bool> finished({required String path}) {
    _call('finished', 'finished $path');
    return (finishing[path] = Completer<bool>()).future;
  }

  @override
  void fix({required NavLocation fix}) =>
      _call('fix', 'fix ${fix.timestampMs}');

  @override
  void command({required SessionCommand command, required String detail}) =>
      _call(
        'command',
        'command ${command.name}${detail.isEmpty ? '' : ' $detail'}',
      );

  @override
  void locationProblem({required String problem}) =>
      _call('locationProblem', 'problem $problem');

  @override
  void state({required String from, required String to}) =>
      _call('state', 'state $from>$to');

  @override
  void rerouteRequest({required NavLocation origin}) =>
      _call('rerouteRequest', 'reroute ${origin.lat},${origin.lng}');

  @override
  void spoken({required String text}) => _call('spoken', 'spoken $text');

  @override
  void text({
    required SessionLogLevel level,
    required SessionLogSource source,
    required String message,
  }) => _call('text', 'text ${level.name} ${source.name} $message');
}
