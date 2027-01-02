/// Settings' navigation voice page: which voice speaks navigation's announcements
/// ([navigationVoice]), opened from its row in Settings' General section.
library;

import 'dart:async';
import 'dart:io';

import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoActionSheet,
        CupertinoActionSheetAction,
        CupertinoActivityIndicator,
        CupertinoButton,
        CupertinoColors,
        CupertinoIcons,
        CupertinoNavigationBar,
        CupertinoPageScaffold,
        CupertinoSlider,
        CupertinoTheme,
        showCupertinoModalPopup;
import 'package:flutter_slidable/flutter_slidable.dart';
import 'package:material_ui/material_ui.dart';
import 'package:share_plus/share_plus.dart';

import '../go/go_controller.dart';
import '../go/go_scope.dart';
import '../navigation/navigation_controller.dart';
import '../navigation/navigation_scope.dart';
import '../offline/downloads/database.dart' show RegionState;
import '../offline/downloads/engine.dart';
import '../offline/downloads/plan.dart';
import '../offline/format.dart';
import '../offline/offline_mode.dart';
import '../offline/offline_scope.dart';
import '../premium/entitlements.dart';
import '../premium/paywall.dart';
import '../premium/premium_badge.dart';
import '../premium/purchases.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/name_dialog.dart';
import '../ui/toast.dart';
import 'clone_voice_page.dart' show maxVoiceNameLength;
import 'enhanced_voices.dart';
import 'navigation_voice.dart';
import 'navigation_voice_samples.dart';
import 'pocket_speaker.dart';
import 'speech_download.dart';
import 'user_voices.dart';
import 'voice_recorder.dart';
import 'voice_moderation.dart';
import 'voice_share.dart';

/// What opens the flow that makes a voice from a recording, over the page: once premium
/// allows it, as Clone a voice is tapped, and never during a trip. `openCloneVoice` in
/// `clone_voice_page.dart`, given in `routes.dart` (`settingsRoute`).
typedef OpenCloneVoice = Future<void> Function(BuildContext context);

/// Whether a trip is under way, turn by turn or in go mode: navigation's speaker and
/// player are then its announcements', not Settings' samples' or Clone a voice's.
bool tripUnderWay(BuildContext context) {
  final navigation = NavigationScope.maybeOf(context)?.controller;
  final go = GoScope.maybeOf(context)?.controller;
  return (navigation?.state ?? NavigationState.idle) != NavigationState.idle ||
      (go?.state ?? GoState.idle) != GoState.idle;
}

/// What the navigation voice page, its row in Settings and Clone a voice need of speech
/// synthesis: the user's voices, what plays samples, what makes voices from recordings
/// (both navigation's own speaker, on a phone), and the microphone's recorder. Any may
/// be null: no voices of the user's, no samples, no cloning and no recording, as on the
/// Linux desktop.
class SpeechScope extends InheritedWidget {
  const SpeechScope({
    super.key,
    required this.voices,
    required this.samples,
    required this.cloning,
    required this.recorder,
    required super.child,
  });

  final UserVoices? voices;
  final VoiceSamples? samples;
  final VoiceCloning? cloning;
  final VoiceRecorder? recorder;

  static SpeechScope? maybeOf(BuildContext context) =>
      context.getInheritedWidgetOfExactType<SpeechScope>();

  @override
  bool updateShouldNotify(SpeechScope oldWidget) =>
      voices != oldWidget.voices ||
      samples != oldWidget.samples ||
      cloning != oldWidget.cloning ||
      recorder != oldWidget.recorder;
}

/// What the navigation voice page and its row in Settings show, followed as it changes:
/// the setting, speech synthesis's data (its region, and its files once ready) and the
/// user's voices. Nothing is told until all three have been read once ([loaded]); the
/// region is told with its files, once they're read, so a ready region never shows
/// without them.
class VoiceChoices extends ChangeNotifier {
  VoiceChoices({
    required this._settings,
    required Future<OfflineDownloads?> downloads,
    required this._voices,
  }) {
    unawaited(_start(downloads));
  }

  final SettingsStore _settings;
  final UserVoices? _voices;

  /// Offline downloads, once opened; null in a build without them.
  OfflineDownloads? get downloads => _downloads;
  OfflineDownloads? _downloads;

  /// Whether everything has been read once.
  bool get loaded => _loaded.isCompleted;
  final _loaded = Completer<void>();

  /// Completes once everything has been read once.
  Future<void> get whenLoaded => _loaded.future;

  /// The setting's value.
  String? get choice => _choice;
  String? _choice;

  /// Speech synthesis's region, or null while there's none.
  RegionProgress? get region => _region;
  RegionProgress? _region;

  /// Speech synthesis's files, once its region is ready.
  SpeechFiles? get files => _files;
  SpeechFiles? _files;

  /// The user's voices, as [UserVoices.list] gives them the first time: by name. Those
  /// listed keep their order after that, so a renamed voice keeps its place, and one
  /// added goes in by its name among them.
  List<UserVoice> get userVoices => _userVoices;
  List<UserVoice> _userVoices = const [];

  StreamSubscription<String?>? _choiceWatch;
  StreamSubscription<RegionProgress?>? _regionWatch;
  bool _disposed = false;

  /// The ready region whose files are being read, and the one they were read for, by ID
  /// and state. Only successful reads are cached.
  (int, RegionState)? _reading;
  (int, RegionState)? _read;

  /// Retry a failed local read even if the download never changes again.
  void retryFiles() {
    final region = _region;
    final downloads = _downloads;
    if (downloads == null ||
        region?.state != RegionState.ready ||
        _reading != null) {
      return;
    }
    _regionChanged(downloads, region);
  }

  /// Counts listings of the user's voices: only the last is kept.
  int _listing = 0;

  Future<void> _start(Future<OfflineDownloads?> opening) async {
    final choiceRead = Completer<void>();
    final regionRead = Completer<void>();
    _choiceWatch = _settings
        .watch(navigationVoice)
        .listen(
          (value) {
            _choice = value;
            if (!choiceRead.isCompleted) choiceRead.complete();
            _changed();
          },
          onError: (Object e) {
            debugPrint('speech: reading the voice: $e');
            if (!choiceRead.isCompleted) choiceRead.complete();
          },
        );
    _voices?.addListener(_voicesChanged);
    final listed = _list();
    try {
      final downloads = _downloads = await opening;
      if (_disposed) return;
      if (downloads == null) {
        regionRead.complete();
      } else {
        _regionWatch = downloads.watchSpeech().listen(
          (region) => _regionChanged(downloads, region, regionRead),
          onError: (Object e) {
            debugPrint('speech: watching the data: $e');
            if (!regionRead.isCompleted) regionRead.complete();
          },
        );
      }
    } on Object catch (e) {
      debugPrint('speech: opening downloads: $e');
      if (!regionRead.isCompleted) regionRead.complete();
    }
    await Future.wait([choiceRead.future, regionRead.future, listed]);
    if (_disposed) return;
    _loaded.complete();
    notifyListeners();
  }

