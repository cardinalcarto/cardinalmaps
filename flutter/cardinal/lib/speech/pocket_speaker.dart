/// Navigation's voice from speech synthesis on the device (Pocket TTS), once its data is
/// downloaded, with the platform's voice speaking whatever it can't: [PocketSpeaker].
library;

import 'dart:async';
import 'dart:collection';
import 'dart:io';

import 'package:flutter/foundation.dart';

import '../map/iso_639.dart';
import '../navigation/speech.dart';
import '../offline/downloads/database.dart' show RegionState;
import '../offline/downloads/engine.dart';
import '../store/store.dart';
import 'enhanced_voices.dart';
import 'navigation_voice.dart';
import 'navigation_voice_samples.dart';
import 'pcm_player.dart';
import 'speech_engine.dart';

/// The model speech synthesis speaks each language in, by its ISO 639-3 code, as speech
/// releases name languages. Only English has one so far; a language a release adds a
/// model for is spoken once its model's name is here.
const speechModels = {'eng': englishSpeechModel};

/// How long [PocketSpeaker] waits for the next chunk of an utterance (or the first),
/// before giving up on it, and how long it waits for the player to start or stop.
///
/// On the dev phone the first audio comes 0.2 to 0.5 s after an utterance starts, and
/// the rest is made at least twice as fast as it plays at speed 1, a chunk of one or a
/// few 80 ms frames of the model's at a time, so the gap between chunks is a fraction of
/// a second. The speed and pitch don't change that gap: a frame takes as long to make
/// whatever length it's stretched to, and each still brings a chunk of its own. Three
/// seconds is six times the slowest first audio, room for a slower phone busy drawing
/// the map, so it's never reached by a working engine; and an announcement it gives up
/// on before any audio is said by the platform's voice no more than three seconds late,
/// some 40 m at 50 km/h, still ahead of the turn it's about.
///
/// It's the engine that's timed, not playback: at the fastest speed a slow phone makes
/// audio not much faster than it plays, and the player running dry plays silence until
/// more comes, which neither this nor anything else takes for the utterance's end.
const speechStallTimeout = Duration(seconds: 3);

/// How much longer than its audio an utterance's end may take to be heard, past which
/// [PocketSpeaker] stops the player and goes on: the output's latency (a Bluetooth
/// speaker's is a few tenths of a second), and the native player's own three seconds
/// before it gives up on a track that stopped moving. Its audio is what was written to
/// the player, at the speed it was spoken at, and it's timed from when the last of it was
/// written, so no more than all of it is left to play then, however often the player ran
/// dry before.
const speechFinishGrace = Duration(seconds: 5);

/// [PocketSpeaker]'s `userVoicePath` as the app keeps voices the user made
/// (`FileUserVoices`): `<folder>/<id>.safetensors`, where [folder] is the `voices` folder
/// in the app's support folder. Null if there's no such file, or [id] isn't a plain name
/// ([isUserVoiceId]).
Future<String?> userVoiceFile(String folder, String id) async {
  if (!isUserVoiceId(id)) return null;
  final path = '$folder/$id.safetensors';
  return await File(path).exists() ? path : null;
}

/// Whether [id] can be a user's voice's: a plain name, with no separators, nothing
/// hidden.
bool isUserVoiceId(String id) => _plainName.hasMatch(id);

final _plainName = RegExp(r'^[A-Za-z0-9][A-Za-z0-9._-]*$');

/// What plays the samples of Settings' navigation voice page: navigation's own speaker
/// ([PocketSpeaker]), so that a sample is heard as an announcement would be, through the
/// same engine, player and audio focus, and the engine is never opened twice.
abstract interface class VoiceSamples {
  /// Says [text] in [choice] (a value of [navigationVoice]) as an announcement in
  /// [language] (a BCP-47 tag) would be said in it, at the speed and pitch stored as it
  /// starts, at once, cutting off whatever is being said: the sample before it. Not
  /// during a trip, whose announcements it would cut off too.
  Future<void> sample(
    String text, {
    required String? choice,
    required String language,
  });
}

/// What makes a voice from a recording, for Settings' Clone a voice, and lets it be heard
/// before it's kept: navigation's own speaker ([PocketSpeaker]) again, so that cloning
/// and previews go through the same engine, player and audio focus, and the engine is
/// never opened twice.
abstract interface class VoiceCloning {
  /// A voice made from a recording, mono [samples] at [sampleRate] Hz, as
  /// `SpeechEngine.cloneVoice` makes it, in the engine announcements are spoken with:
  /// opened if it isn't, with the data's encoder attached if it isn't. Takes seconds,
  /// which an announcement due meanwhile waits for. Fails with a [SpeechError] (such as
  /// [SpeechErrorKind.invalidAudio] for a recording that can't be cloned), or a
  /// [StateError] without speech synthesis's data and its encoder. Give the voice to
  /// [discard] once it's no longer wanted, whether it was saved or not.
  Future<SpeechVoice> cloneVoice(Float32List samples, int sampleRate);

  /// Says [text] in [voice], one [cloneVoice] made, as [VoiceSamples.sample] says a
  /// sample: at the speed and pitch stored as it starts, at once, cutting off whatever is
  /// being said. Only ever in [voice]: if synthesis fails, nothing is said, as another
  /// voice would mislead. Not during a trip, whose announcements it would cut off too.
  Future<void> preview(String text, SpeechVoice voice);

