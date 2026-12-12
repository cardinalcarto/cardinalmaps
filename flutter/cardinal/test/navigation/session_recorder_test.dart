import 'dart:async';
import 'dart:io';
import 'dart:ui';

import 'package:cardinal/developer/developer_mode.dart';
import 'package:cardinal/developer/session_logs.dart';
import 'package:cardinal/navigation/session_recorder.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:routing/routing.dart';

import '../fakes/fake_navigation.dart';
import '../fakes/fake_session_recorder.dart';

class _NoSharer implements SessionLogSharer {
  @override
  Future<void> share(String path, {Rect? origin}) async {}
}

final _package = PackageInfo(
  appName: 'Cardinal',
  packageName: 'com.cardinalcarto.cardinal',
  version: '0.5.0',
  buildNumber: '42',
);

class _DelayedSettings implements SettingsStore {
  final mode = StreamController<bool>();
  final window = StreamController<int>();

  @override
  Stream<T> watch<T>(Setting<T> setting) =>
      (setting == developerMode ? mode.stream : window.stream).cast<T>();

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

/// A recorder over fakes, and the fakes.
class _Harness {
  _Harness({
    SettingsStore? delayed,
    Future<Directory> Function()? directory,
    Future<PackageInfo>? package,
    Future<String> Function()? routingRelease,
  }) : logs = SessionLogs(
         directory: directory ?? () async => Directory('/logs'),
         sharer: _NoSharer(),
       ) {
    recorder = RustSessionRecorder(
      logs: logs,
      settings: delayed ?? settings,
      package: package ?? Future.value(_package),
      routingRelease: routingRelease ?? () async => '2026-12-01',
      simulated: true,
      bridge: bridge,
      clock: () => DateTime.fromMillisecondsSinceEpoch(1765400000000),
      platform: 'android',
      osVersion: 'OS 16',
    );
  }

  final SessionLogs logs;
  final settings = SettingsStore.inMemory();
  final bridge = FakeSessionLogBridge();
  late final RustSessionRecorder recorder;

