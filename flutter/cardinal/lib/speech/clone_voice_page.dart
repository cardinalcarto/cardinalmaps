/// Make a navigation voice from the microphone or an audio file.
library;

import 'dart:async';

import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoActivityIndicator,
        CupertinoIcons,
        CupertinoNavigationBar,
        CupertinoPageRoute,
        CupertinoPageScaffold,
        CupertinoTextField;
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../directions/route_source.dart' show DirectionsScope;
import '../go/go_scope.dart';
import '../navigation/navigation_scope.dart';
import '../offline/downloads/database.dart' show RegionState;
import '../offline/downloads/engine.dart';
import '../offline/downloads/plan.dart';
import '../offline/format.dart';
import '../offline/offline_mode.dart';
import '../offline/offline_scope.dart';
import '../premium/entitlements.dart';
import '../premium/purchases.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import 'navigation_voice.dart';
import 'navigation_voice_page.dart';
import 'navigation_voice_samples.dart';
import 'pocket_speaker.dart';
import 'speech_download.dart';
import 'speech_engine.dart';
import 'user_voices.dart';
import 'voice_recorder.dart';

/// What the user reads aloud to make a voice: some 6 s of speech at an ordinary reading
/// pace (17 words; 6.4 s at 160 words a minute, 7.8 s at a slow 130, still under the
/// recorder's 8 s), with most of English's consonants and vowels in it.
const cloneVoicePassage =
    'Ruth packed warm bread, sharp cheese and fresh plums, then drove south '
    'with Joy along the coast.';

/// What the user confirms before recording or choosing a file.
const voiceConsent =
    'I have permission to clone this voice. I agree not to impersonate or harass anyone. Moderators can hear reported voices.';

/// The shortest recording made into a voice: half the passage's 6 s. Shorter is more
/// likely a Stop tapped by mistake, or a reading cut off near its start, than the
/// passage read, and makes a voice that sounds little like its speaker.
const minimumVoiceRecording = Duration(seconds: 3);

/// The longest a voice's name may be: room for a person's name or two, most of which
/// the navigation voice page shows before it cuts the rest off.
const maxVoiceNameLength = 40;

/// The name a new voice is saved under unless the user types one: "My voice", or
/// "My voice 2", 3 and so on if the user has voices by those names already ([taken],
/// case ignored).
String defaultVoiceName(Iterable<String> taken) {
  final names = {for (final name in taken) name.trim().toLowerCase()};
  const base = 'My voice';
  if (!names.contains(base.toLowerCase())) return base;
  for (var n = 2; ; n++) {
    if (!names.contains('${base.toLowerCase()} $n')) return '$base $n';
  }
}

/// Opens [CloneVoicePage] over [context]'s page, full screen as Settings' pages are: iOS's
/// on iOS, Material's elsewhere. It isn't one of the router's locations, so a restored
/// app never comes back to it: the flow starts only from Clone a voice, once premium
/// allows it and no trip is under way, and its recording isn't kept to come back to.
Future<void> openCloneVoice(BuildContext context) =>
    Navigator.of(context).push<void>(
      isCupertinoOf(context)
          ? CupertinoPageRoute(builder: (_) => const CloneVoicePage())
          : MaterialPageRoute(builder: (_) => const CloneVoicePage()),
    );

/// The flow's steps.
enum _Step {
  /// Speech synthesis's files and offline mode are being read: nothing shows.
  loading,

  /// The encoder, which cloning needs, is offered for download, or downloading.
  encoder,

  /// The source, consent box, and Record or Choose audio file.
  record,

  /// The recording is being made into a voice.
  processing,

  /// The voice's preview, its name, and Save.
  preview,
}

/// Where the encoder's size is, before its download starts.
enum _Measure { measuring, measured, unavailable }

/// What the encoder's step shows.
enum _EncoderState {
  measuring,
  measured,
  unavailable,
  offline,
  downloading,
  finishing,
  readFailed,
  failed,
  deleting,
}

enum _Source { microphone, file }

/// Why the record step is back where it started.
enum _Problem {
  unreadableFile,
  denied,
  permanentlyDenied,
  busy,
  unavailable,
  tooShort,
  interrupted,
  invalidAudio,
  failed,
}