  void _regionChanged(
    OfflineDownloads downloads,
    RegionProgress? region, [
    Completer<void>? first,
  ]) {
    if (region != null && region.state == RegionState.ready) {
      final key = (region.id, region.state);
      if (_read == key || _reading == key) return;
      _reading = key;
      unawaited(() async {
        SpeechFiles? files;
        try {
          files = await downloads.speechFiles();
        } on Object catch (e) {
          debugPrint('speech: reading the data: $e');
        }
        if (_disposed || _reading != key) return;
        _reading = null;
        _read = files == null ? null : key;
        _region = region;
        _files = files;
        if (first != null && !first.isCompleted) first.complete();
        _changed();
      }());
      return;
    }
    _reading = null;
    _read = null;
    final current = _region;
    final same =
        current != null &&
        region != null &&
        current.id == region.id &&
        current.state == region.state &&
        current.bytesDone == region.bytesDone &&
        current.bytesTotal == region.bytesTotal;
    _region = region;
    _files = null;
    if (first != null && !first.isCompleted) first.complete();
    if (!same) _changed();
  }

  void _voicesChanged() => unawaited(_list());

  Future<void> _list() async {
    final voices = _voices;
    if (voices == null) return;
    final listing = ++_listing;
    try {
      final list = await voices.list();
      if (_disposed || listing != _listing) return;
      _userVoices = _inPlace(list);
      _changed();
    } on Object catch (e) {
      debugPrint('speech: listing your voices: $e');
    }
  }

  /// [list], by name, in the order of the voices listed before: those still there
  /// where they were, and each new one before the first of them after it by name.
  List<UserVoice> _inPlace(List<UserVoice> list) {
    final now = {for (final voice in list) voice.id: voice};
    final kept = [for (final voice in _userVoices) ?now[voice.id]];
    final keptIds = {for (final voice in kept) voice.id};
    for (final voice in list) {
      if (keptIds.contains(voice.id)) continue;
      final after = kept.indexWhere((other) => _byName(other, voice) > 0);
      kept.insert(after < 0 ? kept.length : after, voice);
    }
    return kept;
  }

  /// As [UserVoices.list] sorts: by name, case ignored, then by ID.
  static int _byName(UserVoice a, UserVoice b) {
    final byName = a.name.toLowerCase().compareTo(b.name.toLowerCase());
    return byName != 0 ? byName : a.id.compareTo(b.id);
  }

  void _changed() {
    if (loaded && !_disposed) notifyListeners();
  }

  /// Shows [value] as the setting at once, before the store has it.
  void choose(String? value) {
    _choice = value;
    _changed();
  }

  /// Keep the confirmed name available while the file list refreshes.
  void renamed(String id, String name) {
    _userVoices = [
      for (final voice in _userVoices)
        voice.id == id
            ? UserVoice(id: id, name: name, source: voice.source)
            : voice,
    ];
    _changed();
  }

  /// Leaves the user's voice [id] out at once, before its files are deleted.
  void leaveOut(String id) {
    _userVoices = [
      for (final voice in _userVoices)
        if (voice.id != id) voice,
    ];
    _changed();
  }

  /// The built-in voices' names, in the order their labels sort in; null without the
  /// data.
  List<String>? get builtins {
    final files = _files;
    if (files == null) return null;
    final names = [for (final path in files.voices) builtinVoiceName(path)];
    names.sort(
      (a, b) =>
          builtinVoiceLabel(a)
              .toLowerCase()
              .compareTo(builtinVoiceLabel(b).toLowerCase()),
    );
    return names;
  }

  /// The voice for English guidance ([spokenVoice]).
  String spoken({required bool canUseUserVoices}) => spokenVoice(
    _choice,
    builtins: builtins?.toSet(),
    userVoices: {for (final voice in _userVoices) voice.id},
    canUseUserVoices: canUseUserVoices,
  );

  /// On a non-English device, qualify the preference in Settings without
  /// guessing the route language. The router falls back to English when it
  /// has no directions in the device's language.
  String settingsLabel({required bool canUseUserVoices}) {
    final value = spoken(canUseUserVoices: canUseUserVoices);
    final name = label(value);
    if (value == systemVoice || speechLanguage() == 'eng') return name;
    return 'English guidance · $name';
  }

  /// [value] (a value of [navigationVoice]) as the page names it.
  String label(String value) {
    if (value == systemVoice) return 'System voice';
    if (builtinVoiceOf(value) case final name?) return builtinVoiceLabel(name);
    final id = userVoiceOf(value);
    return _userVoices.where((voice) => voice.id == id).firstOrNull?.name ?? '';
  }

  @override
  void dispose() {
    _disposed = true;
    unawaited(_choiceWatch?.cancel());
    unawaited(_regionWatch?.cancel());
    _voices?.removeListener(_voicesChanged);
    super.dispose();
  }
}

/// Where the speech data's download is, as its row shows it, without the data.
enum _Measure {
  /// Its size is being read.
  measuring,

  /// Its size is known: the row downloads it.
  measured,

  /// Its size couldn't be read (no connection, say).
  unavailable,

  /// The release has no model for the device's language: no row.
  none,
}