  void start() =>
      recorder.start(mode: NavigationMode.driving, wheelchair: false);
}

void main() {
  test('starts with a header of the trip and the app', () async {
    final h = _Harness();
    await pumpEventQueue();
    h.recorder.start(mode: NavigationMode.walking, wheelchair: true);
    expect(h.recorder.recording, isTrue);
    expect(h.bridge.calls, ['start']);
    expect(h.bridge.dirs.single, '/logs');
    expect(
      h.bridge.headers.single,
      const SessionLogHeader(
        startedUnixMs: 1765400000000,
        appVersion: '0.5.0',
        buildNumber: '42',
        packageName: 'com.cardinalcarto.cardinal',
        platform: 'android',
        osVersion: 'OS 16',
        routingRelease: '2026-12-01',
        mode: NavigationMode.walking,
        wheelchair: true,
        simulated: true,
      ),
    );
  });

  test('starts with empty fields for what is not known yet', () async {
    final h = _Harness(
      package: Completer<PackageInfo>().future,
      routingRelease: () => Completer<String>().future,
    );
    await pumpEventQueue();
    h.start();
    final header = h.bridge.headers.single;
    expect(header.appVersion, '');
    expect(header.buildNumber, '');
    expect(header.packageName, '');
    expect(header.routingRelease, '');
  });

  test('starts with empty fields for what could not be found', () async {
    final h = _Harness(
      package: Future.error(StateError('no package')),
      routingRelease: () => throw StateError('no area'),
    );
    await pumpEventQueue();
    h.start();
    expect(h.bridge.headers.single.packageName, '');
    expect(h.bridge.headers.single.routingRelease, '');
  });

  test('looks the routing release up again for the next trip', () async {
    var release = 'first';
    final h = _Harness(routingRelease: () async => release);
    await pumpEventQueue();
    release = 'second';
    h.start();
    h.recorder.end();
    await pumpEventQueue();
    h.start();
    expect(
      [for (final header in h.bridge.headers) header.routingRelease],
      ['first', 'second'],
    );
  });

  test('keeps 3 logs outside developer mode, whatever is stored', () async {
    final h = _Harness();
    await h.settings.set(sessionLogWindow, 30);
    await pumpEventQueue();
    h.start();
    expect(h.bridge.kept.last, 3);

    await h.settings.set(developerMode, true);
    await pumpEventQueue();
    h.start();
    expect(h.bridge.kept.last, 30);

    await h.settings.set(sessionLogWindow, 100);
    await pumpEventQueue();
    h.start();
    expect(h.bridge.kept.last, 100);

    await h.settings.set(developerMode, false);
    await pumpEventQueue();
    h.start();
    expect(h.bridge.kept.last, 3);

    // Disposed, it stops following the settings.
    h.recorder.dispose();
    await h.settings.set(developerMode, true);
    await pumpEventQueue();
    h.start();
    expect(h.bridge.kept.last, 3);
  });

  for (final settingsFirst in [true, false]) {
    test(
      'late settings prune only after success (settings first: $settingsFirst)',
      () async {
        final settings = _DelayedSettings();
        final h = _Harness(delayed: settings);
        await pumpEventQueue();
        h.start();
        expect(h.bridge.kept.single, isNull);
        h.recorder.end();
        final finished = h.bridge.finishing.values.single;
        if (!settingsFirst) finished.complete(true);
        settings.mode.add(true);
        await pumpEventQueue();
        expect(h.bridge.calls.where((c) => c.startsWith('prune')), isEmpty);
        settings.window.add(100);
        await pumpEventQueue();
        if (settingsFirst) {
          expect(h.bridge.calls.where((c) => c.startsWith('prune')), isEmpty);
          finished.complete(true);
          await pumpEventQueue();
        }
        expect(h.bridge.calls.last, 'prune /logs 100');
        h.start();
        expect(h.bridge.kept.last, 100);
      },
    );
  }

  test('a failed startup recording never triggers deferred pruning', () async {
    final settings = _DelayedSettings();
    final h = _Harness(delayed: settings);
    await pumpEventQueue();
    h.start();
    h.recorder.end();
    h.bridge.finishing.values.single.complete(false);
    settings.mode.add(false);
    await pumpEventQueue();
    expect(h.bridge.calls.where((c) => c.startsWith('prune')), isEmpty);
    h.start();
    expect(h.bridge.kept.last, 3);
  });

  test('marks the file being recorded until it is finished', () async {
    final h = _Harness();
    await pumpEventQueue();
    h.start();
    const path = '/logs/nav-1.cnavlog';
    expect(h.logs.isWriting(path), isTrue);

    h.recorder.end();
    expect(h.recorder.recording, isFalse);
    expect(h.bridge.calls, ['start', 'end', 'finished $path']);
    await pumpEventQueue();
    expect(h.logs.isWriting(path), isTrue);

    h.bridge.finishing[path]!.complete(false);
    await pumpEventQueue();
    expect(h.logs.isWriting('/logs/nav-1.cnavlog'), isFalse);
  });

  test('a finished file unmarks only itself', () async {
    final h = _Harness();
    await pumpEventQueue();
    h.start();
    h.recorder.end();
    h.start();
    expect(h.logs.isWriting('/logs/nav-2.cnavlog'), isTrue);
    expect(h.logs.isWriting('/logs/nav-1.cnavlog'), isTrue);
    h.bridge.finishing['/logs/nav-1.cnavlog']!.complete(true);
    await pumpEventQueue();
    expect(h.logs.isWriting('/logs/nav-1.cnavlog'), isFalse);
    expect(h.logs.isWriting('/logs/nav-2.cnavlog'), isTrue);
  });

  test('a file that failed to finish is unmarked too', () async {
    final h = _Harness();
    await pumpEventQueue();
    h.start();
    h.recorder.end();
    h.bridge.finishing['/logs/nav-1.cnavlog']!.completeError(
      StateError('disk'),
    );
    await pumpEventQueue();
    expect(h.logs.isWriting('/logs/nav-1.cnavlog'), isFalse);
  });

  test('starting while recording ends the trip being recorded', () async {
    final h = _Harness();
    await pumpEventQueue();
    h.start();
    h.start();
    expect(h.bridge.calls, [
      'start',
      'end',
      'finished /logs/nav-1.cnavlog',
      'start',
    ]);
    expect(h.logs.isWriting('/logs/nav-2.cnavlog'), isTrue);
  });

  test('passes each call on while recording', () async {
    final h = _Harness();
    await pumpEventQueue();
    h.start();
    h.recorder
      ..fix(fakeFix(42.5, 1.52, timestampMs: 1000))
      ..command(SessionCommand.lifecycle, detail: 'paused')
      ..command(SessionCommand.mute)
      ..locationProblem('denied')
      ..state('onRoute', 'offRoute')
      ..rerouteRequest(fakeFix(42.49, 1.5))
      ..spoken('Turn left')
      ..text(SessionLogLevel.warning, SessionLogSource.kotlin, 'hello');
    expect(h.bridge.calls, [
      'start',
      'fix 1000',
      'command lifecycle paused',
      'command mute',
      'problem denied',
      'state onRoute>offRoute',
      'reroute 42.49,1.5',
      'spoken Turn left',
      'text warning kotlin hello',
    ]);
  });

  test('calls nothing when not recording', () async {
    final h = _Harness();
    await pumpEventQueue();
    void everything() => h.recorder
      ..fix(fakeFix(42.5, 1.52))
      ..command(SessionCommand.lifecycle, detail: 'paused')
      ..locationProblem('denied')
      ..state('onRoute', 'offRoute')
      ..rerouteRequest(fakeFix(42.49, 1.5))
      ..spoken('Turn left')
      ..text(SessionLogLevel.info, SessionLogSource.dart, 'hello')
      ..end();
    everything();
    expect(h.bridge.calls, isEmpty);

    h.start();
    h.recorder.end();
    h.bridge.calls.clear();
    everything();
    expect(h.bridge.calls, isEmpty);
  });

  test(
    'a call that throws stops recording the trip, without throwing',
    () async {
      final h = _Harness();
      await pumpEventQueue();
      h.start();
      h.bridge.throwing.addAll({'fix', 'end', 'finished'});
      h.recorder.fix(fakeFix(42.5, 1.52, timestampMs: 1000));
      expect(h.recorder.recording, isFalse);
      expect(h.bridge.calls, [
        'start',
        'fix 1000',
        'end',
        'finished /logs/nav-1.cnavlog',
      ]);
      h.recorder
        ..spoken('Turn left')
        ..state('onRoute', 'arrived')
        ..end();
      expect(h.bridge.calls, hasLength(4));
      await pumpEventQueue();
      expect(h.logs.isWriting('/logs/nav-1.cnavlog'), isFalse);

      // The next trip is recorded.
      h.bridge.throwing.clear();
      h.start();
      h.recorder.spoken('Head north');
      expect(h.recorder.recording, isTrue);
      expect(h.bridge.calls.last, 'spoken Head north');
    },
  );

  test('a start that throws records nothing, without throwing', () async {
    final h = _Harness();
    await pumpEventQueue();
    h.bridge.throwing.addAll({'start', 'end'});
    h.start();
    expect(h.recorder.recording, isFalse);
    expect(h.logs.isWriting('/logs/nav-1.cnavlog'), isFalse);
    h.recorder.spoken('Head north');
    expect(h.bridge.calls, ['start', 'end']);
  });

  test('records no trip before the directory is known', () async {
    final h = _Harness(directory: () => Completer<Directory>().future);
    await pumpEventQueue();
    h.start();
    h.recorder.spoken('Head north');
    expect(h.recorder.recording, isFalse);
    expect(h.bridge.calls, isEmpty);
    expect(h.logs.isWriting('/logs/nav-1.cnavlog'), isFalse);
  });

  test('records no trip when the directory could not be found', () async {
    final h = _Harness(directory: () async => throw StateError('no folder'));
    await pumpEventQueue();
    h.start();
    expect(h.recorder.recording, isFalse);
    expect(h.bridge.calls, isEmpty);
  });
}