/// Makes a voice from a recording, in four steps on one page, each faded into the next.
/// The page shows once speech synthesis's files and offline mode have been read, so the
/// first step is never one that goes at once.
///
/// | Step | Shows | When | Then |
/// |---|---|---|---|
/// | encoder | that cloning a voice needs one more download, and Download | the encoder isn't downloaded ([SpeechFiles.encoder] null) | — |
/// | encoder | no size, Download disabled | it's being measured | — |
/// | encoder | the size; Download | measured | Download starts it ([OfflineDownloads.startSpeechEncoder]) |
/// | encoder | "Unavailable right now", Download disabled | it couldn't be measured, or the release has none | — |
/// | encoder | "Needs internet", Download disabled | offline mode (nothing is asked of the network) | measured once it's off |
/// | encoder | "Downloading · x of y", "Finishing…", "Deleting…", Download busy | its region's state | — |
/// | encoder | "Download failed"; Retry | its region failed | Retry retries it |
/// | encoder | files could not be read | Retry | read the local encoder again |
/// | encoder | — | its region is ready, with the file | record, by itself |
/// | record | the source, consent box, Record or Choose audio file disabled until ticked | the encoder is there | changing source clears consent |
/// | record | Choose audio file busy | the picker is open or reading the clip | cancellation returns here |
/// | record | Record busy | tapped: the microphone is asked for, if need be | — |
/// | record | why, Record still there | denied, busy, unavailable | Record tries again |
/// | record | why, and Open settings | permanently denied | the app's system settings |
/// | record | the level and the time; Stop; the box can't change | recording | Stop, or 8 s, ends it |
/// | record | why | shorter than [minimumVoiceRecording], or interrupted (a call) | Record again |
/// | processing | a spinner and one line | a recording long enough | the voice is cloned ([VoiceCloning.cloneVoice]); back discards it when it comes |
/// | record | why | cloning failed (no voice in it, or an error) | Record again |
/// | preview | Play again, the name's field empty with the default name as its hint ("My voice", numbered if taken: [defaultVoiceName]), Save, Record again | cloned | a sample plays once, at the speed and pitch navigation speaks at ([navigationVoiceSpeed], [navigationVoicePitch]), unless a trip has started |
/// | preview | Save busy | Save | the voice is added under the name typed, trimmed, or the default if that's blank (nothing, or spaces), and chosen ([navigationVoice]); back to the navigation voice page |
/// | preview | why, under Save | saving failed | — |
/// | record | the passage | Record again | the voice is discarded |
/// | any | — | back | the recording, or the voice, is discarded |
///
/// Play again, like the navigation voice page's samples, says nothing during a trip,
/// whose announcements it would cut off. The recording is kept in memory only until
/// it's cloned or found wanting; nothing is written but the voice saved.
class CloneVoicePage extends StatefulWidget {
  const CloneVoicePage({super.key});

  @override
  State<CloneVoicePage> createState() => _CloneVoicePageState();
}

class _CloneVoicePageState extends State<CloneVoicePage> {
  _Step _step = _Step.loading;
  bool _opened = false;
  late final Listenable _access;
  late final Entitlements _premium;
  late bool _onTrip;
  bool _expired = false;

  bool get _allowed => _premium.allows(PremiumFeature.userVoices);
  bool get _canRecord => !_expired && !_onTrip && _allowed;

  late SettingsStore _settings;
  UserVoices? _voices;
  VoiceCloning? _cloning;
  VoiceRecorder? _recorder;
  OfflineMode? _mode;
  OfflineDownloads? _downloads;

  // The encoder step.
  StreamSubscription<RegionProgress?>? _encoderWatch;
  RegionProgress? _encoderRegion;
  _Measure? _measure;
  SpeechEncoderPlan? _plan;

  /// Whether Download was tapped, and its region hasn't come yet.
  bool _encoderStarting = false;

  /// Identifies the pending encoder read so a replaced region cannot advance the page.
  Object? _encoderRead;
  bool _readFailed = false;

  // The record step.
  _Source _source = _Source.microphone;
  bool _consented = false;
  bool _picking = false;

  bool get _busy => _starting || _recording || _stopping || _picking;
  bool get _canStart =>
      _step == _Step.record && _consented && !_busy && _canRecord;

  /// Whether the recorder is being started: asking for the microphone, maybe.
  bool _starting = false;
  bool _recording = false;

  /// A trip can start and end before the recorder or file picker returns.
  bool _cancelled = false;

  /// Whether the recording is being taken from the recorder, once it's stopped.
  bool _stopping = false;
  _Problem? _problem;
  final _level = ValueNotifier<double>(0);
  final _elapsed = ValueNotifier<Duration>(Duration.zero);
  Timer? _ticker;
  StreamSubscription<double>? _levels;

  // The preview step.
  SpeechVoice? _voice;
  final _name = TextEditingController();

  /// What the voice is saved as if no name is typed: its field's hint.
  String _defaultName = defaultVoiceName(const []);