/// The voice navigation speaks in, in three groups: the user's own (premium), the
/// system's, and the built-in ones that come with speech synthesis's data, which are
/// offered for download in their place until the data is there. Between the user's
/// voices and the system's, Speed and Pitch, which speech synthesis's voices speak at
/// ([navigationVoiceSpeed], [navigationVoicePitch]). They're always there, at the same
/// height, and only disabled (their values still shown) while the voice ticked is the
/// system voice, which speaks at its own: as voices are tapped, nothing below them moves
/// under the finger.
///
/// The page shows once the settings, the data's state, the user's voices and offline mode
/// have been read, which takes a moment, so nothing on it moves as they arrive. The
/// voice ticked is the one navigation speaks in ([spokenVoice]): with nothing chosen, the
/// system voice until the data is there, and Alba once it is.
///
/// | What | When | Then |
/// |---|---|---|
/// | a voice | tapped | it's ticked at once, chosen (unless it's ticked only as the default), and says a new sample, cutting off the sample before; silently during a trip |
/// | Speed and Pitch | the system voice ticked (chosen, no data, downloading, or no model for the language) | there, at their settings, disabled in the platform's style: nothing drags, taps or steps them, nothing is stored or said |
/// | Speed and Pitch | a built-in voice or one of the user's ticked | there, enabled in place, at their settings (1.1× and 0 unset) |
/// | Speed or Pitch | dragged | its value shows as it moves; nothing is stored or said |
/// | Speed or Pitch | let go, tapped on its track (Android), or stepped by a screen reader or the keyboard | stored, then the voice ticked says a new sample at both, cutting off the sample before; silently during a trip |
/// | one of the user's voices | tapped without premium | the paywall; chosen as above if premium is then active |
/// | Clone a voice | tapped, with the data | the paywall without premium; then [NavigationVoicePage.openCloneVoice] |
/// | Clone a voice | tapped during a trip ([tripUnderWay]), before or after the paywall | a toast says it isn't available during a trip; nothing opens |
/// | Clone a voice | without the data | disabled |
/// | one of the user's voices | Share button, or swipe left → Share on iOS | explains link access and encryption before upload |
/// | one of the user's voices | More or swipe left → Rename | the platform's name dialog, the name in it selected; Save (disabled while the name, trimmed, is blank or unchanged; cut at [maxVoiceNameLength]) renames it in its row, which keeps its place: the voice ticked stays ticked, nothing is said, and premium isn't asked for |
/// | one of the user's voices | More or swipe left → Delete, or swipe all the way | asked first; deleted, and the setting unset if it was chosen |
///
/// Without the data, the built-in voices' group holds one row, Download voices:
///
/// | State | Shows | Tap |
/// |---|---|---|
/// | measuring | its name alone | nothing |
/// | measured | the size | downloads ([startSpeechDownload]) |
/// | unavailable (the size couldn't be read) | "Unavailable right now" | nothing |
/// | offline mode | "Needs internet", without asking the network | nothing |
/// | no model for the device's language | no row, and no group | — |
/// | downloading | "Downloading · x of y", with a spinner | nothing |
/// | finishing | "Finishing…", with a spinner | nothing |
/// | failed | "Download failed", and Retry | Retry retries it |
/// | ready but unreadable | "Could not read voices" | Retry reads the local files again |
/// | ready | the built-in voices, in its place | — |
class NavigationVoicePage extends StatefulWidget {
  const NavigationVoicePage({super.key, required this.openCloneVoice});

  /// Opens the flow that makes a voice.
  final OpenCloneVoice openCloneVoice;

  @override
  State<NavigationVoicePage> createState() => _NavigationVoicePageState();
}

class _NavigationVoicePageState extends State<NavigationVoicePage> {
  VoiceChoices? _choices;
  EnhancedVoices? _quality;
  SpeechFiles? _qualityFiles;
  late SettingsStore _settings;

  /// Whether everything the page shows has been read once.
  bool _shown = false;

  _Measure? _measure;
  SpeechPlan? _plan;

  /// Whether Download voices was tapped, and its region hasn't come yet.
  bool _starting = false;

  /// The speed and pitch the sliders are at: as stored, then as dragged, stored as
  /// they're let go.
  final _speed = _SliderValue(navigationVoiceSpeed);
  final _pitch = _SliderValue(navigationVoicePitch);

  /// Whether the device's language has a model the app speaks: known without asking
  /// anything, so a language without one never shows a row that goes.
  final bool _hasModel = speechModels.containsKey(speechLanguage());