  /// Cuts off a pending or playing preview without disposing of the voice.
  void stopPreview(SpeechVoice voice);

  /// Lets go of [voice], one [cloneVoice] made: its preview is cut off, whether it's
  /// being said or waiting, and nothing else is; and it's disposed of once no
  /// utterance is being made.
  void discard(SpeechVoice voice);
}

/// Received voices use the installed engine without needing a microphone or
/// encoder. Only a navigation sample can play before installation.
abstract interface class SharedVoiceSpeaker {
  Future<SpeechVoice> loadSharedVoice(String path);
  Future<void> previewSharedVoice(SpeechVoice voice, String sample);
  void discard(SpeechVoice voice);
}

/// [Speaker] that speaks navigation's announcements with speech synthesis on the device,
/// in the voice [navigationVoice] chooses, once its data is downloaded and in the trip's
/// language; and with the platform's voice (`platform`, a [PlatformSpeaker] on the
/// device) otherwise, exactly as it would alone.
///
/// Each [prepare] (a trip, or a new route in another language) decides again, from the
/// setting and the downloaded data:
///
/// - Platform: with no data (none, downloading or failed), data for another language
///   than the trip's, [systemVoice] chosen, or the engine or every voice failing to
///   load. Announcements go straight to the platform's voice.
/// - Getting ready: opening the engine (once, kept for the app's lifetime), loading the
///   voice and the player, off the announcement path: what's due meanwhile goes straight
///   to the platform's voice, rather than waiting the second or so this takes.
/// - Ready: announcements are queued here, and said one after another, each once the one
///   before has been heard. One that synthesis fails on before any of it was played
///   (the player doesn't start, an error, nothing said, or no audio for
///   [speechStallTimeout]) is said by the platform's voice instead, and waited for; one
///   that fails part way isn't said again, as half an announcement twice is worse than
///   once.
///
/// A change of the setting gets ready again at once, for the announcements after it. The
/// data going (deleted, or replaced by another download) closes the engine, once the
/// utterance under way is made, and the platform's voice speaks from then on, until the
/// next [prepare] finds data again.
///
/// Every utterance synthesis makes, an announcement, a sample or a preview, is spoken at
/// the speed and pitch stored as it starts ([navigationVoiceSpeed],
/// [navigationVoicePitch]): a change is heard from the next one without getting ready
/// again, as they're the utterance's and not the voice's. The platform's voice speaks at
/// its own rate and pitch, whatever they are.
///
/// A user's voice is spoken in only while premium allows it ([canUseUserVoices]);
/// otherwise [defaultBuiltinVoice] speaks in its place, and the setting and the voice's
/// file are left alone, so the voice comes back with premium. Premium coming or going
/// after a [prepare] ([userVoicesAllowance]) gets ready again, as a changed setting does.
///
/// Audio focus is held around a batch of announcements as [PlatformSpeaker] holds it
/// ([SpeechFocusBatch]), through a share of the device's focus ([defaultSpeechFocus]),
/// as the platform's voice holds its own: so one the platform's voice says in the middle
/// of a batch doesn't give focus back under the rest.
///
/// It also says Settings' samples of voices ([sample]), between trips, the same way; and
/// makes voices from recordings for Clone a voice ([cloneVoice]) with the same engine,
/// and says their previews ([preview]) as it says samples.
class PocketSpeaker
    implements Speaker, VoiceSamples, VoiceCloning, SharedVoiceSpeaker {
  PocketSpeaker({
    required this._platform,
    required this._downloads,
    required this._settings,
    required this._userVoicePath,
    required this._canUseUserVoices,
    Listenable? userVoicesAllowance,
    PcmPlayer? player,
    OpenSpeechEngine? open,
    this._earcon = loadReroutingEarcon,
    SpeechFocus? focus,
    this.focusTimeout = speechFocusTimeout,
    this.stallTimeout = speechStallTimeout,
  }) : _player = player ?? PlatformPcmPlayer(),
       _open = open ?? RustSpeechEngine.open,
       _focus = focus ?? defaultSpeechFocus() {
    _allowed = _canUseUserVoices();
    userVoicesAllowance?.addListener(_allowanceChanged);
  }

  /// The platform's voice: for whatever synthesis doesn't say.
  final FallbackSpeaker _platform;

  /// Offline downloads, once opened (null in a build without them): speech synthesis's
  /// data.
  final Future<OfflineDownloads?> _downloads;

  final SettingsStore _settings;

  late final enhancedVoices = EnhancedVoices(_settings, _checkEnhanced, () {
    if (_engine?.enhanced ?? false) _dataGone('returning to standard voices');
  });

  Future<bool> _checkEnhanced(
    OfflineDownloads downloads,
    SpeechFiles files,
    bool Function() cancelled,
  ) async {
    await stop();
    if (cancelled() || _busy != 0) throw StateError('speaker busy');
    // Drop the standard engine before opening the larger one. Keep the tested
    // engine and voice warm on success, retire them on any other outcome.
    final previous = _engine;
    _dataGone('checking enhanced voices');
    if (previous != null) {
      // Retirement awaits these same handles. Even a pending sample must
      // finish opening and release its weights before we allocate the next set.
      await previous.opened.timeout(stallTimeout);
      if (previous.voice case final voice?) await voice.timeout(stallTimeout);
      if (cancelled()) throw StateError('check interrupted');
    }
    final engine = await _openEngine(
      downloads,
      files,
      enhancedEnglishSpeechModel,
    );
    void ensureCurrent() {
      if (cancelled() || !identical(_engine, engine)) {
        throw StateError('check interrupted');
      }
    }

    ensureCurrent();
    final path =
        files.voices
            .where((p) => builtinVoiceName(p) == defaultBuiltinVoice)
            .firstOrNull ??
        files.voices.first;
    final voice = await _loadVoice(engine, path);
    ensureCurrent();
    return checkVoiceSpeed(
      await engine.opened,
      voice,
      stallTimeout: stallTimeout,
      cancelled: () => cancelled() || !identical(_engine, engine),
    );
  }

  /// Where the user's voice of an ID is, or null if it's gone.
  final Future<String?> Function(String id) _userVoicePath;

  /// Whether premium allows the user's voices to be spoken in now; the app's
  /// entitlement, in `main.dart`.
  final bool Function() _canUseUserVoices;

  /// What [_canUseUserVoices] answered last, to tell when it changes.
  late bool _allowed;

  final PcmPlayer _player;
  final OpenSpeechEngine _open;
  final Future<(int, Float32List)> Function() _earcon;
  (int, Float32List)? _rerouting;
  final SpeechFocus? _focus;

  /// How long focus is held with no word of progress: [speechFocusTimeout].
  final Duration focusTimeout;

  /// [speechStallTimeout].
  final Duration stallTimeout;

  /// The trip's language, as last prepared: the setting's changes get ready for it.
  String? _language;

  /// Counts getting ready: one under way is moot once another starts, or the data goes.
  int _generation = 0;

  /// What announcements are said in, once ready; null while the platform's voice says
  /// them.
  _Ready? _ready;

  /// The engine opened, for the data it was opened from.
  _Engine? _engine;

  /// Speech's region, followed while an engine is open: only then does its going matter,
  /// and the query behind it runs again at each change of any download's files.
  StreamSubscription<RegionProgress?>? _watch;

  /// The speech region last seen, by ID and state.
  (int?, RegionState?)? _seen;

  final _queue = Queue<_Announcement>();

  /// The announcement being said.
  _Announcement? _current;

  /// Whether announcements are being said from [_queue].
  bool _working = false;

  /// Counts [stop]s: an announcement from before the last is cut off.
  int _stops = 0;

  /// From the tap through the end of playback, including while opening the model.
  _Sample? _sample;

  /// Announcements queued and not yet heard, and the focus held for them.
  late final _batch = SpeechFocusBatch(
    _focus,
    timeout: focusTimeout,
    onTimeout: (queued) {
      debugPrint(
        'speech: no progress in $focusTimeout, letting go of focus with '
        '$queued queued',
      );
      for (final a in [?_current, ..._queue]) {
        a.counted = false;
      }
    },
  );

  /// How many utterances are being made and voices cloned: an engine or voice let go of
  /// meanwhile is disposed of once none is ([_retired]).
  int _busy = 0;
  final _retired = <Future<void> Function()>[];

  /// The engine each voice [cloneVoice] made was made in, for its previews, until it's
  /// [discard]ed.
  final _clonedIn = Expando<SpeechEngine>('cloned in');
  SpeechVoice? _previewing;

  @override
  Future<void> prepare(String language) async {
    if (enhancedVoices.busy) await enhancedVoices.interrupt();
    // A trip can start while Settings is still loading or playing a sample.
    if (_sample != null) unawaited(stop());
    if (_previewing case final voice?) stopPreview(voice);
    _language = language;
    _watchSetting();
    await Future.wait([_platformPrepare(language), _getReady(language)]);
  }

  Future<void> _platformPrepare(String language) async {
    try {
      await _platform.prepare(language);
    } on Object catch (e) {
      debugPrint('speech: platform voice: $e');
    }
  }

  /// Decides whether synthesis speaks [language], and gets it ready if so; until it's
  /// ready, the platform's voice speaks.
  Future<void> _getReady(String language) async {
    if (enhancedVoices.state == VoiceSetup.checking) return;
    final generation = ++_generation;
    _ready = null;
    bool wanted() => generation == _generation;
    try {
      final choice = await _settings.get(navigationVoice);
      if (!wanted()) return;
      final ready = await _resolve(language, choice, wanted);
      if (ready == null || !wanted()) return;
      _ready = ready;
      debugPrint(
        'speech: ready to speak $language in ${choice ?? 'the default'}',
      );
    } on Object catch (e) {
      debugPrint(
        "speech: couldn't get ready; the platform voice speaks: ${_describe(e)}",
      );
    }
  }

  /// What synthesis says [language] in when [choice] (a value of [navigationVoice]) is
  /// chosen: its engine and the voice loaded in it, opening the one and loading the other
  /// if they aren't; null for the platform's voice. Stops, with null, as soon as [wanted]
  /// says it no longer is. Throws if the engine won't open, or no voice will load.
  Future<_Ready?> _resolve(
    String language,
    String? choice,
    bool Function() wanted,
  ) async {
    final code = _languageCode(language);
    final model = speechModels[code];
    if (model == null) {
      debugPrint('speech: no model for $language; the platform voice speaks');
      return null;
    }
    final downloads = await _downloads;
    if (!wanted() || downloads == null) return null;
    if (choice == systemVoice) {
      debugPrint('speech: the system voice is chosen');
      return null;
    }
    final files = await downloads.speechFiles();
    if (!wanted()) return null;
    if (files == null || files.language != code) {
      debugPrint(
        'speech: no data for $language (${files?.language ?? 'none ready'}); '
        'the platform voice speaks',
      );
      return null;
    }
    final paths = await _voicePaths(choice, files);
    if (!wanted() || paths == null) return null;
    final engine = await _engineFor(downloads, files, model);
    final opened = await engine.opened;
    if (!wanted()) return null;
    final voice = await _loadChosen(engine, paths, choice, wanted);
    if (!wanted()) return null;
    await _player.prepare();
    if (!wanted()) return null;
    return (engine: opened, voice: voice);
  }

  Future<_Engine> _engineFor(
    OfflineDownloads downloads,
    SpeechFiles files,
    String model,
  ) async {
    if (files.enhanced != null &&
        await _guard(enhancedVoices.useEnhanced(files), false)) {
      try {
        return await _openEngine(downloads, files, enhancedEnglishSpeechModel);
      } on Object catch (e) {
        debugPrint('speech: enhanced voices unavailable: $e');
        await _guard(enhancedVoices.failedToOpen(), null);
      }
    }
    return _openEngine(downloads, files, model);
  }

  /// The engine for [files], opened if it isn't: the one open is let go of if it's for
  /// others. One that fails to open is tried again at the next [prepare].
  Future<_Engine> _openEngine(
    OfflineDownloads downloads,
    SpeechFiles files,
    String model,
  ) async {
    final enhanced = model == enhancedEnglishSpeechModel;
    final pair = enhanced ? files.enhanced! : null;
    final key = _filesKey(files, enhanced);
    var engine = _engine;
    if (engine == null || engine.files != key) {
      if (engine != null) {
        _ready = null;
        _retire(engine);
      }
      // Its first word is the data as it is now: if it went since [files] were read,
      // the engine is closed as it opens.
      _watchData(downloads);
      engine = _engine = _Engine(
        key,
        enhanced,
        Future.sync(
          () => _open(
            model: model,
            weights: pair?.model ?? files.model,
            tokenizer: pair?.tokenizer ?? files.tokenizer,
          ),
        ),
      );
    }
    try {
      await engine.opened;
    } on Object {
      if (identical(_engine, engine)) {
        _engine = null;
        _unwatchData();
      }
      rethrow;
    }
    return engine;
  }

  /// The file of the voice [choice] says (a value of [navigationVoice]), and the default
  /// voice's: the default one in its place if it's unset, its file is missing, or it's a
  /// user's voice premium doesn't allow now. Null, for the platform's voice, if the
  /// default one is missing too.
  Future<({String path, String? fallback})?> _voicePaths(
    String? choice,
    SpeechFiles files,
  ) async {
    final builtins = {
      for (final path in files.voices) builtinVoiceName(path): path,
    };
    final fallback = builtins[defaultBuiltinVoice];
    String? path;
    var why = 'no voice $choice';
    if (builtinVoiceOf(choice) case final name?) {
      path = builtins[name];
    } else if (userVoiceOf(choice) case final id?) {
      _allowed = _canUseUserVoices();
      if (_allowed) {
        try {
          path = await _userVoicePath(id);
        } on Object catch (e) {
          debugPrint('speech: finding $choice: $e');
        }
      } else {
        // Kept, with its file, for when premium is back.
        why = '$choice needs premium';
      }
    }
    if (path == null && choice != null) {
      debugPrint('speech: $why; speaking in $defaultBuiltinVoice');
    }
    path ??= fallback;
    if (path == null) {
      debugPrint(
        'speech: no voice $defaultBuiltinVoice in the data; the platform voice '
        'speaks',
      );
      return null;
    }
    return (path: path, fallback: fallback);
  }

  /// The voice at [paths]' path loaded in [engine], or the default one if it won't load.
  Future<SpeechVoice> _loadChosen(
    _Engine engine,
    ({String path, String? fallback}) paths,
    String? choice,
    bool Function() wanted,
  ) async {
    try {
      return await _loadVoice(engine, paths.path);
    } on Object catch (e) {
      final fallback = paths.fallback;
      // Loading the default would retire the newer selection's voice.
      if (!wanted() || fallback == null || paths.path == fallback) rethrow;
      debugPrint(
        "speech: couldn't load $choice (${_describe(e)}); speaking in "
        '$defaultBuiltinVoice',
      );
      return _loadVoice(engine, fallback);
    }
  }

  /// The voice at [path] in [engine], loaded unless it's the one loaded last. The one
  /// before is let go of.
  Future<SpeechVoice> _loadVoice(_Engine engine, String path) async {
    var loading = engine.voice;
    if (loading == null || engine.voicePath != path) {
      if (loading != null) _retireVoice(loading);
      engine.voicePath = path;
      loading = engine.voice = engine.opened.then((e) => e.loadVoice(path));
    }
    try {
      return await loading;
    } on Object {
      if (identical(engine.voice, loading)) {
        engine.voice = null;
        engine.voicePath = null;
      }
      rethrow;
    }
  }

  /// Follows the setting, getting ready again as it changes, for the trip's language.
  void _watchSetting() {
    if (_language == null || _watchingSetting) return;
    _watchingSetting = true;
    _settings.watch(navigationVoice).skip(1).listen((choice) {
      final language = _language;
      if (language == null) return;
      debugPrint('speech: the voice is now ${choice ?? 'the default'}');
      unawaited(_getReady(language));
    }, onError: (Object e) => debugPrint('speech: setting: $e'));
  }

  bool _watchingSetting = false;

  /// Premium may have come or gone: with a user's voice chosen, gets ready again for the
  /// trip's language, as a changed setting does, so the voice is spoken in (or the
  /// default one is) from the next announcement.
  void _allowanceChanged() {
    final allowed = _canUseUserVoices();
    if (allowed == _allowed) return;
    _allowed = allowed;
    if (!allowed) {
      if (_sample == _Sample.user) unawaited(stop());
      if (_previewing case final voice?) stopPreview(voice);
    }
    final language = _language;
    if (language == null) return;
    unawaited(() async {
      try {
        final choice = await _settings.get(navigationVoice);
        if (userVoiceOf(choice) == null || language != _language) return;
        debugPrint(
          'speech: premium ${allowed ? 'allows' : 'no longer allows'} $choice',
        );
        await _getReady(language);
      } on Object catch (e) {
        debugPrint('speech: setting: $e');
      }
    }());
  }

  /// Follows speech's region, unless it's followed: the engine is closed if its data
  /// goes, or is replaced.
  void _watchData(OfflineDownloads downloads) {
    if (_watch != null) return;
    _seen = null;
    _watch = downloads.watchSpeech().listen((region) {
      final seen = (region?.id, region?.state);
      if (seen == _seen) return;
      _seen = seen;
      if (region?.state == RegionState.ready) {
        unawaited(_checkData(downloads));
      } else {
        _dataGone('the data is ${region?.state.name ?? 'gone'}');
      }
    }, onError: (Object e) => debugPrint('speech: watching the data: $e'));
  }

  void _unwatchData() {
    unawaited(_watch?.cancel());
    _watch = null;
  }

  /// Closes the engine if it isn't for the data ready now.
  Future<void> _checkData(OfflineDownloads downloads) async {
    final engine = _engine;
    if (engine == null) return;
    try {
      final files = await downloads.speechFiles();
      if (!identical(_engine, engine)) return;
      if (files == null || _filesKey(files, engine.enhanced) != engine.files) {
        _dataGone('the data changed');
      }
    } on Object catch (e) {
      debugPrint('speech: checking the data: $e');
    }
  }

  /// Back to the platform's voice, with the engine let go of, until a [prepare] finds
  /// data again.
  void _dataGone(String reason) {
    _generation++;
    _ready = null;
    final engine = _engine;
    _engine = null;
    _unwatchData();
    if (engine == null) return;
    debugPrint(
      'speech: $reason; closing the engine, the platform voice speaks',
    );
    _retire(engine);
  }

  @override
  Future<void> speak(String text) async {
    // Nothing ready and nothing waiting: said as the platform's voice alone would say it.
    if (_ready == null && !_working) {
      return _speakOnPlatform(text);
    }
    _queue.add(_Announcement(text, _stops));
    _batch.add();
    unawaited(_work());
  }

  /// Wait for the last instruction, including any system voice fallback,
  /// before a background trip lets go of the engine playing it.
  Future<void> get idle async {
    await _batch.idle;
    await _platformIdle();
  }

  @override
  void playRerouting() {
    _queue.add(_Announcement.rerouting(_stops));
    _batch.add();
    unawaited(_work());
  }

  /// Says [text] as an announcement in [choice] would be said, for [language]: with the
  /// trip's engine, voice cache, player and focus, the engine opened (and kept) if it
  /// isn't, the voice loaded if it isn't, or by the platform's voice where synthesis
  /// wouldn't speak. Whatever is being said is stopped first, and a later sample, or
  /// [stop], cuts this one off, even while its voice is still loading.
  ///
  /// The voice chosen for announcements ([_ready]) is left alone: a [prepare], or the
  /// setting changing, decides that, as ever.
  @override
  Future<void> sample(
    String text, {
    required String? choice,
    required String language,
  }) async {
    if (enhancedVoices.state == VoiceSetup.checking) return;
    // Counted at once, so that a sample asked for meanwhile cuts this one off.
    final stopping = stop();
    _sample = userVoiceOf(choice) == null ? _Sample.standard : _Sample.user;
    final stops = _stops;
    bool wanted() => stops == _stops;
    await stopping;
    if (!wanted()) return;
    await _platformPrepare(language);
    if (!wanted()) return;
    _Ready? ready;
    try {
      ready = await _resolve(language, choice, wanted);
    } on Object catch (e) {
      debugPrint(
        "speech: couldn't get the sample's voice ready; the platform voice "
        'says it: ${_describe(e)}',
      );
    }
    if (!wanted()) return;
    _queue.add(_Announcement(text, stops, sample: (voice: ready)));
    _batch.add();
    unawaited(_work());
  }

  /// Clones with the engine samples and announcements use, from the data ready now.
  @override
  Future<SpeechVoice> cloneVoice(Float32List samples, int sampleRate) async {
    if (enhancedVoices.busy) await enhancedVoices.interrupt();
    final downloads = await _downloads;
    final files = await downloads?.speechFiles();
    final encoder = files?.encoder;
    final model = speechModels[files?.language];
    if (downloads == null ||
        files == null ||
        encoder == null ||
        model == null) {
      throw StateError('no speech data with an encoder to clone voices with');
    }
    final engine = await _engineFor(downloads, files, model);
    final opened = await engine.opened;
    // Kept from being disposed of while it clones, as while it speaks.
    _busy++;
    try {
      // Attached once for the engine; one that failed is tried again next time.
      final attaching = engine.encoder ??= opened.attachEncoder(encoder);
      try {
        await attaching;
      } on Object {
        if (identical(engine.encoder, attaching)) engine.encoder = null;
        rethrow;
      }
      final voice = await opened.cloneVoice(samples, sampleRate);
      _clonedIn[voice] = opened;
      return voice;
    } finally {
      _busy--;
      if (_busy == 0) _disposeRetired();
    }
  }

  @override
  Future<SpeechVoice> loadSharedVoice(String path) async {
    final downloads = await _downloads;
    final files = await downloads?.speechFiles();
    if (downloads == null ||
        files == null ||
        files.language != 'eng' ||
        enhancedVoices.busy) {
      throw StateError('English speech unavailable');
    }
    final engine = await _engineFor(downloads, files, englishSpeechModel);
    final opened = await engine.opened;
    _busy++;
    try {
      final voice = await opened.loadVoice(path);
      _clonedIn[voice] = opened;
      return voice;
    } finally {
      _busy--;
      if (_busy == 0) _disposeRetired();
    }
  }

  @override
  Future<void> previewSharedVoice(SpeechVoice voice, String sample) {
    if (!navigationVoiceSamples.contains(sample)) {
      throw ArgumentError('Expected a navigation sample');
    }
    return _preview(sample, voice);
  }

  @override
  Future<void> preview(String text, SpeechVoice voice) async {
    if (_canUseUserVoices()) await _preview(text, voice);
  }

  Future<void> _preview(String text, SpeechVoice voice) async {
    final engine = _clonedIn[voice];
    if (engine == null) return;
    // Counted at once, as a sample is.
    final stopping = stop();
    final stops = _stops;
    _previewing = voice;
    bool wanted() => stops == _stops && identical(_previewing, voice);
    await stopping;
    if (!wanted()) return;
    // As for a sample: a preview may be the first utterance since launch, which the
    // player is set up for first.
    await _player.prepare();
    // Discarded meanwhile, or cut off by a later sample, preview or stop.
    if (!wanted()) return;
    _queue.add(
      _Announcement(
        text,
        stops,
        sample: (voice: (engine: engine, voice: voice)),
        preview: voice,
      ),
    );
    _batch.add();
    unawaited(_work());
  }

  @override
  void stopPreview(SpeechVoice voice) {
    if (!identical(_previewing, voice)) return;
    _previewing = null;
    for (final a in [..._queue]) {
      if (!identical(a.preview, voice)) continue;
      _queue.remove(a);
      if (a.counted) {
        a.counted = false;
        _batch.done();
      }
    }
    final current = _current;
    if (current != null && identical(current.preview, voice)) {
      current.dropped = true;
      current.cut?.call();
      unawaited(_guard(_player.stop(), null));
    }
  }

  @override
  void discard(SpeechVoice voice) {
    _clonedIn[voice] = null;
    stopPreview(voice);
    _later(() async => voice.dispose());
  }

  /// Says what's queued, one after another.
  Future<void> _work() async {
    if (_working) return;
    _working = true;
    try {
      while (_queue.isNotEmpty) {
        final a = _current = _queue.removeFirst();
        try {
          await _say(a);
        } on Object catch (e, s) {
          // A mistake here; the announcement is still said, unless some of it was.
          debugPrint('speech: $e\n$s');
          if (a.text != null &&
              a.written == 0 &&
              !_stale(a) &&
              a.preview == null) {
            await _platformSays(a);
          }
        }
        if (a.sample != null && a.stop == _stops) {
          _sample = null;
          _previewing = null;
        }
        _current = null;
        if (a.counted) _batch.done();
      }
    } finally {
      _working = false;
    }
  }

  bool _stale(_Announcement a) => a.stop != _stops || a.dropped;

  Future<void> _say(_Announcement a) async {
    // Never over the platform's voice, saying what came before.
    await _platformIdle();
    if (_stale(a)) return;
    if (a.text == null) return _playRerouting(a);
    // A sample is said in its own voice; an announcement in the trip's.
    final voice = a.sample;
    if ((voice == null ? _ready : voice.voice) case final ready?) {
      final fallBack = await _synthesize(a, ready);
      if (!fallBack || _stale(a)) return;
    }
    // A preview is of the voice just made: in the platform's, it would mislead.
    if (a.preview != null) return;
    await _platformSays(a);
  }

  Future<void> _playRerouting(_Announcement a) async {
    // With the system voice this may be the first use of the PCM player.
    _rerouting ??= await _earcon().timeout(stallTimeout);
    final (rate, samples) = _rerouting!;
    if (_stale(a)) return;
    await _guard(_player.prepare(), null);
    if (_stale(a)) return;
    final started = await _guard(_player.start(rate), false);
    if (_stale(a)) return;
    if (!started) {
      await _guard(_player.stop(), null);
      return;
    }
    a.written = samples.length;
    _write(samples);
    await _finish(a, rate);
  }

  /// Says [a] with synthesis; whether the platform's voice should say it instead, as
  /// none of it was played.
  Future<bool> _synthesize(_Announcement a, _Ready ready) async {
    _busy++;
    final Object how;
    try {
      _batch.wait();
      final delivery = await _guard<_Delivery>(_delivery(), (
        speed: defaultVoiceSpeed,
        pitch: defaultVoicePitch,
      ));
      if (_stale(a)) return false;
      final started = await _guard(
        _player.start(ready.engine.sampleRate),
        false,
      );
      if (_stale(a)) return false;
      if (!started) {
        debugPrint(
          "speech: the player didn't start; the platform voice speaks",
        );
        await _guard(_player.stop(), null);
        return true;
      }
      how = await _utterance(a, ready, delivery);
    } finally {
      _busy--;
      if (_busy == 0) _disposeRetired();
    }
    // A stop has stopped the player.
    if (how == _Ended.cut || _stale(a)) return false;
    final what = switch (how) {
      _Ended.spoken => 'nothing said',
      _Ended.stalled => 'no audio for $stallTimeout',
      _ => _describe(how),
    };
    if (a.written == 0) {
      debugPrint('speech: $what; the platform voice speaks');
      await _guard(_player.stop(), null);
      return true;
    }
    if (how != _Ended.spoken) {
      // What was made is played; the rest isn't said again.
      debugPrint('speech: $what, part way; not said again');
    }
    await _finish(a, ready.engine.sampleRate);
    return false;
  }

  Future<void> _finish(_Announcement a, int rate) async {
    _batch.wait();
    final audio = Duration(
      microseconds: a.written * Duration.microsecondsPerSecond ~/ rate,
    );
    try {
      await _player.finish().timeout(
        audio + speechFinishGrace,
        onTimeout: () {
          debugPrint('speech: the player never finished; stopping it');
          unawaited(_guard(_player.stop(), null));
          return false;
        },
      );
    } on Object catch (e) {
      debugPrint('speech: player: $e');
    }
  }

  /// Read both settings under one stall deadline so a slow store can't block
  /// the announcement queue indefinitely.
  Future<_Delivery> _delivery() async {
    final (speed, pitch) = await (
      _settings.get(navigationVoiceSpeed),
      _settings.get(navigationVoicePitch),
    ).wait;
    return (speed: speed, pitch: pitch);
  }

  /// Plays what the engine makes of [a] at [delivery], until it ends: how it did
  /// ([_Ended], or the error it failed with).
  Future<Object> _utterance(
    _Announcement a,
    _Ready ready,
    _Delivery delivery,
  ) async {
    final ended = Completer<Object>();
    void end(Object how) {
      if (!ended.isCompleted) ended.complete(how);
    }

    Timer? stall;
    void wait() {
      stall?.cancel();
      stall = Timer(stallTimeout, () => end(_Ended.stalled));
    }

    // iOS plays the first write immediately. At 2x and -6 semitones it can
    // contain only 11 ms, with the next chunk 40 ms away. Start with one
    // decoder frame's duration in hand. Android's AudioTrack buffers itself.
    final startup = defaultTargetPlatform == TargetPlatform.iOS
        ? ready.engine.sampleRate * 80 ~/ 1000
        : 0;
    final pending = <Float32List>[];
    var held = 0;
    void flush() {
      final first = Float32List(held);
      var offset = 0;
      for (final piece in pending) {
        first.setRange(offset, offset + piece.length, piece);
        offset += piece.length;
      }
      pending.clear();
      a.written += held;
      _write(first);
    }

    StreamSubscription<Float32List>? chunks;
    try {
      chunks = ready.engine
          .speak(
            ready.voice,
            a.text!,
            speed: delivery.speed,
            pitch: delivery.pitch,
          )
          .listen(
            (chunk) {
              if (ended.isCompleted) return;
              wait();
              if (chunk.isEmpty) return;
              if (a.written == 0 &&
                  (pending.isNotEmpty || chunk.length < startup)) {
                pending.add(chunk);
                held += chunk.length;
                if (held >= startup) flush();
                return;
              }
              a.written += chunk.length;
              _write(chunk);
            },
            onError: (Object e) => end(e),
            onDone: () => end(_Ended.spoken),
            cancelOnError: true,
          );
      wait();
    } on Object catch (e) {
      end(e);
    }
    a.cut = () {
      end(_Ended.cut);
      unawaited(chunks?.cancel());
    };
    final how = await ended.future;
    stall?.cancel();
    a.cut = null;
    // Stops synthesis at its next frame, unless it's over.
    unawaited(chunks?.cancel());
    // A short utterance can end below the threshold. On cancellation discard
    // it, and on failure leave the announcement to the platform voice.
    if (how == _Ended.spoken && !_stale(a) && pending.isNotEmpty) flush();
    return how;
  }

  void _write(Float32List chunk) {
    try {
      unawaited(
        _player
            .write(chunk)
            .then<void>(
              (_) {},
              onError: (Object e) => debugPrint('speech: player: $e'),
            ),
      );
    } on Object catch (e) {
      debugPrint('speech: player: $e');
    }
  }

  /// [a] in the platform's voice, once it has been said.
  Future<void> _platformSays(_Announcement a) {
    // The platform counts this synchronously. Its method call can hang even
    // after stop or a timeout has released the batch.
    unawaited(_speakOnPlatform(a.text!));
    return _platformIdle();
  }

  Future<void> _speakOnPlatform(String text) async {
    try {
      await _platform.speak(text);
    } on Object catch (e) {
      debugPrint('speech: platform voice: $e');
    }
  }

  /// Once the platform's voice has said all it was given; no longer than
  /// [focusTimeout], past which word of it was lost, as [PlatformSpeaker] would take it.
  Future<void> _platformIdle() async {
    try {
      await _platform.idle.timeout(focusTimeout);
    } on Object catch (e) {
      debugPrint('speech: waiting for the platform voice: $e');
    }
  }

  @override
  Future<void> stop() async {
    _stops++;
    _sample = null;
    _previewing = null;
    final current = _current;
    _queue.clear();
    current?.counted = false;
    _batch.clear();
    current?.cut?.call();
    try {
      await Future.wait([
        if (current != null) _guard(_player.stop(), null),
        _platformStop(),
      ]);
    } finally {
      // Keep focus for an earcon queued immediately after stopping speech.
      if (_batch.queued == 0) _batch.letGo();
    }
  }

  Future<void> _platformStop() async {
    try {
      await _platform.stop();
    } on Object catch (e) {
      debugPrint('speech: platform voice: $e');
    }
  }

  /// [call]'s answer, or [otherwise] if it fails or takes longer than [stallTimeout]:
  /// for settings and player calls that normally answer at once.
  Future<T> _guard<T>(Future<T> call, T otherwise) async {
    try {
      return await call.timeout(stallTimeout, onTimeout: () => otherwise);
    } on Object catch (e) {
      debugPrint('speech: $e');
      return otherwise;
    }
  }

  /// Lets go of [engine] and its voice, once no utterance is made with them.
  void _retire(_Engine engine) {
    final voice = engine.voice;
    if (voice != null) _retireVoice(voice);
    _later(() async => (await engine.opened).dispose());
  }

  void _retireVoice(Future<SpeechVoice> voice) =>
      _later(() async => (await voice).dispose());

  void _later(Future<void> Function() dispose) {
    _retired.add(dispose);
    if (_busy == 0) _disposeRetired();
  }

  void _disposeRetired() {
    for (final dispose in _retired) {
      unawaited(
        dispose().then<void>(
          (_) {},
          // An engine or voice that never opened has nothing to let go of.
          onError: (Object _) {},
        ),
      );
    }
    _retired.clear();
  }
}