  /// While Save is under way: what completes once it's done.
  Future<void>? _saving;
  bool _saveFailed = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    // Offline mode turning off lets the encoder be measured.
    final mode = OfflineModeScope.maybeOf(context);
    if (_opened) {
      _maybeMeasure();
      return;
    }
    _opened = true;
    _premium = PremiumScope.read(context);
    _expired = !_allowed;
    _onTrip = tripUnderWay(context);
    _access = Listenable.merge([
      _premium,
      NavigationScope.maybeOf(context)?.controller,
      GoScope.maybeOf(context)?.controller,
    ])..addListener(_accessChanged);
    _mode = mode;
    _settings = StoreScope.of(context).settings;
    final speech = SpeechScope.maybeOf(context);
    _voices = speech?.voices;
    _cloning = speech?.cloning;
    _recorder = speech?.recorder;
    unawaited(
      _open(
        context.getInheritedWidgetOfExactType<OfflineScope>()?.downloads ??
            Future.value(),
      ),
    );
  }

  void _accessChanged() {
    final trip = tripUnderWay(context);
    if (_expired || (trip == _onTrip && _allowed)) return;
    setState(() {
      _onTrip = trip;
      _expired = !_allowed;
    });
    if (_canRecord) return;
    if (_voice case final voice?) {
      _cloning?.stopPreview(voice);
      if (_expired && _saving == null) {
        _cloning?.discard(voice);
        _voice = null;
      }
    }
    _cancelled = true;
    if (_starting || _recording) {
      _ticker?.cancel();
      unawaited(_levels?.cancel());
      _levels = null;
      _recording = false;
      unawaited(_recorder?.cancel());
    }
  }

  @override
  void dispose() {
    _access.removeListener(_accessChanged);
    unawaited(_encoderWatch?.cancel());
    _ticker?.cancel();
    unawaited(_levels?.cancel());
    // What was recorded goes with the page.
    if (_starting || _recording) unawaited(_recorder?.cancel());
    final voice = _voice;
    final cloning = _cloning;
    if (voice != null && cloning != null) {
      // Not while it's being saved, which reads it.
      final saving = _saving;
      if (saving == null) {
        cloning.discard(voice);
      } else {
        unawaited(saving.whenComplete(() => cloning.discard(voice)));
      }
    }
    _level.dispose();
    _elapsed.dispose();
    _name.dispose();
    super.dispose();
  }

  bool get _offline => _mode?.value ?? false;

  /// Reads whether the encoder is there, and goes to its step or the record step.
  Future<void> _open(Future<OfflineDownloads?> opening) async {
    OfflineDownloads? downloads;
    SpeechFiles? files;
    try {
      downloads = await opening;
      files = await downloads?.speechFiles();
    } on Object catch (e) {
      debugPrint('speech: reading the data: $e');
    }
    await _mode?.current();
    if (!mounted) return;
    _downloads = downloads;
    if (files?.encoder != null) {
      setState(() => _step = _Step.record);
      return;
    }
    if (downloads == null) {
      setState(() {
        _step = _Step.encoder;
        _measure = _Measure.unavailable;
      });
      return;
    }
    // The step shows with its region's first word, so it doesn't change from a size to
    // a download already under way.
    _encoderWatch = downloads.watchSpeechEncoder().listen(
      _encoderChanged,
      onError: (Object e) {
        debugPrint('speech: watching the encoder: $e');
        if (mounted && _step == _Step.loading) {
          setState(() => _step = _Step.encoder);
          _maybeMeasure();
        }
      },
    );
  }

  void _encoderChanged(RegionProgress? region) {
    if (!mounted ||
        _expired ||
        (_step != _Step.loading && _step != _Step.encoder)) {
      return;
    }
    setState(() {
      if (region?.id != _encoderRegion?.id ||
          region?.state != RegionState.ready) {
        _encoderRead = null;
        _readFailed = false;
      }
      _encoderRegion = region;
      if (region != null) _encoderStarting = false;
      _step = _Step.encoder;
    });
    if (region?.state == RegionState.ready) unawaited(_readEncoder());
    _maybeMeasure();
  }

  /// Goes on to recording once the files have the encoder.
  Future<void> _readEncoder() async {
    final downloads = _downloads;
    if (_encoderRead != null || downloads == null) return;
    final read = _encoderRead = Object();
    if (_readFailed) setState(() => _readFailed = false);
    SpeechFiles? files;
    try {
      files = await downloads.speechFiles();
    } on Object catch (e) {
      debugPrint('speech: reading the data: $e');
    }
    if (!mounted || _encoderRead != read) return;
    _encoderRead = null;
    if (files?.encoder == null) {
      setState(() => _readFailed = true);
      return;
    }
    unawaited(_encoderWatch?.cancel());
    _encoderWatch = null;
    setState(() => _step = _Step.record);
  }

  /// Measures the encoder's download, if its step needs the size and hasn't got it:
  /// never in offline mode.
  void _maybeMeasure() {
    final downloads = _downloads;
    if (_step != _Step.encoder || downloads == null || _measure != null) return;
    if (_encoderRegion != null || _encoderStarting || _offline) return;
    _measure = _Measure.measuring;
    unawaited(() async {
      _Measure? measure;
      SpeechEncoderPlan? plan;
      try {
        plan = await speechEncoderToDownload(
          downloads,
          offline: () async => await _mode?.current() ?? false,
        );
        measure = plan == null ? _Measure.unavailable : _Measure.measured;
      } on Object catch (e) {
        debugPrint("speech: couldn't measure the encoder: $e");
        measure = _Measure.unavailable;
      }
      if (!mounted) return;
      // Nothing was asked if offline mode came on meanwhile: measured once it's off.
      if (plan == null && _offline) measure = null;
      setState(() {
        _measure = measure;
        _plan = plan;
      });
    }());
  }

  Future<void> _downloadEncoder(SpeechEncoderPlan plan) async {
    final downloads = _downloads;
    if (downloads == null) return;
    setState(() => _encoderStarting = true);
    try {
      await downloads.startSpeechEncoder(plan);
    } on Object catch (e) {
      debugPrint("speech: couldn't start the encoder's download: $e");
      if (!mounted) return;
      // Measured again: the plan may be stale.
      setState(() {
        _encoderStarting = false;
        _measure = null;
        _plan = null;
      });
      _maybeMeasure();
    }
  }

  _EncoderState get _encoderState {
    if (_readFailed) return _EncoderState.readFailed;
    if (_encoderRegion case final region?) {
      return switch (region.state) {
        RegionState.planned ||
        RegionState.downloading => _EncoderState.downloading,
        // Ready without the file read yet reads as finishing.
        RegionState.installing || RegionState.ready => _EncoderState.finishing,
        RegionState.failed => _EncoderState.failed,
        RegionState.deleting => _EncoderState.deleting,
      };
    }
    if (_encoderStarting) return _EncoderState.downloading;
    if (_offline) return _EncoderState.offline;
    return switch (_measure) {
      _Measure.measured => _EncoderState.measured,
      _Measure.unavailable => _EncoderState.unavailable,
      _Measure.measuring || null => _EncoderState.measuring,
    };
  }

  void _selectSource(_Source source) {
    if (_busy || _step != _Step.record || source == _source) return;
    setState(() {
      _source = source;
      _consented = false;
      _problem = null;
    });
  }

  Future<void> _pickFile() async {
    if (!_canStart || _source != _Source.file) return;
    setState(() {
      _picking = true;
      _cancelled = false;
      _problem = null;
    });
    VoiceRecording? clip;
    try {
      clip = await pickVoiceFile();
    } on Object {
      // Platform errors may contain a private file path.
      if (mounted && !_cancelled) _problem = _Problem.unreadableFile;
    }
    if (!mounted) return;
    setState(() => _picking = false);
    if (clip != null) _useRecording(clip);
  }

  /// Starts recording, asking for the microphone if need be.
  Future<void> _record() async {
    if (!_canStart || _source != _Source.microphone) return;
    final recorder = _recorder;
    if (recorder == null) {
      setState(() => _problem = _Problem.unavailable);
      return;
    }
    setState(() {
      _cancelled = false;
      _starting = true;
      _problem = null;
    });
    RecordStart outcome;
    try {
      outcome = await recorder.start();
    } on Object catch (e) {
      debugPrint('speech: recorder: $e');
      outcome = RecordStart.unavailable;
    }
    if (!mounted) return;
    if (_cancelled || !_canRecord) {
      setState(() => _starting = false);
      return;
    }
    if (outcome != RecordStart.started) {
      setState(() {
        _starting = false;
        _problem = switch (outcome) {
          RecordStart.denied => _Problem.denied,
          RecordStart.permanentlyDenied => _Problem.permanentlyDenied,
          RecordStart.busy => _Problem.busy,
          _ => _Problem.unavailable,
        };
      });
      return;
    }
    _level.value = 0;
    _elapsed.value = Duration.zero;
    _ticker = Timer.periodic(const Duration(seconds: 1), (timer) {
      final elapsed = Duration(seconds: timer.tick);
      _elapsed.value = elapsed < defaultMaxRecording
          ? elapsed
          : defaultMaxRecording;
    });
    // Done as the recording ends: by Stop, at its longest, or cut short.
    _levels = recorder.levels.listen(
      (level) => _level.value = level,
      onError: (Object e) => debugPrint('speech: recorder: $e'),
      onDone: () => unawaited(_finish()),
    );
    setState(() {
      _starting = false;
      _recording = true;
    });
  }

  /// Takes the recording, once it has ended or Stop was tapped, and makes it into a
  /// voice if it'll do.
  Future<void> _finish() async {
    final recorder = _recorder;
    if (!_recording || recorder == null) return;
    _ticker?.cancel();
    _ticker = null;
    unawaited(_levels?.cancel());
    _levels = null;
    setState(() {
      _recording = false;
      _stopping = true;
    });
    VoiceRecording? recording;
    try {
      recording = await recorder.stop();
    } on Object catch (e) {
      debugPrint('speech: recorder: $e');
    }
    if (!mounted) return;
    setState(() => _stopping = false);
    _useRecording(recording);
  }

  void _useRecording(VoiceRecording? recording) {
    if (_cancelled || !_canStart || ModalRoute.of(context)?.isCurrent != true) {
      return;
    }
    final problem = switch (recording) {
      null => _Problem.unavailable,
      VoiceRecording(interrupted: true) => _Problem.interrupted,
      VoiceRecording(:final duration) when duration < minimumVoiceRecording =>
        _Problem.tooShort,
      _ => null,
    };
    if (recording == null || problem != null) {
      setState(() => _problem = problem);
      return;
    }
    setState(() => _step = _Step.processing);
    unawaited(_clone(recording.samples, recording.sampleRate));
  }

  /// Makes [samples] into a voice, then shows its preview; or back to recording, saying
  /// why. The samples are let go of once it's done either way.
  Future<void> _clone(Float32List samples, int sampleRate) async {
    final cloning = _cloning;
    SpeechVoice? voice;
    Object? error;
    try {
      if (cloning == null) {
        throw StateError('no speech synthesis to clone with');
      }
      voice = await cloning.cloneVoice(samples, sampleRate);
    } on Object catch (e) {
      debugPrint("speech: couldn't make a voice: $e");
      error = e;
    }
    // Backed out of meanwhile: the voice is discarded.
    if (!mounted || _expired) {
      if (voice != null) cloning?.discard(voice);
      return;
    }
    if (voice == null) {
      setState(() {
        _step = _Step.record;
        _problem =
            error is SpeechError && error.kind == SpeechErrorKind.invalidAudio
            ? _Problem.invalidAudio
            : _Problem.failed;
      });
      return;
    }
    // Read before the step shows, so the hint doesn't change under the user.
    final name = defaultVoiceName(await _takenNames());
    if (!mounted || _expired) {
      cloning!.discard(voice);
      return;
    }
    _defaultName = name;
    _name.clear();
    setState(() {
      _voice = voice;
      _saveFailed = false;
      _step = _Step.preview;
    });
    // A trip started meanwhile: its announcements aren't cut off for it.
    _play();
  }

  Future<List<String>> _takenNames() async {
    try {
      final voices = await _voices?.list() ?? const <UserVoice>[];
      return [for (final voice in voices) voice.name];
    } on Object catch (e) {
      debugPrint('speech: listing your voices: $e');
      return const [];
    }
  }

  /// Says a new sample in the voice just made, at the stored speed and pitch
  /// as navigation would, unless a trip is under way.
  void _play() {
    final voice = _voice;
    final cloning = _cloning;
    if (voice == null ||
        cloning == null ||
        !_canRecord ||
        ModalRoute.of(context)?.isCurrent != true) {
      return;
    }
    unawaited(cloning.preview(nextNavigationVoiceSample(), voice));
  }

  void _recordAgain() {
    final voice = _voice;
    _voice = null;
    if (voice != null) _cloning?.discard(voice);
    setState(() {
      if (_source == _Source.file) _consented = false;
      _problem = null;
      _saveFailed = false;
      _step = _Step.record;
    });
  }

  /// Adds the voice by the name typed, or the default if none is, chooses it for
  /// navigation, and goes back to the navigation voice page, where it's ticked under My
  /// voices.
  Future<void> _save() async {
    if (_expired || !_allowed) return;
    final typed = _name.text.trim();
    final name = typed.isEmpty ? _defaultName : typed;
    final voice = _voice;
    final voices = _voices;
    if (voice == null || voices == null || _saving != null) return;
    final saving = Completer<void>();
    setState(() {
      _saving = saving.future;
      _saveFailed = false;
    });
    String? id;
    try {
      id = await voices.add(name, voice);
      if (_expired || !_allowed) {
        await voices.delete(id);
        return;
      }
      await _settings.set(navigationVoice, userVoice(id));
    } on Object catch (e) {
      debugPrint("speech: couldn't save the voice: $e");
    } finally {
      if (mounted && _expired) {
        _cloning?.discard(voice);
        _voice = null;
      }
      saving.complete();
    }
    if (!mounted) return;
    // Saved, even if it couldn't be chosen: saving again would make another.
    if (id != null) {
      // A route stays mounted while its Back animation runs.
      if (ModalRoute.of(context)?.isCurrent == true) {
        Navigator.of(context).pop();
      }
      return;
    }
    setState(() {
      _saving = null;
      _saveFailed = true;
    });
  }

  @override
  Widget build(BuildContext context) {
    final body = _expired
        ? const Center(child: Text('Premium is required to make a voice.'))
        : AnimatedSwitcher(
            duration: const Duration(milliseconds: 200),
            layoutBuilder: (current, previous) => Stack(
              fit: StackFit.expand,
              alignment: Alignment.topCenter,
              children: [...previous, ?current],
            ),
            child: KeyedSubtree(key: ValueKey(_step), child: _content(context)),
          );
    if (isCupertinoOf(context)) {
      return CupertinoPageScaffold(
        backgroundColor: Theme.of(context).colorScheme.surfaceContainerLow,
        navigationBar: const CupertinoNavigationBar(
          middle: Text('Clone a voice'),
        ),
        child: SafeArea(
          bottom: false,
          child: Material(type: MaterialType.transparency, child: body),
        ),
      );
    }
    return Scaffold(
      appBar: AppBar(title: const Text('Clone a voice')),
      body: body,
    );
  }

  Widget _content(BuildContext context) => switch (_step) {
    _Step.loading => const SizedBox.shrink(),
    _Step.encoder => _page(context, _encoderStep(context)),
    _Step.record => _page(context, _recordStep(context)),
    _Step.processing => _page(context, _processingStep(context)),
    _Step.preview => _page(context, _previewStep(context)),
  };

  /// A step's [children], from the top, scrolling if they don't fit; what appears at
  /// the end of one moves nothing above it.
  Widget _page(BuildContext context, List<Widget> children) => ListView(
    padding: EdgeInsets.fromLTRB(
      20,
      16,
      20,
      24 + MediaQuery.paddingOf(context).bottom,
    ),
    children: children,
  );

  TextStyle? _muted(BuildContext context) {
    final theme = Theme.of(context);
    return theme.textTheme.bodyMedium?.copyWith(
      color: theme.colorScheme.onSurfaceVariant,
    );
  }

  List<Widget> _encoderStep(BuildContext context) {
    final theme = Theme.of(context);
    final state = _encoderState;
    final region = _encoderRegion;
    final plan = _plan;
    final status = switch (state) {
      // Nothing until the size is known: no stand-in to change.
      _EncoderState.measuring => '',
      _EncoderState.measured => formatBytes(plan?.bytes ?? 0),
      _EncoderState.unavailable => 'Unavailable right now',
      _EncoderState.offline => 'Needs internet',
      _EncoderState.downloading =>
        region != null && region.bytesTotal > 0
            ? 'Downloading · ${formatBytes(region.bytesDone)} of '
                  '${formatBytes(region.bytesTotal)}'
            : 'Downloading…',
      _EncoderState.finishing => 'Finishing…',
      _EncoderState.readFailed => 'Could not read the downloaded files',
      _EncoderState.failed => 'Download failed',
      _EncoderState.deleting => 'Deleting…',
    };
    final failed =
        state == _EncoderState.failed || state == _EncoderState.readFailed;
    final busy = switch (state) {
      _EncoderState.downloading ||
      _EncoderState.finishing ||
      _EncoderState.deleting => true,
      _ => false,
    };
    final downloads = _downloads;
    final VoidCallback? onPressed = switch (state) {
      _EncoderState.measured when plan != null => () => unawaited(
        _downloadEncoder(plan),
      ),
      _EncoderState.readFailed => () => unawaited(_readEncoder()),
      _EncoderState.failed when region != null && downloads != null =>
        () => unawaited(downloads.retry(region.id)),
      _ => null,
    };
    return [
      Text(
        'Cloning a voice needs one more download.',
        style: theme.textTheme.bodyLarge,
      ),
      const SizedBox(height: 4),
      Text(
        status,
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
        style: failed
            ? theme.textTheme.bodyMedium?.copyWith(
                color: theme.colorScheme.error,
              )
            : _muted(context),
      ),
      const SizedBox(height: 16),
      AppButton(
        label: failed ? 'Retry' : 'Download',
        busy: busy,
        onPressed: onPressed,
      ),
    ];
  }

  List<Widget> _recordStep(BuildContext context) {
    final theme = Theme.of(context);
    final file = _source == _Source.file;
    final problem = _problem;
    return [
      AbsorbPointer(
        absorbing: _busy,
        child: AppSegmentedControl<_Source>(
          segments: const {
            _Source.microphone: Text('Microphone'),
            _Source.file: Text('Audio file'),
          },
          selected: _source,
          onChanged: _selectSource,
        ),
      ),
      const SizedBox(height: 16),
      if (file) ...[
        Text(
          'Only the first ${defaultMaxRecording.inSeconds} seconds are used.',
          style: theme.textTheme.titleLarge,
        ),
        const SizedBox(height: 8),
        Text(
          'Choose a clip that starts with at least ${minimumVoiceRecording.inSeconds} '
          'seconds of clear speech from one person. If you plan to share this '
          'voice, choose a clip the speaker is comfortable sharing.',
          style: _muted(context),
        ),
      ] else ...[
        Text('Read this aloud in your usual voice:', style: _muted(context)),
        const SizedBox(height: 8),
        Text(cloneVoicePassage, style: theme.textTheme.titleLarge),
      ],
      const SizedBox(height: 16),
      _ConsentBox(
        value: _consented,
        onChanged: _busy ? null : (on) => setState(() => _consented = on),
      ),
      const SizedBox(height: 16),
      if (file)
        AppButton(
          label: 'Choose audio file',
          busy: _picking,
          onPressed: _canStart ? () => unawaited(_pickFile()) : null,
        )
      else ...[
        _RecordingBar(
          level: _level,
          elapsed: _elapsed,
          visible: _recording || _stopping,
        ),
        const SizedBox(height: 16),
        AppButton(
          label: _recording || _stopping ? 'Stop' : 'Record',
          busy: _starting || _stopping,
          onPressed: _recording
              ? () => unawaited(_finish())
              : _canStart
              ? () => unawaited(_record())
              : null,
        ),
      ],
      if (_onTrip) ...[
        const SizedBox(height: 12),
        Text(
          file
              ? 'Importing is unavailable during a trip.'
              : 'Recording is unavailable during a trip.',
        ),
      ] else if (problem != null) ...[
        const SizedBox(height: 12),
        _ProblemNote(
          message: _message(problem),
          onOpenSettings: problem == _Problem.permanentlyDenied
              ? _openSettings
              : null,
        ),
      ],
    ];
  }

  String _message(_Problem problem) => switch (problem) {
    _Problem.unreadableFile =>
      "Couldn't read this audio file. Try another file.",
    _Problem.tooShort when _source == _Source.file =>
      'Choose an audio file at least ${minimumVoiceRecording.inSeconds} seconds long.',
    _Problem.invalidAudio when _source == _Source.file =>
      "Couldn't find clear speech in the first ${defaultMaxRecording.inSeconds} seconds. Try another clip.",
    _Problem.failed when _source == _Source.file =>
      "Couldn't make a voice from this file. Try again.",
    _Problem.denied => 'Cardinal needs the microphone to record your voice.',
    _Problem.permanentlyDenied => 'The microphone is turned off for Cardinal.',
    _Problem.busy =>
      "Can't record while a voice is speaking. Try again in a moment.",
    _Problem.unavailable => "The microphone isn't available right now.",
    _Problem.tooShort =>
      'That was too short. Record again, reading the whole passage.',
    _Problem.interrupted => 'Recording was interrupted. Record again.',
    _Problem.invalidAudio =>
      "Couldn't make a voice from that recording. Record again somewhere "
          'quiet.',
    _Problem.failed => 'Something went wrong making your voice. Record again.',
  };

  /// The app's page in the system's settings, where the microphone is allowed: as for
  /// your location.
  void _openSettings() {
    final location = context
        .getInheritedWidgetOfExactType<DirectionsScope>()
        ?.location;
    if (location != null) unawaited(location.openAppSettings());
  }

  List<Widget> _processingStep(BuildContext context) => [
    const SizedBox(height: 32),
    Center(
      child: isCupertinoOf(context)
          ? const CupertinoActivityIndicator()
          : const SizedBox.square(
              dimension: 24,
              child: CircularProgressIndicator(strokeWidth: 2.5),
            ),
    ),
    const SizedBox(height: 16),
    Text(
      'Making your voice…',
      textAlign: TextAlign.center,
      style: Theme.of(context).textTheme.bodyLarge,
    ),
  ];

  List<Widget> _previewStep(BuildContext context) {
    final theme = Theme.of(context);
    final saving = _saving != null;
    final formatters = [LengthLimitingTextInputFormatter(maxVoiceNameLength)];
    // Empty, with the name it's saved as otherwise for its hint. Material's field keeps
    // its label above, as Material fields have one; iOS's has the placeholder alone.
    final field = isCupertinoOf(context)
        ? CupertinoTextField(
            controller: _name,
            placeholder: _defaultName,
            enabled: !saving,
            textCapitalization: TextCapitalization.sentences,
            textInputAction: TextInputAction.done,
            inputFormatters: formatters,
            onSubmitted: (_) => unawaited(_save()),
          )
        : TextField(
            controller: _name,
            enabled: !saving,
            textCapitalization: TextCapitalization.sentences,
            textInputAction: TextInputAction.done,
            inputFormatters: formatters,
            decoration: InputDecoration(
              labelText: 'Name',
              hintText: _defaultName,
              floatingLabelBehavior: FloatingLabelBehavior.always,
            ),
            onSubmitted: (_) => unawaited(_save()),
          );
    return [
      AppButton(
        kind: AppButtonKind.tinted,
        label: 'Play again',
        onPressed: saving ? null : _play,
      ),
      const SizedBox(height: 16),
      field,
      const SizedBox(height: 8),
      Text(
        'Saving selects this voice for English guidance.',
        style: _muted(context),
      ),
      const SizedBox(height: 16),
      AppButton(
        label: 'Save',
        busy: saving,
        onPressed: saving ? null : () => unawaited(_save()),
      ),
      const SizedBox(height: 4),
      AppButton(
        kind: AppButtonKind.plain,
        label: _source == _Source.file ? 'Try another file' : 'Record again',
        onPressed: saving ? null : _recordAgain,
      ),
      if (_saveFailed) ...[
        const SizedBox(height: 12),
        Text(
          "Couldn't save your voice. Try again.",
          style: theme.textTheme.bodyMedium,
        ),
      ],
    ];
  }
}