  VoiceChoices get _voices => _choices!;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    // Offline mode turning off may let the download be measured.
    final mode = OfflineModeScope.maybeOf(context);
    if (_choices != null) {
      _maybeMeasure();
      return;
    }
    _settings = StoreScope.of(context).settings;
    if (SpeechScope.maybeOf(context)?.samples
        case final PocketSpeaker speaker) {
      _quality = speaker.enhancedVoices;
    }
    final choices = _choices = VoiceChoices(
      settings: _settings,
      downloads:
          context.getInheritedWidgetOfExactType<OfflineScope>()?.downloads ??
          Future.value(),
      voices: SpeechScope.maybeOf(context)?.voices,
    )..addListener(_changed);
    unawaited(() async {
      await Future.wait([
        choices.whenLoaded,
        ?mode?.current(),
        _readDelivery(),
      ]);
      if (!mounted) return;
      setState(() => _shown = true);
      _maybeMeasure();
    }());
  }

  /// Reads the speed and pitch the sliders start at; they're at the defaults if they
  /// can't be read.
  Future<void> _readDelivery() async {
    try {
      final speed = await _settings.get(navigationVoiceSpeed);
      final pitch = await _settings.get(navigationVoicePitch);
      _speed.saved = _speed.value = speed;
      _pitch.saved = _pitch.value = pitch;
    } on Object catch (e) {
      debugPrint("speech: couldn't read the speed and pitch: $e");
    }
  }

  @override
  void dispose() {
    _choices?.dispose();
    super.dispose();
  }

  void _changed() {
    if (!mounted) return;
    if (_qualityFiles != _voices.files) {
      _qualityFiles = _voices.files;
      if (_qualityFiles case final files?) unawaited(_quality?.refresh(files));
    }
    setState(() {
      if (_voices.region != null) _starting = false;
    });
    _maybeMeasure();
  }

  bool get _offline => OfflineModeScope.maybeRead(context)?.value ?? false;

  /// Measures the download, if the row needs its size and hasn't got it: only without
  /// the data, with a model for the device's language, and never in offline mode.
  void _maybeMeasure() {
    final choices = _voices;
    final downloads = choices.downloads;
    if (!_shown || _measure != null || downloads == null) return;
    if (choices.files != null || choices.region != null || _starting) return;
    if (!_hasModel || _offline) return;
    _measure = _Measure.measuring;
    unawaited(() async {
      _Measure measure;
      SpeechPlan? plan;
      try {
        plan = await downloads.planSpeech(speechLanguage());
        measure = plan == null ? _Measure.none : _Measure.measured;
      } on Object catch (e) {
        debugPrint("speech: couldn't measure the download: $e");
        measure = _Measure.unavailable;
      }
      if (!mounted) return;
      setState(() {
        _measure = measure;
        _plan = plan;
      });
    }());
  }

  Future<void> _download(SpeechPlan plan) async {
    final downloads = _voices.downloads;
    if (downloads == null) return;
    setState(() => _starting = true);
    try {
      await startSpeechDownload(_settings, downloads, plan);
    } on Object catch (e) {
      debugPrint("speech: couldn't start the download: $e");
      if (mounted) setState(() => _starting = false);
    }
  }

  bool get _userVoicesAllowed =>
      PremiumScope.read(context).allows(PremiumFeature.userVoices);

  /// Ticks [value] at once, chooses it, and says the sample in it.
  void _select(String value) {
    final choices = _voices;
    final ticked = choices.spoken(canUseUserVoices: _userVoicesAllowed);
    // A tap on the voice ticked only as the default keeps it the default, which follows
    // the data: the system voice now, and Alba once the data is there.
    final keepsDefault = value == ticked && choices.choice == null;
    if (!keepsDefault && value != choices.choice) {
      choices.choose(value);
      unawaited(_settings.set(navigationVoice, value));
    }
    _sample(value);
  }

  /// Says a new sample in [value], unless a trip is under way, whose speaker
  /// and player it would take.
  void _sample(String value) {
    final samples = SpeechScope.maybeOf(context)?.samples;
    if (samples == null || tripUnderWay(context)) return;
    if (_quality?.state == VoiceSetup.checking) {
      showToast(context, 'Try a voice once the speed check finishes.');
      return;
    }
    unawaited(
      samples.sample(
        nextNavigationVoiceSample(),
        choice: value,
        language: WidgetsBinding.instance.platformDispatcher.locale
            .toLanguageTag(),
      ),
    );
  }

  /// A newer save takes precedence over an earlier save, even when the thumb
  /// has come back to the same stop.
  Future<void> _store(_SliderValue slider, double value) async {
    setState(() => slider.change(value));
    final revision = slider.revision;
    try {
      await _settings.set(slider.setting, value);
      slider.saved = value;
    } on Object catch (e) {
      debugPrint("speech: couldn't store ${slider.setting.key}: $e");
      if (!mounted || revision != slider.revision) return;
      setState(() => slider.value = slider.saved);
      showToast(
        context,
        "Couldn't save voice ${slider == _speed ? 'speed' : 'pitch'}",
      );
      return;
    }
    if (!mounted || revision != slider.revision) return;
    final voice = _voices.spoken(canUseUserVoices: _userVoicesAllowed);
    if (voice != systemVoice) _sample(voice);
  }

  Future<void> _selectUserVoice(UserVoice voice) async {
    if (!await unlockPremium(context, PremiumFeature.userVoices) || !mounted) {
      return;
    }
    _select(userVoice(voice.id));
  }

  /// Opens the flow that makes a voice, once premium allows it; not during a trip,
  /// whose announcements would wait seconds behind the cloning, before the paywall or
  /// after it.
  Future<void> _openCloneVoice() async {
    if (_noAddingOnTrip()) return;
    if (!await unlockPremium(context, PremiumFeature.userVoices) || !mounted) {
      return;
    }
    if (_noAddingOnTrip()) return;
    await widget.openCloneVoice(context);
  }

  /// Whether a trip is under way, said if so.
  bool _noAddingOnTrip() {
    if (!tripUnderWay(context)) return false;
    showToast(context, "Cloning a voice isn't available during a trip");
    return true;
  }

  bool _sharing = false;

  Future<void> _share(UserVoice voice, BuildContext row) async {
    final voices = SpeechScope.maybeOf(context)?.voices;
    if (_sharing || voices == null || !row.mounted) return;
    final box = row.findRenderObject() as RenderBox;
    final origin = box.localToGlobal(Offset.zero) & box.size;
    final mode = OfflineModeScope.maybeRead(context);
    _sharing = true;
    try {
      final confirmed = await showAppDialog<bool>(
        context: context,
        title: 'Share this voice?',
        scrollable: true,
        message:
            'I have the speaker’s permission to share this synthetic voice.\n\n'
            'Tapping Create link encrypts the voice on this device and uploads it, even if you cancel on the next screen.\n\n'
            'Anyone with the link can listen, save a copy or forward the link. With other software, they may be able to hear what the speaker said in the recording.\n\n'
            'The link leaves out this voice’s name, “\u2068${voice.name}\u2069”. It expires after 7 days. You can delete it sooner in My shared links. Saved copies still work.\n\n'
            'The key is in the link. Reporting sends Cardinal the key so moderators can hear the voice. We keep both during review.\n\n'
            'This device signs uploads so recipients can block other links from it. Cardinal checks for moderation notices while open.\n\n'
            'By creating a link, I agree not to impersonate, deceive or harass anyone, share private information without consent, or share hateful, sexual, violent or exploitative content.',
        actions: const [
          AppDialogAction(label: 'Cancel', value: false),
          AppDialogAction(label: 'Create link', value: true),
        ],
      );
      if (confirmed != true || !mounted) return;
      final path = await voices.path(voice.id);
      if (await mode?.current() ?? false) {
        if (mounted) {
          showToast(context, 'Turn off offline mode to share a voice.');
        }
        return;
      }
      if (!mounted || path == null) return;
      showToast(context, 'Creating encrypted link…');
      final link = await VoiceSharing.instance.upload(
        File(path),
        name: voice.name,
      );
      if (!mounted) return;
      await SharePlus.instance.share(
        ShareParams(
          text: 'Try this voice for guidance in Cardinal Maps.\n$link',
          sharePositionOrigin: origin,
        ),
      );
    } on SharingError catch (e) {
      if (mounted) showToast(context, e.message);
    } on Object {
      if (mounted) {
        showToast(context, 'Couldn’t share this voice. Try again later.');
      }
    } finally {
      _sharing = false;
    }
  }

  /// Asks before [voice] is deleted; whether it's to be.
  Future<bool> _confirmDelete(UserVoice voice) async {
    final delete = await showAppDialog<bool>(
      context: context,
      title: 'Delete “${voice.name}”?',
      message: 'This voice will be removed from this device.',
      actions: const [
        AppDialogAction(label: 'Cancel', value: false),
        AppDialogAction(label: 'Delete', value: true, isDestructive: true),
      ],
    );
    return delete == true;
  }

  /// Deletes [voice], with the setting unset first if it's chosen, so navigation
  /// speaks in the default voice from then on.
  Future<void> _delete(UserVoice voice) async {
    final voices = SpeechScope.maybeOf(context)?.voices;
    final choices = _voices;
    try {
      if (userVoiceOf(choices.choice) == voice.id) {
        choices.choose(null);
        await _settings.set(navigationVoice, null);
      }
      await voices?.delete(voice.id);
    } on Object catch (e) {
      debugPrint('speech: deleting ${voice.id}: $e');
    }
  }

  Future<void> _askThenDelete(UserVoice voice) async {
    if (await _confirmDelete(voice) && mounted) await _delete(voice);
  }

  // Only the latest pending name is shown. Writes to the same metadata file
  // run in order, including when the earlier write fails.
  final _renames = <String, ({UserVoice voice, Future<void> done})>{};

  /// Asks for [voice]'s new name, and renames it in its place. The user's own data, as
  /// deleting is, so with or without premium.
  Future<void> _rename(UserVoice voice) async {
    final voices = SpeechScope.maybeOf(context)?.voices;
    final name = await showAdaptiveDialog<String>(
      context: context,
      builder: (context) => NameDialog(
        title: 'Rename voice',
        cupertinoTitle: 'Rename Voice',
        action: 'Save',
        initial: voice.name,
        maxLength: maxVoiceNameLength,
      ),
    );
    if (name == null || !mounted || voices == null) return;
    final id = voice.id;
    final previous = _renames[id]?.done;
    final pending = UserVoice(id: id, name: name, source: voice.source);
    Future<void> save() async {
      await previous;
      try {
        await voices.rename(id, name);
        if (mounted) _voices.renamed(id, name);
      } on Object catch (e) {
        debugPrint('speech: renaming $id: $e');
        if (mounted && identical(_renames[id]?.voice, pending)) {
          showToast(context, "Couldn't rename voice");
        }
      } finally {
        if (mounted && identical(_renames[id]?.voice, pending)) {
          setState(() => _renames.remove(id));
        }
      }
    }

    final done = save();
    setState(() => _renames[id] = (voice: pending, done: done));
    await done;
  }

  @override
  Widget build(BuildContext context) {
    final cupertino = isCupertinoOf(context);
    final body = !_shown
        ? const SizedBox.shrink()
        : ListView(
            padding: const EdgeInsets.only(top: 4, bottom: 8),
            children: [
              _myVoices(context),
              _delivery(context),
              _system(context),
              if (_quality case final quality?
                  when _voices.files?.language == 'eng')
                _enhanced(context, quality),
              ?_builtins(context),
              AppListSection(
                children: [
                  AppListTile(
                    title: const Text('My shared links'),
                    subtitle: const Text(
                      'Delete links and check moderation notices',
                    ),
                    chevron: true,
                    onTap: () => Navigator.of(context).push(
                      MaterialPageRoute<void>(
                        builder: (_) => const SharedLinksPage(),
                      ),
                    ),
                  ),
                ],
              ),
            ],
          );
    if (cupertino) {
      return CupertinoPageScaffold(
        backgroundColor: Theme.of(context).colorScheme.surfaceContainerLow,
        navigationBar: const CupertinoNavigationBar(
          middle: Text('Navigation voice'),
        ),
        child: SafeArea(
          bottom: false,
          child: Material(
            type: MaterialType.transparency,
            child: SlidableAutoCloseBehavior(child: body),
          ),
        ),
      );
    }
    return Scaffold(
      appBar: AppBar(title: const Text('Navigation voice')),
      body: SlidableAutoCloseBehavior(child: body),
    );
  }

  /// The voice ticked for English guidance.
  String _ticked(BuildContext context) => _voices.spoken(
    canUseUserVoices: PremiumScope.of(context)
        .allows(PremiumFeature.userVoices),
  );

  /// Where a voice's row is ticked: room kept whether it is or not.
  Widget _tick(BuildContext context, bool on) => SizedBox.square(
    dimension: 24,
    child: on
        ? Icon(
            isCupertinoOf(context) ? CupertinoIcons.checkmark : Icons.check,
            color: Theme.of(context).colorScheme.primary,
          )
        : null,
  );

  /// [label] with the premium badge after it, its room always kept.
  Widget _premium(Widget label) => LayoutBuilder(
    builder: (context, constraints) {
      // Allow eight em for “Premium”, plus room for the lock, gap and name.
      final fontSize = Theme.of(context).textTheme.labelSmall?.fontSize ?? 11;
      final em = MediaQuery.textScalerOf(context).scale(fontSize);
      return Row(
        children: [
          Flexible(child: label),
          const SizedBox(width: 8),
          PremiumBadge(
            status: PremiumScope.of(context).status,
            compact: constraints.maxWidth < 100 + 8 * em,
          ),
        ],
      );
    },
  );

  Widget _myVoices(BuildContext context) {
    final choices = _voices;
    final ticked = _ticked(context);
    final colors = Theme.of(context).colorScheme;
    // Adding one needs the data, to make it with.
    final canAdd = choices.files != null;
    return AppListSection(
      header: 'My voices',
      footer: speechLanguage() == 'eng'
          ? 'For English guidance only.'
          : 'For English guidance only. Other languages use the system voice.',
      children: [
        for (final voice in choices.userVoices.map(
          (v) => _renames[v.id]?.voice ?? v,
        ))
          _UserVoiceRow(
            key: ValueKey(voice.id),
            voice: voice,
            title: _premium(
              Text(voice.name, maxLines: 1, overflow: TextOverflow.ellipsis),
            ),
            tick: _tick(context, ticked == userVoice(voice.id)),
            selected: ticked == userVoice(voice.id),
            onTap: () => unawaited(_selectUserVoice(voice)),
            onShare: (row) => unawaited(_share(voice, row)),
            onRename: () => unawaited(_rename(voice)),
            onDelete: () => unawaited(_askThenDelete(voice)),
            confirmDelete: () => _confirmDelete(voice),
            onSwipedAway: () {
              _voices.leaveOut(voice.id);
              unawaited(_delete(voice));
            },
          ),
        Semantics(
          enabled: canAdd,
          button: true,
          child: AppListTile(
            title: _premium(
              Text(
                'Clone a voice',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  color: canAdd ? colors.primary : colors.onSurfaceVariant,
                ),
              ),
            ),
            onTap: canAdd ? () => unawaited(_openCloneVoice()) : null,
          ),
        ),
      ],
    );
  }

  Widget _system(BuildContext context) {
    final ticked = _ticked(context) == systemVoice;
    return AppListSection(
      children: [
        Semantics(
          selected: ticked,
          button: true,
          child: AppListTile(
            title: const Text('System voice'),
            trailing: _tick(context, ticked),
            onTap: () => _select(systemVoice),
          ),
        ),
      ],
    );
  }

  /// The built-in voices once the data is there, the row that downloads it until then,
  /// or nothing where it can't be had.
  Widget? _builtins(BuildContext context) {
    final choices = _voices;
    final names = choices.builtins;
    if (names != null) {
      final ticked = _ticked(context);
      return AppListSection(
        header: 'Built-in voices',
        children: [
          for (final name in names)
            Semantics(
              key: ValueKey(name),
              selected: ticked == builtinVoice(name),
              button: true,
              child: AppListTile(
                title: Text(
                  builtinVoiceLabel(name),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
                trailing: _tick(context, ticked == builtinVoice(name)),
                onTap: () => _select(builtinVoice(name)),
              ),
            ),
        ],
      );
    }
    final downloads = choices.downloads;
    final region = choices.region;
    if (downloads == null) return null;
    final _DownloadState state;
    if (region != null) {
      state = switch (region.state) {
        RegionState.planned ||
        RegionState.downloading => _DownloadState.downloading,
        RegionState.installing => _DownloadState.finishing,
        RegionState.ready => _DownloadState.readFailed,
        RegionState.failed => _DownloadState.failed,
        RegionState.deleting => _DownloadState.deleting,
      };
    } else if (_starting) {
      state = _DownloadState.downloading;
    } else if (!_hasModel) {
      return null;
    } else if (_offline) {
      state = _DownloadState.offline;
    } else {
      switch (_measure) {
        case _Measure.none:
          return null;
        case _Measure.measured:
          state = _DownloadState.measured;
        case _Measure.unavailable:
          state = _DownloadState.unavailable;
        case _Measure.measuring || null:
          state = _DownloadState.measuring;
      }
    }
    final plan = _plan;
    return AppListSection(
      header: 'Built-in voices',
      children: [
        _DownloadRow(
          state: state,
          region: region,
          plan: plan,
          onDownload: plan == null ? null : () => unawaited(_download(plan)),
          onRetry: switch (state) {
            _DownloadState.readFailed => choices.retryFiles,
            _DownloadState.failed => () => unawaited(
              downloads.retry(region!.id),
            ),
            _ => null,
          },
        ),
      ],
    );
  }

  Widget _enhanced(
    BuildContext context,
    EnhancedVoices quality,
  ) => ListenableBuilder(
    listenable: quality,
    builder: (context, _) {
      final system = _ticked(context) == systemVoice;
      final offline = _offline && !quality.installed;
      final disabled = quality.busy || system || offline;
      void change(bool value) {
        if (tripUnderWay(context)) {
          showToast(context, 'Change voice quality after your trip.');
          return;
        }
        unawaited(quality.change(_voices.downloads!, value, offline: _offline));
      }

      final message = switch (quality.state) {
        VoiceSetup.downloading => switch (quality.percent) {
          final percent? when percent > 0 =>
            'Downloading enhanced voices… $percent%',
          _ => 'Downloading enhanced voices…',
        },
        VoiceSetup.downloadFailed => 'Couldn’t download enhanced voices. Check your connection and try again.',
        VoiceSetup.checking =>
          'Checking whether your phone can give directions on time…',
        VoiceSetup.saving => 'Updating voice quality…',
        VoiceSetup.interrupted =>
          'Setup was interrupted. Turn this on again when you’re ready.',
        VoiceSetup.unavailable =>
          'Enhanced voices aren’t available yet. Try again later.',
        VoiceSetup.failed =>
          quality.enabled ? 'Couldn’t turn off enhanced voices. Try again.' : 'Couldn’t set up enhanced voices. Standard voices are still on. Try again.',
        _ when quality.result == VoiceCheck.tooSlow => 'Your phone isn’t fast enough to give directions on time with enhanced voices. Standard voices are still on.',
        _ when offline =>
          'Turn off offline mode to download enhanced voices (about 129 MB).',
        _ when !quality.installed => 'For more natural built-in and custom voices, Cardinal downloads about 129 MB and checks your phone’s speed.',
        _ when quality.result == null =>
          'Turn on to check whether your phone can give directions on time.',
        _ => 'Make built-in voices and voices you create sound more natural.',
      };
      return AppListSection(
        footer: message,
        children: [
          AppListTile(
            title: const Text('Enhanced voices'),
            trailing: AppSwitch(
              value: quality.enabled,
              onChanged: disabled ? null : change,
            ),
            onTap: disabled ? null : () => change(!quality.enabled),
          ),
        ],
      );
    },
  );

  /// Speed and Pitch, enabled while the voice ticked is one of speech synthesis's, and
  /// disabled while it's the system voice, which speaks at its own.
  Widget _delivery(BuildContext context) {
    final enabled = _ticked(context) != systemVoice;
    // Each value in room for any of either's, so the two tracks are the same length.
    final values = [..._speeds.map(_speedLabel), ..._pitches.map(_pitchLabel)];
    return AppListSection(
      children: [
        _VoiceSlider(
          label: 'Speed',
          enabled: enabled,
          stops: _speeds,
          value: _speed.value,
          format: _speedLabel,
          roomFor: values,
          onChangeEnd: (value) => unawaited(_store(_speed, value)),
        ),
        _VoiceSlider(
          label: 'Pitch',
          enabled: enabled,
          stops: _pitches,
          value: _pitch.value,
          format: _pitchLabel,
          roomFor: values,
          onChangeEnd: (value) => unawaited(_store(_pitch, value)),
        ),
      ],
    );
  }
}