/// What announcements are said in, once ready.
typedef _Ready = ({SpeechEngine engine, SpeechVoice voice});

/// How fast and how high an utterance is spoken ([navigationVoiceSpeed],
/// [navigationVoicePitch]).
typedef _Delivery = ({double speed, double pitch});

/// An engine opened from speech's data ([files], their release and paths), the voice
/// loaded in it last, and its encoder once it's being attached, for cloning.
class _Engine {
  _Engine(this.files, this.enhanced, this.opened);

  final bool enhanced;

  final String files;
  final Future<SpeechEngine> opened;
  String? voicePath;
  Future<SpeechVoice>? voice;
  Future<void>? encoder;
}

/// Queued speech, a voice sample or preview, or the rerouting earcon.
class _Announcement {
  _Announcement(String this.text, this.stop, {this.sample, this.preview});
  _Announcement.rerouting(this.stop)
    : text = null,
      sample = null,
      preview = null;

  /// Null only for the rerouting earcon, which has no spoken fallback.
  final String? text;

  /// [PocketSpeaker._stops] as it was queued: a stop since cuts it off.
  final int stop;

  /// For a sample ([PocketSpeaker.sample]), what it's said in: synthesis's engine and
  /// voice, or null for the platform's voice. Null for an announcement, which is said in
  /// what's ready when its turn comes.
  final ({_Ready? voice})? sample;

