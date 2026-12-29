/// Clone a voice, in each state and transition: see `CloneVoicePage`. It's opened from the
/// navigation voice page as the app opens it, and clones and previews through
/// navigation's own speaker over fakes.
library;

import 'dart:async';
import 'dart:io';
import 'dart:typed_data';

import 'package:cardinal/directions/route_source.dart'
    show DirectionsScope, TravelMode;
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_scope.dart';
import 'package:cardinal/navigation/speech.dart';
import 'package:cardinal/offline/downloads/database.dart';
import 'package:cardinal/offline/downloads/engine.dart';
import 'package:cardinal/offline/downloads/plan.dart';
import 'package:cardinal/offline/format.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/offline/offline_scope.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/speech/clone_voice_page.dart';
import 'package:cardinal/speech/navigation_voice.dart';
import 'package:cardinal/speech/navigation_voice_page.dart';
import 'package:cardinal/speech/navigation_voice_samples.dart';
import 'package:cardinal/speech/pocket_speaker.dart';
import 'package:cardinal/speech/speech_engine.dart';
import 'package:cardinal/speech/voice_share.dart';
import 'package:cardinal/speech/user_voices.dart';
import 'package:cardinal/speech/voice_recorder.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/adaptive.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoIcons, CupertinoNavigationBar, CupertinoTextField;
import 'package:flutter/services.dart' show MethodChannel, PlatformException;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_downloads.dart';
import '../fakes/fake_location.dart';
import '../fakes/fake_navigation.dart';
import '../fakes/fake_place_store.dart';
import '../fakes/fake_purchases.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_saved_store.dart';
import '../fakes/fake_speech_audio.dart';
import '../fakes/fake_speech_engine.dart';
import '../fakes/fake_transit.dart';
import '../fakes/fake_user_voices.dart';

const _speechId = 200;
const _encoderId = 201;
const _encoderBytes = 39 * 1000 * 1000;
const _encoderPath = '/offline/speech/2026-12-11/eng/encoder.gguf';

/// [seconds] of a recording, at 24 kHz.
VoiceRecording _recording(int seconds, {bool interrupted = false}) =>
    VoiceRecording(
      samples: Float32List(seconds * 24000),
      sampleRate: 24000,
      interrupted: interrupted,
    );

/// A [FakeSpeechEngine] writing into a log shared with the platform's voice, which
/// keeps the voices it clones.
class _Engine extends FakeSpeechEngine {
  _Engine(this._log);

  final List<String> _log;

  @override
  List<String> get log => _log;

  /// The voices cloned, in order.
  final cloned = <FakeSpeechVoice>[];

  @override
  Future<SpeechVoice> cloneVoice(Float32List samples, int sampleRate) async {
    final voice = await super.cloneVoice(samples, sampleRate);
    cloned.add(voice as FakeSpeechVoice);
    return voice;
  }
}

/// The user's voices, which can't be added to: a full disk, say.
class _FullVoices extends FakeUserVoices {
  @override
  Future<String> add(
    String name,
    SpeechVoice voice, {
    VoiceLink? source,
  }) async => throw const FileSystemException('No space left on device');
}

class _Downloads extends FakeOfflineDownloads {
  bool fail = false;
  @override
  Future<SpeechFiles?> speechFiles() async {
    if (fail) throw const FileSystemException('read failed');
    return super.speechFiles();
  }
}

class _SlowSave extends FakeUserVoices {
  final delay = Completer<void>();
  @override
  Future<String> add(
    String name,
    SpeechVoice voice, {
    VoiceLink? source,
  }) async {
    await delay.future;
    return super.add(name, voice);
  }
}

/// The navigation voice page over fakes, with speech's data ready, Clone a voice opening
/// the flow as the app opens it, and navigation's speaker over fakes cloning and
/// previewing.
class _Flow {
  _Flow({
    required this.entitlements,
    Map<String, String> voices = const {},
    RegionState? encoder = RegionState.ready,
    FakeUserVoices? userVoices,
  }) : voices = userVoices ?? FakeUserVoices(voices) {
    this.encoder(encoder);
  }

  final Entitlements entitlements;
  final FakeUserVoices voices;
  final settings = SettingsStore.inMemory();
  final downloads = _Downloads();
  final log = <String>[];
  late final engine = _Engine(log);
  final player = FakePcmPlayer();
  final focus = FakeFocus();
  late final shared = SharedSpeechFocus(focus);
  late final platform = FakePlatformSpeaker(log, shared.share());
  late final speaker = PocketSpeaker(
    platform: platform,
    downloads: Future.value(downloads),
    settings: settings,
    userVoicePath: voices.path,
    canUseUserVoices: () => entitlements.allows(PremiumFeature.userVoices),
    userVoicesAllowance: entitlements,
    player: player,
    open: engine.open,
    focus: shared.share(),
  );

  /// Six seconds, unless a test says otherwise.
  final recorder = FakeVoiceRecorder()..recording = _recording(6);
  final location = FakeLocation();