/// The consent box: a checkbox on Android, iOS's selection circle on iOS, as the
/// Offline tab's transit feeds are chosen.
class _ConsentBox extends StatelessWidget {
  const _ConsentBox({required this.value, required this.onChanged});

  final bool value;

  /// Null disables it.
  final ValueChanged<bool>? onChanged;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final onChanged = this.onChanged;
    if (!isCupertinoOf(context)) {
      return CheckboxListTile(
        value: value,
        onChanged: onChanged == null ? null : (on) => onChanged(on ?? false),
        controlAffinity: ListTileControlAffinity.leading,
        contentPadding: EdgeInsets.zero,
        title: const Text(voiceConsent),
      );
    }
    return MergeSemantics(
      child: Semantics(
        checked: value,
        enabled: onChanged != null,
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: onChanged == null ? null : () => onChanged(!value),
          child: Padding(
            padding: const EdgeInsets.symmetric(vertical: 8),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Icon(
                  value
                      ? CupertinoIcons.checkmark_circle_fill
                      : CupertinoIcons.circle,
                  color: value ? colors.primary : colors.outline,
                ),
                const SizedBox(width: 12),
                const Expanded(child: Text(voiceConsent)),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// While recording: how loud the microphone is, and how long it has recorded. Its room
/// is kept when it's not shown, and neither changes its size as it moves.
class _RecordingBar extends StatelessWidget {
  const _RecordingBar({
    required this.level,
    required this.elapsed,
    required this.visible,
  });

  final ValueListenable<double> level;
  final ValueListenable<Duration> elapsed;
  final bool visible;

  @override
  Widget build(BuildContext context) => Visibility(
    visible: visible,
    maintainSize: true,
    maintainAnimation: true,
    maintainState: true,
    child: SizedBox(
      height: 24,
      child: Row(
        children: [
          Expanded(child: VoiceLevelMeter(level: level)),
          const SizedBox(width: 12),
          SizedBox(
            width: 44,
            child: ValueListenableBuilder(
              valueListenable: elapsed,
              builder: (context, elapsed, _) => Text(
                '${elapsed.inMinutes}:'
                '${(elapsed.inSeconds % 60).toString().padLeft(2, '0')}',
                maxLines: 1,
                textAlign: TextAlign.end,
                style: const TextStyle(
                  fontFeatures: [FontFeature.tabularFigures()],
                ),
              ),
            ),
          ),
        ],
      ),
    ),
  );
}

/// How loud the microphone is ([level], 0 to 1, as `VoiceRecorder.levels` gives it): a
/// bar filled from the start. It's repainted as the level changes, never laid out again.
class VoiceLevelMeter extends StatelessWidget {
  const VoiceLevelMeter({super.key, required this.level});

  final ValueListenable<double> level;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    return RepaintBoundary(
      child: SizedBox(
        height: 8,
        child: CustomPaint(
          painter: _MeterPainter(
            level,
            track: colors.surfaceContainerHighest,
            fill: colors.primary,
            direction: Directionality.of(context),
          ),
        ),
      ),
    );
  }
}

class _MeterPainter extends CustomPainter {
  _MeterPainter(
    this.level, {
    required this.track,
    required this.fill,
    required this.direction,
  }) : super(repaint: level);

  final ValueListenable<double> level;
  final Color track;
  final Color fill;
  final TextDirection direction;

  @override
  void paint(Canvas canvas, Size size) {
    final radius = Radius.circular(size.height / 2);
    canvas.drawRRect(
      RRect.fromRectAndRadius(Offset.zero & size, radius),
      Paint()..color = track,
    );
    final width = size.width * level.value.clamp(0.0, 1.0);
    if (width <= 0) return;
    final left = direction == TextDirection.rtl ? size.width - width : 0.0;
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromLTWH(left, 0, width, size.height),
        radius,
      ),
      Paint()..color = fill,
    );
  }

  @override
  bool shouldRepaint(_MeterPainter old) =>
      old.level != level ||
      old.track != track ||
      old.fill != fill ||
      old.direction != direction;
}

/// Why recording is back where it started, and Open settings where only the system's
/// settings can let the app have the microphone.
class _ProblemNote extends StatelessWidget {
  const _ProblemNote({required this.message, required this.onOpenSettings});

  final String message;
  final VoidCallback? onOpenSettings;

  @override
  Widget build(BuildContext context) {
    final onOpenSettings = this.onOpenSettings;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(message, style: Theme.of(context).textTheme.bodyMedium),
        if (onOpenSettings != null) ...[
          const SizedBox(height: 4),
          AppButton(
            kind: AppButtonKind.plain,
            label: 'Open settings',
            onPressed: onOpenSettings,
          ),
        ],
      ],
    );
  }
}