  /// For a preview ([PocketSpeaker.preview]), the voice just made that it's said in;
  /// it's never said by the platform's voice instead.
  final SpeechVoice? preview;

  /// Whether it was cut off on its own, its voice discarded
  /// ([PocketSpeaker.discard]).
  bool dropped = false;

  /// Whether it's counted in the focus batch: until it's heard, a stop, or the batch's
  /// timeout.
  bool counted = true;

  /// Samples of it written to the player.
  int written = 0;

  /// Cuts its utterance off, while it's made.
  void Function()? cut;
}

enum _Sample { standard, user }

/// How an utterance ended, but for an error.
enum _Ended { spoken, stalled, cut }

/// An error for the log: a [SpeechError] by its kind and message, which it doesn't
/// print by itself.
String _describe(Object error) => switch (error) {
  SpeechError(:final kind, :final message) => '${kind.name}: $message',
  _ => '$error',
};

String _filesKey(SpeechFiles files, bool enhanced) => enhanced
    ? '${files.release} ${files.enhanced}'
    : '${files.release} ${files.model} ${files.tokenizer}';

/// A BCP-47 tag's language as ISO 639-3, as speech releases name languages: `en-US` is
/// `eng`.
String? _languageCode(String tag) {
  final primary = tag.split(RegExp('[-_]')).first.toLowerCase();
  return primary.length == 3 ? primary : iso639_3[primary];
}