/// The displayed stop and the last value confirmed by the settings store.
class _SliderValue {
  _SliderValue(this.setting)
    : value = setting.defaultValue,
      saved = setting.defaultValue;

  final Setting<double> setting;
  double value;
  double saved;
  int revision = 0;

  void change(double next) {
    value = next;
    revision++;
  }
}

/// The speeds the Speed slider stops at: [minVoiceSpeed] to [maxVoiceSpeed] in tenths.
final _speeds = [
  for (
    var tenths = (minVoiceSpeed * 10).round();
    tenths <= (maxVoiceSpeed * 10).round();
    tenths++
  )
    tenths / 10,
];

/// The pitches the Pitch slider stops at: [minVoicePitch] to [maxVoicePitch] in whole
/// semitones.
final _pitches = [
  for (
    var semitones = minVoicePitch.round();
    semitones <= maxVoicePitch.round();
    semitones++
  )
    semitones.toDouble(),
];

/// A speed as the page writes it: "1.2×".
String _speedLabel(double speed) => '${speed.toStringAsFixed(1)}×';

/// A pitch as the page writes it, in semitones: "+3", "0", "−2".
String _pitchLabel(double pitch) {
  final semitones = pitch.round();
  if (semitones > 0) return '+$semitones';
  // The minus sign, not a hyphen.
  if (semitones < 0) return '\u2212${-semitones}';
  return '0';
}