  /// Speech's data ready, and the encoder's region in [state], or none.
  void encoder(
    RegionState? state, {
    int bytesDone = 0,
    int bytesTotal = _encoderBytes,
  }) => downloads.emit([
    fakeRegion(_speechId, kind: RegionKind.speech, state: RegionState.ready),
    if (state != null)
      fakeRegion(
        _encoderId,
        kind: RegionKind.speechEncoder,
        state: state,
        bytesDone: bytesDone,
        bytesTotal: bytesTotal,
      ),
  ]);

  /// What the new voices said, in order: `cloned <n> <text> (speed <s>, pitch <p>)`.
  List<String> get previews => [
    for (final e in log)
      if (e.startsWith('speak cloned ')) e.substring('speak '.length),
  ];

  Future<String?> get choice => settings.get(navigationVoice);

  Future<void> pump(
    WidgetTester tester, {
    TargetPlatform? platform,
    OfflineMode? offline,
    NavigationController? navigation,
  }) async {
    tester.view
      ..physicalSize = const Size(400, 800) * 2
      ..devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    Widget app = MaterialApp(
      theme: platform == null
          ? null
          : appTheme(Brightness.light, platform: platform),
      home: const NavigationVoicePage(openCloneVoice: openCloneVoice),
    );
    if (navigation != null) {
      app = NavigationScope(
        controller: navigation,
        screen: NavigationScreen(),
        child: app,
      );
    }
    final places = FakePlaceStore();
    await tester.pumpWidget(
      PremiumScope(
        entitlements: entitlements,
        child: OfflineModeScope(
          mode: offline ?? OfflineMode.fixed(false),
          child: StoreScope(
            store: Store.withoutDatabase(
              places: places,
              saved: FakeSavedStore(places),
              settings: settings,
            ),
            child: OfflineScope(
              downloads: Future.value(downloads),
              freeBytes: () async => 64 * 1000 * 1000 * 1000,
              child: DirectionsScope(
                routes: FakeRoutes(),
                transit: FakeTransit(),
                location: location,
                child: SpeechScope(
                  voices: voices,
                  samples: speaker,
                  cloning: speaker,
                  recorder: recorder,
                  child: app,
                ),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
  }

  /// Taps Clone a voice, and waits for the flow to open; [settle] unless something on it
  /// spins.
  Future<void> open(WidgetTester tester, {bool settle = true}) async {
    await tester.tap(find.text('Clone a voice'));
    if (settle) {
      await tester.pumpAndSettle();
    } else {
      await _frames(tester);
    }
  }

  /// Opens the flow, ticks the box, and records until Stop.
  Future<void> record(WidgetTester tester) async {
    await open(tester);
    await tester.tap(find.text(voiceConsent));
    await tester.pump();
    await tester.tap(find.text('Record'));
    await tester.pump();
    await tester.pump(const Duration(seconds: 6));
    await tester.tap(find.text('Stop'));
    await tester.pump();
  }
}

/// Enough frames for an event and what it changes, and the pages' transitions, without
/// waiting on a spinner that never stops.
Future<void> _frames(WidgetTester tester) async {
  for (var i = 0; i < 10; i++) {
    await tester.pump(const Duration(milliseconds: 100));
  }
}

AppButton _button(WidgetTester tester, String label) =>
    tester.widget<AppButton>(find.widgetWithText(AppButton, label));

bool _enabled(WidgetTester tester, String label) =>
    _button(tester, label).onPressed != null;

VoiceLevelMeter _meter(WidgetTester tester) =>
    tester.widget<VoiceLevelMeter>(find.byType(VoiceLevelMeter));

String _name(WidgetTester tester) =>
    tester.widget<TextField>(find.byType(TextField)).controller!.text;

/// The name field's hint, and whether it shows.
String? _hint(WidgetTester tester) {
  final hint = tester
      .widget<TextField>(find.byType(TextField))
      .decoration!
      .hintText;
  expect(find.text(hint!), findsOneWidget);
  return hint;
}

/// Whether [label]'s row on the navigation voice page is ticked.
bool _ticked(String label) => find
    .descendant(
      of: find.ancestor(of: find.text(label), matching: find.byType(ListTile)),
      matching: find.byIcon(Icons.check),
    )
    .evaluate()
    .isNotEmpty;

const _intro = 'Cloning a voice needs one more download.';

void _startTrip(NavigationController trip) {
  trip.start(
    route: fakeRoute([
      [1.52, 42.50],
      [1.53, 42.51],
    ]),
    mode: TravelMode.driving,
    wheelchair: false,
  );
}

Matcher _preview({double speed = defaultVoiceSpeed, double pitch = 0.0}) =>
    isIn(
      navigationVoiceSamples.map(
        (text) => 'cloned 1 $text (speed $speed, pitch $pitch)',
      ),
    );

void main() {
  testWidgets('a trip disables recording on the open page', (tester) async {
    final flow = _Flow(entitlements: await activeEntitlements());
    final trip = fakeNavigationController();
    await flow.pump(tester, navigation: trip);
    await flow.open(tester);
    await tester.tap(find.text(voiceConsent));
    await tester.pump();
    expect(_enabled(tester, 'Record'), isTrue);
    _startTrip(trip);
    await tester.pump();
    expect(_enabled(tester, 'Record'), isFalse);
    expect(flow.recorder.log, isEmpty);
    unawaited(trip.end());
    await tester.pumpAndSettle();
  });

  testWidgets('a trip cancels a recording without cloning it', (tester) async {
    final flow = _Flow(entitlements: await activeEntitlements());
    final trip = fakeNavigationController();
    await flow.pump(tester, navigation: trip);
    await flow.open(tester);
    await tester.tap(find.text(voiceConsent));
    await tester.pump();
    await tester.tap(find.text('Record'));
    await tester.pump();
    expect(flow.recorder.isRecording, isTrue);
    _startTrip(trip);
    await tester.pump();
    expect(flow.recorder.log.last, 'cancel');
    expect(flow.recorder.isRecording, isFalse);
    expect(flow.engine.cloned, isEmpty);
    unawaited(trip.end());
    await tester.pumpAndSettle();
  });

  testWidgets('expiry while cloning discards the result without a preview', (
    tester,
  ) async {
    final store = FakePurchases(current: const PremiumInfo(active: true));
    final flow = _Flow(entitlements: await fakeEntitlements(store));
    final cloning = Completer<void>();
    flow.engine.cloneWaitsFor = cloning.future;
    await flow.pump(tester);
    await flow.record(tester);
    await _frames(tester);
    store.update(const PremiumInfo(active: false));
    await tester.pump();
    cloning.complete();
    await tester.pumpAndSettle();
    expect(flow.engine.cloned.single.disposed, isTrue);
    expect(flow.previews, isEmpty);
    expect(find.text('Save'), findsNothing);
    expect(await flow.choice, isNull);
  });

  testWidgets('expiry while saving leaves no new voice or setting', (
    tester,
  ) async {
    final store = FakePurchases(current: const PremiumInfo(active: true));
    final slow = _SlowSave();
    final flow = _Flow(
      entitlements: await fakeEntitlements(store),
      userVoices: slow,
    );
    await flow.pump(tester);
    await flow.record(tester);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Save'));
    await tester.pump();
    store.update(const PremiumInfo(active: false));
    await tester.pump();
    slow.delay.complete();
    await tester.pumpAndSettle();
    expect(await flow.voices.list(), isEmpty);
    expect(await flow.choice, isNull);
  });

  testWidgets('save finishing during Back leaves the voice picker open', (
    tester,
  ) async {
    final slow = _SlowSave();
    final flow = _Flow(
      entitlements: await activeEntitlements(),
      userVoices: slow,
    );
    await flow.pump(tester);
    await flow.record(tester);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Save'));
    await tester.pump();
    await tester.pageBack();
    await tester.pump(const Duration(milliseconds: 50));
    slow.delay.complete();
    await tester.pumpAndSettle();
    expect(find.text('System voice'), findsOneWidget);
    expect(await flow.voices.list(), hasLength(1));
  });

  testWidgets('retry reads the installed encoder without downloading again', (
    tester,
  ) async {
    final flow = _Flow(
      entitlements: await activeEntitlements(),
      encoder: RegionState.downloading,
    );
    await flow.pump(tester);
    await flow.open(tester, settle: false);
    flow.downloads.fail = true;
    flow.encoder(RegionState.ready);
    await _frames(tester);
    flow.downloads.fail = false;
    await tester.tap(find.text('Retry'));
    await tester.pumpAndSettle();
    expect(find.text('Record'), findsOneWidget);
    expect(flow.downloads.retried, isEmpty);
    expect(flow.downloads.startedSpeechEncoder, isEmpty);
  });

  group('the encoder', () {
    testWidgets('absent: one more download, its size once measured, then '
        'Download, its progress, a failure and Retry, and the passage once '
        'ready', (tester) async {
      final flow = _Flow(
        entitlements: await activeEntitlements(),
        encoder: null,
      );
      final measuring = Completer<SpeechEncoderPlan?>();
      flow.downloads.onPlanSpeechEncoder = () => measuring.future;
      await flow.pump(tester);
      await flow.open(tester);
      expect(find.text(_intro), findsOneWidget);
      // No number until it's measured, and nothing to download yet.
      expect(find.textContaining('MB'), findsNothing);
      expect(_enabled(tester, 'Download'), isFalse);
      final button = tester.getRect(find.byType(AppButton));

      measuring.complete(fakeSpeechEncoderPlan());
      await tester.pumpAndSettle();
      expect(find.text(formatBytes(_encoderBytes)), findsOneWidget);
      expect(tester.getRect(find.byType(AppButton)), button);

      await tester.tap(find.text('Download'));
      await tester.pump();
      expect(flow.downloads.startedSpeechEncoder, [isA<SpeechEncoderPlan>()]);
      expect(find.text('Downloading…'), findsOneWidget);
      expect(_button(tester, 'Download').busy, isTrue);

      flow.encoder(RegionState.downloading, bytesDone: 12 * 1000 * 1000);
      await _frames(tester);
      expect(
        find.text(
          'Downloading · ${formatBytes(12 * 1000 * 1000)} of '
          '${formatBytes(_encoderBytes)}',
        ),
        findsOneWidget,
      );
      expect(tester.getRect(find.byType(AppButton)), button);

      flow.encoder(RegionState.failed);
      await _frames(tester);
      expect(find.text('Download failed'), findsOneWidget);
      expect(tester.getRect(find.byType(AppButton)), button);
      await tester.tap(find.text('Retry'));
      await tester.pump();
      expect(flow.downloads.retried, [_encoderId]);

      flow.encoder(RegionState.installing);
      await _frames(tester);
      expect(find.text('Finishing…'), findsOneWidget);

      flow.encoder(RegionState.ready);
      await tester.pumpAndSettle();
      expect(find.text(_intro), findsNothing);
      expect(find.text(cloneVoicePassage), findsOneWidget);
      expect(flow.downloads.plannedSpeechEncoder, 1);
    });

    testWidgets("unmeasurable, or none in the release: it's unavailable", (
      tester,
    ) async {
      for (final plan in <Future<SpeechEncoderPlan?> Function()>[
        () async => throw const SocketException('no connection'),
        () async => null,
      ]) {
        final flow = _Flow(
          entitlements: await activeEntitlements(),
          encoder: null,
        );
        flow.downloads.onPlanSpeechEncoder = plan;
        await flow.pump(tester);
        await flow.open(tester);
        expect(find.text('Unavailable right now'), findsOneWidget);
        expect(_enabled(tester, 'Download'), isFalse);
        await tester.pumpWidget(const SizedBox());
      }
    });

    testWidgets('in offline mode it asks nothing and needs internet, and is '
        'measured once offline mode is off', (tester) async {
      final flow = _Flow(
        entitlements: await activeEntitlements(),
        encoder: null,
      );
      final offline = OfflineMode.fixed(true);
      await flow.pump(tester, offline: offline);
      await flow.open(tester);
      expect(find.text(_intro), findsOneWidget);
      expect(find.text('Needs internet'), findsOneWidget);
      expect(_enabled(tester, 'Download'), isFalse);
      expect(flow.downloads.plannedSpeechEncoder, 0);

      await offline.set(false);
      await tester.pumpAndSettle();
      expect(flow.downloads.plannedSpeechEncoder, 1);
      expect(find.text(formatBytes(_encoderBytes)), findsOneWidget);
      expect(_enabled(tester, 'Download'), isTrue);
    });

    testWidgets('already downloading: its progress, without measuring', (
      tester,
    ) async {
      final flow = _Flow(
        entitlements: await activeEntitlements(),
        encoder: RegionState.downloading,
      );
      await flow.pump(tester);
      await flow.open(tester, settle: false);
      expect(find.text(_intro), findsOneWidget);
      expect(
        find.text(
          'Downloading · ${formatBytes(0)} of ${formatBytes(_encoderBytes)}',
        ),
        findsOneWidget,
      );
      expect(flow.downloads.plannedSpeechEncoder, 0);
      flow.encoder(RegionState.ready);
      await tester.pumpAndSettle();
      expect(find.text(cloneVoicePassage), findsOneWidget);
    });

    testWidgets('present: the step never shows, and nothing is measured', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await tester.tap(find.text('Clone a voice'));
      for (var i = 0; i < 10; i++) {
        await tester.pump(const Duration(milliseconds: 50));
        expect(find.text(_intro), findsNothing);
      }
      await tester.pumpAndSettle();
      expect(find.text(cloneVoicePassage), findsOneWidget);
      expect(flow.downloads.plannedSpeechEncoder, 0);
    });
  });

  group('audio file', () {
    const channel = MethodChannel('cardinal/speech/audio_file');
    const choose = 'Choose audio file';
    Map<String, Object> clip(int seconds) => {
      'sampleRate': 44100,
      'samples': Float32List(seconds * 44100),
    };

    void picker(WidgetTester tester, Future<Object?> Function() respond) {
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) {
        expect(call.method, 'pick');
        return respond();
      });
    }

    Future<void> selectFile(WidgetTester tester) async {
      await tester.tap(find.text('Audio file'));
      await tester.pumpAndSettle();
      expect(find.text(cloneVoicePassage), findsNothing);
      expect(find.text('Only the first 8 seconds are used.'), findsOneWidget);
      expect(find.textContaining('comfortable sharing'), findsOneWidget);
      expect(_enabled(tester, choose), isFalse);
      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      expect(_enabled(tester, choose), isTrue);
    }

    testWidgets(
      'fresh consent, eight seconds, preview and save without the microphone',
      (tester) async {
        final flow = _Flow(entitlements: await activeEntitlements());
        await flow.pump(tester);
        await flow.open(tester);
        await tester.tap(find.text(voiceConsent));
        await tester.pump();
        await selectFile(tester);
        picker(tester, () async => clip(12));
        await tester.tap(find.text(choose));
        await tester.pumpAndSettle();
        expect(flow.recorder.log, isEmpty);
        expect(flow.log, contains('cloneVoice ${8 * 44100} 44100'));
        expect(flow.previews, [_preview()]);
        await tester.enterText(find.byType(TextField), 'Alex');
        await tester.tap(find.text('Save'));
        await tester.pumpAndSettle();
        expect(await flow.voices.list(), [
          const UserVoice(id: 'added1', name: 'Alex'),
        ]);
        expect(await flow.choice, userVoice('added1'));
      },
    );

    testWidgets('cancel, unreadable, short and silent files allow a retry', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester, platform: TargetPlatform.iOS);
      await flow.open(tester);
      await selectFile(tester);
      Future<void> pick(Future<Object?> Function() respond) async {
        picker(tester, respond);
        await tester.tap(find.text(choose));
        await tester.pumpAndSettle();
      }

      await pick(() async => null);
      expect(_enabled(tester, choose), isTrue);
      expect(find.textContaining("Couldn't"), findsNothing);
      await pick(() async => throw PlatformException(code: 'invalid_audio'));
      expect(
        find.textContaining("Couldn't read this audio file"),
        findsOneWidget,
      );
      await pick(() async => clip(2));
      expect(find.textContaining('at least 3 seconds long'), findsOneWidget);
      expect(flow.log, isEmpty);
      flow.engine.cloneFailure = const SpeechError(
        kind: SpeechErrorKind.invalidAudio,
        message: 'no speech',
      );
      await pick(() async => clip(4));
      expect(find.textContaining("Couldn't find clear speech"), findsOneWidget);
      flow.engine.cloneFailure = null;
      await pick(() async => clip(3));
      expect(flow.log, contains('cloneVoice ${3 * 44100} 44100'));
      await tester.tap(find.text('Try another file'));
      await tester.pumpAndSettle();
      expect(_enabled(tester, choose), isFalse);
      expect(flow.engine.cloned.single.disposed, isTrue);
      expect(flow.recorder.log, isEmpty);
    });

    testWidgets('a trip during file selection cancels the pending clip', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      final trip = fakeNavigationController();
      await flow.pump(tester, navigation: trip);
      await flow.open(tester);
      await selectFile(tester);
      final selected = Completer<Object?>();
      picker(tester, () => selected.future);
      await tester.tap(find.text(choose));
      await tester.pump();
      _startTrip(trip);
      await tester.pump();
      unawaited(trip.end());
      await _frames(tester);
      selected.complete(clip(6));
      await tester.pumpAndSettle();
      expect(flow.log, isEmpty);
      expect(_enabled(tester, choose), isTrue);
    });
  });

  group('recording', () {
    testWidgets('the passage, and Record only once the box is ticked', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.open(tester);
      expect(find.text('Clone a voice'), findsOneWidget);
      expect(find.text('Read this aloud in your usual voice:'), findsOneWidget);
      expect(find.text(cloneVoicePassage), findsOneWidget);
      expect(find.text(voiceConsent), findsOneWidget);
      expect(voiceConsent, contains('I agree not to impersonate'));
      expect(_enabled(tester, 'Record'), isFalse);
      await tester.tap(find.text('Record'));
      await tester.pump();
      expect(flow.recorder.log, isEmpty);

      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      expect(_enabled(tester, 'Record'), isTrue);
      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      expect(_enabled(tester, 'Record'), isFalse);
    });

    testWidgets('the microphone refused says so, and Record tries again', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      flow.recorder.answer = RecordStart.denied;
      await flow.pump(tester);
      await flow.open(tester);
      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      final record = tester.getRect(find.byType(AppButton));
      await tester.tap(find.text('Record'));
      await tester.pumpAndSettle();
      expect(
        find.text('Cardinal needs the microphone to record your voice.'),
        findsOneWidget,
      );
      expect(find.text('Open settings'), findsNothing);
      // Under Record: nothing above it moved.
      expect(tester.getRect(find.byType(AppButton).first), record);
      expect(_enabled(tester, 'Record'), isTrue);

      flow.recorder.answer = RecordStart.started;
      await tester.tap(find.text('Record'));
      await tester.pump();
      expect(flow.recorder.log, ['start 8000', 'start 8000']);
      expect(
        find.text('Cardinal needs the microphone to record your voice.'),
        findsNothing,
      );
      expect(find.text('Stop'), findsOneWidget);
    });