/// A slider of the Speed and Pitch group: its [label] over it, and the value it's at
/// after it, as [format] writes it, in room for the widest of [roomFor] so that nothing
/// moves as it changes. [onChangeEnd] receives the stop chosen by releasing the
/// thumb, tapping the track (Android), or stepping with a screen reader or keyboard.
/// While disabled, the slider shows its setting dimmed and accepts no actions.
class _VoiceSlider extends StatefulWidget {
  const _VoiceSlider({
    required this.label,
    required this.enabled,
    required this.stops,
    required this.value,
    required this.format,
    required this.roomFor,
    required this.onChangeEnd,
  });

  final String label;
  final bool enabled;
  final List<double> stops;
  final double value;
  final String Function(double value) format;

  /// Every value the slot after the slider may show, its own and any it's aligned with.
  final List<String> roomFor;

  final ValueChanged<double> onChangeEnd;

  @override
  State<_VoiceSlider> createState() => _VoiceSliderState();
}

class _VoiceSliderState extends State<_VoiceSlider> {
  // A drag is only a preview until release. Disabling the control removes
  // its release callback, so discard any unfinished preview here.
  int? _drag;

  @override
  void didUpdateWidget(_VoiceSlider oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!widget.enabled) _drag = null;
  }

  int get _at {
    final stops = widget.stops;
    final value = widget.value;
    var at = 0;
    for (var i = 1; i < stops.length; i++) {
      if ((stops[i] - value).abs() < (stops[at] - value).abs()) at = i;
    }
    return at;
  }

  @override
  Widget build(BuildContext context) {
    final cupertino = isCupertinoOf(context);
    final colors = Theme.of(context).colorScheme;
    final _VoiceSlider(
      :label,
      :enabled,
      :stops,
      :format,
      :roomFor,
      :onChangeEnd,
    ) = widget;
    final at = _drag ?? _at;
    final last = stops.length - 1;
    // The slider runs over the stops' indices, so a stop is exactly what it gives.
    // Without callbacks it's disabled, in the platform's style, at the same size.
    final changed = enabled
        ? (double position) => setState(() => _drag = position.round())
        : null;
    final ended = enabled
        ? (double position) {
            setState(() => _drag = null);
            onChangeEnd(stops[position.round()]);
          }
        : null;
    final slider = cupertino
        ? CupertinoSlider(
            key: ValueKey(enabled),
            value: at.toDouble(),
            max: last.toDouble(),
            divisions: last,
            onChanged: changed,
            onChangeEnd: ended,
          )
        : Slider(
            key: ValueKey(enabled),
            value: at.toDouble(),
            max: last.toDouble(),
            divisions: last,
            onChanged: changed,
            onChangeEnd: ended,
          );
    final base = cupertino
        ? CupertinoTheme.of(context).textTheme.textStyle
        : Theme.of(context).textTheme.bodyLarge;
    // Disabled text as Material's disabled controls have it.
    final disabled = colors.onSurface.withValues(alpha: 0.38);
    final style = enabled ? base : base?.copyWith(color: disabled);
    final shown = format(stops[at]);
    // As wide as the widest of the values, whichever is shown.
    final valueSlot = Stack(
      alignment: AlignmentDirectional.centerEnd,
      children: [
        for (final room in roomFor)
          Visibility(
            visible: false,
            maintainSize: true,
            maintainAnimation: true,
            maintainState: true,
            child: Text(room, maxLines: 1, style: style),
          ),
        Text(
          shown,
          maxLines: 1,
          style: style?.copyWith(
            color: enabled ? colors.onSurfaceVariant : disabled,
          ),
        ),
      ],
    );
    final up = enabled && at < last;
    final down = enabled && at > 0;
    return Semantics(
      container: true,
      slider: true,
      enabled: enabled,
      label: label,
      value: shown,
      increasedValue: up ? format(stops[at + 1]) : null,
      decreasedValue: down ? format(stops[at - 1]) : null,
      onIncrease: up ? () => onChangeEnd(stops[at + 1]) : null,
      onDecrease: down ? () => onChangeEnd(stops[at - 1]) : null,
      child: ExcludeSemantics(
        child: Padding(
          padding: cupertino
              ? const EdgeInsetsDirectional.only(start: 20, end: 14, top: 10)
              : const EdgeInsetsDirectional.only(end: 16, top: 12),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Padding(
                padding: EdgeInsetsDirectional.only(start: cupertino ? 0 : 16),
                child: Text(label, maxLines: 1, style: style),
              ),
              Row(
                children: [
                  Expanded(child: slider),
                  const SizedBox(width: 8),
                  valueSlot,
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// What the row that downloads the data shows.
enum _DownloadState {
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

/// Download voices: the data's size, or why it can't be had now, or its download's
/// progress. Its title and its one line under it are there in every state, and the
/// room at its end is a spinner's or Retry's, so the row keeps its height.
class _DownloadRow extends StatelessWidget {
  const _DownloadRow({
    required this.state,
    required this.region,
    required this.plan,
    required this.onDownload,
    required this.onRetry,
  });

  final _DownloadState state;
  final RegionProgress? region;
  final SpeechPlan? plan;
  final VoidCallback? onDownload;
  final VoidCallback? onRetry;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final cupertino = isCupertinoOf(context);
    final region = this.region;
    final status = switch (state) {
      // Nothing until the size is known: no stand-in to change width.
      _DownloadState.measuring => '',
      _DownloadState.measured => formatBytes(plan?.bytes ?? 0),
      _DownloadState.unavailable => 'Unavailable right now',
      _DownloadState.offline => 'Needs internet',
      _DownloadState.downloading =>
        region != null && region.bytesTotal > 0
            ? 'Downloading · ${formatBytes(region.bytesDone)} of '
                  '${formatBytes(region.bytesTotal)}'
            : 'Downloading…',
      _DownloadState.finishing => 'Finishing…',
      _DownloadState.readFailed => 'Could not read voices',
      _DownloadState.failed => 'Download failed',
      _DownloadState.deleting => 'Deleting…',
    };
    final tap = state == _DownloadState.measured ? onDownload : null;
    final busy = switch (state) {
      _DownloadState.downloading ||
      _DownloadState.finishing ||
      _DownloadState.deleting => true,
      _ => false,
    };
    final progress =
        state == _DownloadState.downloading &&
            region != null &&
            region.bytesTotal > 0
        ? region.bytesDone / region.bytesTotal
        : null;
    final Widget? trailing =
        state == _DownloadState.failed || state == _DownloadState.readFailed
        ? AppButton(
            kind: AppButtonKind.plain,
            label: 'Retry',
            onPressed: onRetry,
          )
        : busy
        ? SizedBox.square(
            dimension: 20,
            child: cupertino
                ? const CupertinoActivityIndicator()
                : CircularProgressIndicator(strokeWidth: 2, value: progress),
          )
        : null;
    return Semantics(
      enabled: tap != null,
      button: true,
      child: AppListTile(
        title: Text(
          'Download voices',
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: TextStyle(
            color: tap == null ? colors.onSurfaceVariant : colors.primary,
          ),
        ),
        subtitle: Text(
          status,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: state == _DownloadState.failed
              ? TextStyle(color: colors.error)
              : null,
        ),
        trailing: trailing,
        onTap: tap,
      ),
    );
  }
}

/// Share and More are always visible. Swipe left for Rename and Delete
/// (also Share on iOS). A full swipe asks before deleting.
class _UserVoiceRow extends StatelessWidget {
  const _UserVoiceRow({
    super.key,
    required this.voice,
    required this.title,
    required this.tick,
    required this.selected,
    required this.onTap,
    required this.onShare,
    required this.onRename,
    required this.onDelete,
    required this.confirmDelete,
    required this.onSwipedAway,
  });

  final UserVoice voice;
  final Widget title;
  final Widget tick;
  final bool selected;
  final VoidCallback onTap;

  final ValueChanged<BuildContext> onShare;

  /// Asks for the new name, then renames.
  final VoidCallback onRename;

  /// Asks, then deletes.
  final VoidCallback onDelete;

  /// Asks; whether to delete.
  final Future<bool> Function() confirmDelete;

  /// Swiped all the way and confirmed: the row goes at once.
  final VoidCallback onSwipedAway;

  Iterable<_VoiceAction> get _actions => _VoiceAction.values.where(
    (a) =>
        voice.source != null ||
        a == _VoiceAction.rename ||
        a == _VoiceAction.delete,
  );

  void _selectAction(BuildContext context, _VoiceAction action) {
    switch (action) {
      case _VoiceAction.report:
      case _VoiceAction.block:
        unawaited(
          moderateVoice(
            context,
            voice.source!,
            report: action == _VoiceAction.report,
          ),
        );
      case _VoiceAction.rename:
        onRename();
      case _VoiceAction.delete:
        onDelete();
    }
  }

  Future<void> _showActions(BuildContext context) async {
    final action = await showCupertinoModalPopup<_VoiceAction>(
      context: context,
      builder: (context) => CupertinoActionSheet(
        title: Text(voice.name),
        actions: [
          for (final choice in _actions)
            CupertinoActionSheetAction(
              isDestructiveAction: choice == _VoiceAction.delete,
              onPressed: () => Navigator.pop(context, choice),
              child: Text(choice.label),
            ),
        ],
        cancelButton: CupertinoActionSheetAction(
          onPressed: () => Navigator.pop(context),
          child: const Text('Cancel'),
        ),
      ),
    );
    if (action != null && context.mounted) _selectAction(context, action);
  }

  @override
  Widget build(BuildContext context) {
    final cupertino = isCupertinoOf(context);
    final colors = Theme.of(context).colorScheme;
    final row = Semantics(
      selected: selected,
      button: true,
      child: AppListTile(
        title: title,
        padding: EdgeInsetsDirectional.only(start: cupertino ? 20 : 16),
        trailing: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            tick,
            if (cupertino) ...[
              CupertinoButton(
                padding: EdgeInsets.zero,
                minimumSize: const Size.square(44),
                onPressed: () => onShare(context),
                child: const Icon(
                  CupertinoIcons.share,
                  size: 22,
                  semanticLabel: 'Share',
                ),
              ),
              CupertinoButton(
                padding: EdgeInsets.zero,
                minimumSize: const Size.square(44),
                onPressed: () => unawaited(_showActions(context)),
                child: const Icon(
                  CupertinoIcons.ellipsis_circle,
                  size: 22,
                  semanticLabel: 'More options',
                ),
              ),
            ] else ...[
              IconButton(
                tooltip: 'Share',
                icon: const Icon(Icons.share),
                onPressed: () => onShare(context),
              ),
              PopupMenuButton<_VoiceAction>(
                tooltip: 'More options',
                useRootNavigator: true,
                onSelected: (action) => _selectAction(context, action),
                itemBuilder: (context) => [
                  for (final action in _actions)
                    PopupMenuItem(value: action, child: Text(action.label)),
                ],
              ),
            ],
          ],
        ),
        onTap: onTap,
      ),
    );
    return Slidable(
      key: ValueKey(('slide', voice.id)),
      groupTag: 'voices',
      endActionPane: ActionPane(
        motion: const DrawerMotion(),
        extentRatio: cupertino ? 0.7 : 0.5,
        openThreshold: 0.25,
        closeThreshold: 0.25,
        dismissible: DismissiblePane(
          confirmDismiss: confirmDelete,
          closeOnCancel: true,
          onDismissed: onSwipedAway,
        ),
        children: [
          if (cupertino)
            _SwipeAction(
              label: 'Share',
              icon: CupertinoIcons.share,
              color: CupertinoColors.systemBlue,
              onPressed: () => onShare(context),
            ),
          _SwipeAction(
            label: 'Rename',
            icon: cupertino ? CupertinoIcons.pencil : Icons.edit_outlined,
            color: cupertino ? CupertinoColors.systemGrey : colors.secondary,
            foreground: cupertino ? Colors.white : colors.onSecondary,
            onPressed: onRename,
          ),
          _SwipeAction(
            label: 'Delete',
            icon: cupertino ? CupertinoIcons.trash : Icons.delete_outline,
            color: cupertino ? CupertinoColors.systemRed : colors.error,
            foreground: cupertino ? Colors.white : colors.onError,
            onPressed: onDelete,
          ),
        ],
      ),
      child: row,
    );
  }
}

/// What the More menu and action sheet offer.
enum _VoiceAction {
  rename('Rename'),
  report('Report voice'),
  block('Block creator'),
  delete('Delete');

  const _VoiceAction(this.label);
  final String label;
}

/// One of the actions behind a voice swiped left.
class _SwipeAction extends StatelessWidget {
  const _SwipeAction({
    required this.label,
    required this.icon,
    required this.color,
    this.foreground = Colors.white,
    required this.onPressed,
  });

  final String label;
  final IconData icon;
  final Color color;
  final Color foreground;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) => CustomSlidableAction(
    backgroundColor: color,
    foregroundColor: foreground,
    padding: EdgeInsets.zero,
    onPressed: (_) => onPressed(),
    child: Semantics(
      button: true,
      label: label,
      excludeSemantics: true,
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: [
          Icon(icon, color: foreground),
          const SizedBox(height: 4),
          Text(
            label,
            maxLines: 1,
            style: Theme.of(context).textTheme.labelMedium
                ?.copyWith(color: foreground),
          ),
        ],
      ),
    ),
  );
}