    testWidgets(
      "the microphone refused for good: Open settings opens the app's "
      'system settings',
      (tester) async {
        final flow = _Flow(entitlements: await activeEntitlements());
        flow.recorder.answer = RecordStart.permanentlyDenied;
        await flow.pump(tester);
        await flow.open(tester);
        await tester.tap(find.text(voiceConsent));
        await tester.pump();
        await tester.tap(find.text('Record'));
        await tester.pumpAndSettle();
        expect(
          find.text('The microphone is turned off for Cardinal.'),
          findsOneWidget,
        );
        await tester.tap(find.text('Open settings'));
        await tester.pump();
        expect(flow.location.appSettingsOpened, 1);
        expect(_enabled(tester, 'Record'), isTrue);
      },
    );

    testWidgets('a voice speaking, or no microphone, says so', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.open(tester);
      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      for (final (answer, message) in [
        (
          RecordStart.busy,
          "Can't record while a voice is speaking. Try again in a moment.",
        ),
        (RecordStart.unavailable, "The microphone isn't available right now."),
      ]) {
        flow.recorder.answer = answer;
        await tester.tap(find.text('Record'));
        await tester.pumpAndSettle();
        expect(find.text(message), findsOneWidget);
        expect(_enabled(tester, 'Record'), isTrue);
      }
    });

    testWidgets("while recording, the level and the time show where room was "
        'kept for them, the box holds, and Stop makes the voice', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.open(tester);
      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      final record = tester.getRect(find.byType(AppButton));
      final meter = tester.getRect(find.byType(VoiceLevelMeter));
      await tester.tap(find.text('Record'));
      await tester.pump();
      expect(flow.recorder.log, ['start 8000']);
      expect(find.text('Stop'), findsOneWidget);
      expect(find.text('0:00'), findsOneWidget);
      expect(tester.getRect(find.byType(AppButton)), record);
      expect(tester.getRect(find.byType(VoiceLevelMeter)), meter);

      // The level repaints the meter, and builds nothing again.
      final built = _meter(tester);
      flow.recorder.level(0.5);
      await tester.pump();
      expect(_meter(tester).level.value, 0.5);
      expect(identical(_meter(tester), built), isTrue);
      flow.recorder.level(0.8);
      await tester.pump();
      expect(_meter(tester).level.value, 0.8);

      await tester.pump(const Duration(seconds: 3));
      expect(find.text('0:03'), findsOneWidget);
      expect(tester.getRect(find.byType(AppButton)), record);

      // The box can't be unticked under a recording.
      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      expect(find.text('Stop'), findsOneWidget);

      await tester.pump(const Duration(seconds: 3));
      await tester.tap(find.text('Stop'));
      await tester.pump();
      expect(flow.recorder.log, ['start 8000', 'stop']);
      await tester.pumpAndSettle();
      expect(flow.log, contains('cloneVoice ${6 * 24000} 24000'));
      expect(find.text('Play again'), findsOneWidget);
    });

    testWidgets('at 8 s it stops by itself, and the voice is made', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      flow.recorder.recording = _recording(8);
      await flow.pump(tester);
      await flow.open(tester);
      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      await tester.tap(find.text('Record'));
      await tester.pump();
      await tester.pump(const Duration(seconds: 8));
      expect(find.text('0:08'), findsOneWidget);
      flow.recorder.ended();
      await tester.pump();
      expect(flow.recorder.log, ['start 8000', 'stop']);
      await tester.pumpAndSettle();
      expect(flow.log, contains('cloneVoice ${8 * 24000} 24000'));
      expect(find.text('Play again'), findsOneWidget);
    });

    testWidgets("a recording under 3 s isn't made into a voice: too short, "
        'record again', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      flow.recorder.recording = VoiceRecording(
        samples: Float32List(2 * 24000 + 23999),
        sampleRate: 24000,
      );
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      expect(
        find.text(
          'That was too short. Record again, reading the whole passage.',
        ),
        findsOneWidget,
      );
      expect(flow.log.where((e) => e.startsWith('cloneVoice')), isEmpty);
      expect(find.text(cloneVoicePassage), findsOneWidget);
      expect(_enabled(tester, 'Record'), isTrue);

      // Three seconds will do.
      flow.recorder.recording = _recording(3);
      await tester.tap(find.text('Record'));
      await tester.pump();
      await tester.tap(find.text('Stop'));
      await tester.pumpAndSettle();
      expect(find.text('Play again'), findsOneWidget);
    });

    testWidgets("a recording interrupted by a call says so, and isn't made "
        'into a voice', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      flow.recorder.recording = _recording(4, interrupted: true);
      await flow.pump(tester);
      await flow.open(tester);
      await tester.tap(find.text(voiceConsent));
      await tester.pump();
      await tester.tap(find.text('Record'));
      await tester.pump();
      flow.recorder.ended();
      await tester.pumpAndSettle();
      expect(flow.recorder.log, ['start 8000', 'stop']);
      expect(
        find.text('Recording was interrupted. Record again.'),
        findsOneWidget,
      );
      expect(flow.log.where((e) => e.startsWith('cloneVoice')), isEmpty);
      expect(_enabled(tester, 'Record'), isTrue);
    });
  });

  group('making the voice', () {
    testWidgets('a spinner and a line while the encoder is attached and the '
        'voice cloned; then its preview plays once, and Play again plays it '
        'again', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      final cloning = Completer<void>();
      flow.engine.cloneWaitsFor = cloning.future;
      await flow.pump(tester);
      await flow.record(tester);
      await _frames(tester);
      expect(find.text('Making your voice…'), findsOneWidget);
      expect(find.byType(CircularProgressIndicator), findsOneWidget);
      expect(flow.log, [
        'open $englishSpeechModel ${fakeSpeechFiles().model} '
            '${fakeSpeechFiles().tokenizer}',
        'attachEncoder $_encoderPath',
        'cloneVoice ${6 * 24000} 24000',
      ]);

      cloning.complete();
      await tester.pumpAndSettle();
      expect(find.text('Making your voice…'), findsNothing);
      expect(_name(tester), '');
      expect(_hint(tester), 'My voice');
      // At the speed and pitch navigation speaks at, unset here.
      expect(flow.previews, [_preview()]);
      expect(flow.player.log, contains('finish'));

      await tester.tap(find.text('Play again'));
      await tester.pumpAndSettle();
      expect(flow.previews, [_preview(), _preview()]);
      expect(flow.previews.last, isNot(flow.previews.first));
    });

    testWidgets('the preview is at the speed and pitch stored', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.settings.set(navigationVoiceSpeed, 1.6);
      await flow.settings.set(navigationVoicePitch, 4.0);
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      expect(flow.previews, [_preview(speed: 1.6, pitch: 4.0)]);
    });

    testWidgets("a recording that can't be cloned, or an error, says so, and "
        'goes back to recording', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      flow.engine.cloneFailure = const SpeechError(
        kind: SpeechErrorKind.invalidAudio,
        message: 'no speech in the recording',
      );
      await flow.record(tester);
      await tester.pumpAndSettle();
      expect(
        find.text(
          "Couldn't make a voice from that recording. Record again somewhere "
          'quiet.',
        ),
        findsOneWidget,
      );
      expect(find.text(cloneVoicePassage), findsOneWidget);
      expect(_enabled(tester, 'Record'), isTrue);

      flow.engine.cloneFailure = const SpeechError(
        kind: SpeechErrorKind.runtime,
        message: 'boom',
      );
      await tester.tap(find.text('Record'));
      await tester.pump();
      await tester.tap(find.text('Stop'));
      await tester.pumpAndSettle();
      expect(
        find.text('Something went wrong making your voice. Record again.'),
        findsOneWidget,
      );
      expect(flow.previews, isEmpty);
      expect(flow.platform.saying, 0);
      expect(flow.log.where((e) => e.startsWith('platform:')), isEmpty);
    });

    testWidgets('backing out while it is made discards the voice once it '
        'comes', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      final cloning = Completer<void>();
      flow.engine.cloneWaitsFor = cloning.future;
      await flow.pump(tester);
      await flow.record(tester);
      await _frames(tester);
      expect(find.text('Making your voice…'), findsOneWidget);
      await tester.pageBack();
      await tester.pumpAndSettle();
      expect(find.text('Making your voice…'), findsNothing);
      expect(find.text('System voice'), findsOneWidget);

      cloning.complete();
      await tester.pumpAndSettle();
      expect(flow.engine.cloned.single.disposed, isTrue);
      expect(flow.previews, isEmpty);
      expect(await flow.voices.list(), isEmpty);
      expect(await flow.choice, isNull);
    });

    testWidgets('a trip starting while it is made: it is made, without the '
        'preview, and Play again says nothing during the trip', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      final cloning = Completer<void>();
      flow.engine.cloneWaitsFor = cloning.future;
      final trip = fakeNavigationController();
      await flow.pump(tester, navigation: trip);
      await flow.record(tester);
      await _frames(tester);
      trip.start(
        route: fakeRoute([
          [1.52, 42.50],
          [1.53, 42.51],
        ]),
        mode: TravelMode.driving,
        wheelchair: false,
      );
      expect(trip.state, isNot(NavigationState.idle));
      cloning.complete();
      await tester.pumpAndSettle();
      expect(find.text('Play again'), findsOneWidget);
      expect(_name(tester), '');
      expect(flow.previews, isEmpty);
      await tester.tap(find.text('Play again'));
      await tester.pumpAndSettle();
      expect(flow.previews, isEmpty);
      expect(flow.player.log, isEmpty);
      // Its fixes' fake may never say it's stopped them.
      unawaited(trip.end());
      await tester.pumpAndSettle();
    });
  });

  group('naming and saving', () {
    testWidgets('the field starts empty, with the default name for its hint, '
        'under the label Name', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      expect(_name(tester), '');
      expect(_hint(tester), 'My voice');
      expect(find.text('Name'), findsOneWidget);
      expect(_enabled(tester, 'Save'), isTrue);
    });

    testWidgets('the default is numbered past the names taken', (tester) async {
      final flow = _Flow(
        entitlements: await activeEntitlements(),
        voices: {'a': 'My voice', 'b': 'my voice 2'},
      );
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      expect(_name(tester), '');
      expect(_hint(tester), 'My voice 3');
    });

    testWidgets('saved with the field empty, the voice takes the default '
        'name, numbered when "My voice" is taken', (tester) async {
      final flow = _Flow(
        entitlements: await activeEntitlements(),
        voices: {'a': 'My voice'},
      );
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      expect(_hint(tester), 'My voice 2');
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(await flow.voices.list(), [
        const UserVoice(id: 'a', name: 'My voice'),
        const UserVoice(id: 'added1', name: 'My voice 2'),
      ]);
      expect(await flow.choice, userVoice('added1'));
    });

    testWidgets('a name of spaces alone counts as empty: saved under the '
        'default', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField), '   ');
      await tester.pump();
      expect(_enabled(tester, 'Save'), isTrue);
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(await flow.voices.list(), [
        const UserVoice(id: 'added1', name: 'My voice'),
      ]);
    });

    testWidgets('Save adds the voice by its name, trimmed, chooses it, and '
        'goes back to the page, where it is ticked under My voices', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      expect(
        find.text('Saving selects this voice for English guidance.'),
        findsOneWidget,
      );
      await tester.enterText(find.byType(TextField), '  Mum  ');
      await tester.pump();
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(await flow.voices.list(), [
        const UserVoice(id: 'added1', name: 'Mum'),
      ]);
      expect(await flow.choice, userVoice('added1'));
      expect(find.text('Play again'), findsNothing);
      expect(find.text('System voice'), findsOneWidget);
      expect(_ticked('Mum'), isTrue);
      // What was in memory is let go of; the saved voice is the file.
      expect(flow.engine.cloned.single.disposed, isTrue);
    });

    testWidgets('a name is cut at $maxVoiceNameLength characters', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField), 'x' * 50);
      await tester.pump();
      expect(_name(tester), 'x' * maxVoiceNameLength);
      expect(_enabled(tester, 'Save'), isTrue);
    });

    testWidgets('Record again discards the voice, and goes back to the '
        'passage, the box still ticked', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Record again'));
      await tester.pumpAndSettle();
      expect(flow.engine.cloned.single.disposed, isTrue);
      expect(find.text(cloneVoicePassage), findsOneWidget);
      expect(find.text('Play again'), findsNothing);
      expect(_enabled(tester, 'Record'), isTrue);
      expect(await flow.voices.list(), isEmpty);
    });

    testWidgets('backing out of the preview discards the voice; nothing is '
        'saved', (tester) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      await tester.pageBack();
      await tester.pumpAndSettle();
      expect(find.text('System voice'), findsOneWidget);
      expect(flow.engine.cloned.single.disposed, isTrue);
      expect(await flow.voices.list(), isEmpty);
      expect(await flow.choice, isNull);
    });

    testWidgets("a voice that can't be saved says so, and stays", (
      tester,
    ) async {
      final flow = _Flow(
        entitlements: await activeEntitlements(),
        userVoices: _FullVoices(),
      );
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(find.text("Couldn't save your voice. Try again."), findsOneWidget);
      expect(find.text('Play again'), findsOneWidget);
      expect(_enabled(tester, 'Save'), isTrue);
      expect(flow.engine.cloned.single.disposed, isFalse);
      expect(await flow.choice, isNull);
    });

    testWidgets('the keyboard opening for the name moves nothing', (
      tester,
    ) async {
      final flow = _Flow(entitlements: await activeEntitlements());
      await flow.pump(tester);
      await flow.record(tester);
      await tester.pumpAndSettle();
      const labels = ['Play again', 'Save', 'Record again'];
      Map<String, Rect> where() => {
        for (final label in labels) label: tester.getRect(find.text(label)),
        'field': tester.getRect(find.byType(TextField)),
      };
      final before = where();
      await tester.showKeyboard(find.byType(TextField));
      tester.view.viewInsets = const FakeViewPadding(bottom: 300 * 2);
      addTearDown(tester.view.resetViewInsets);
      await tester.pumpAndSettle();
      expect(where(), before);
    });
  });

  testWidgets('on iOS: a navigation bar, a circle to tick, and a text field', (
    tester,
  ) async {
    final flow = _Flow(entitlements: await activeEntitlements());
    await flow.pump(tester, platform: TargetPlatform.iOS);
    await flow.open(tester);
    expect(find.byType(CupertinoNavigationBar), findsOneWidget);
    expect(find.byType(AppBar), findsNothing);
    expect(find.byIcon(CupertinoIcons.circle), findsOneWidget);
    await tester.tap(find.text(voiceConsent));
    await tester.pump();
    expect(find.byIcon(CupertinoIcons.checkmark_circle_fill), findsOneWidget);
    expect(_enabled(tester, 'Record'), isTrue);
    await tester.tap(find.text('Record'));
    await tester.pump();
    await tester.tap(find.text('Stop'));
    await tester.pumpAndSettle();
    final field = tester.widget<CupertinoTextField>(
      find.byType(CupertinoTextField),
    );
    expect(field.controller!.text, '');
    expect(field.placeholder, 'My voice');
    expect(find.text('My voice'), findsOneWidget);
    // The placeholder alone, as iOS's fields have it.
    expect(find.text('Name'), findsNothing);
  });

  test('defaultVoiceName', () {
    expect(defaultVoiceName([]), 'My voice');
    expect(defaultVoiceName(['Mum']), 'My voice');
    expect(defaultVoiceName(['my voice']), 'My voice 2');
    expect(
      defaultVoiceName(['My voice', 'My voice 2', 'My Voice 3']),
      'My voice 4',
    );
    expect(defaultVoiceName(['My voice 2']), 'My voice');
  });
}
