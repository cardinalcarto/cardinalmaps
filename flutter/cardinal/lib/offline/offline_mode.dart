/// Offline mode: one switch that stops the app's on-demand network use. What each
/// surface does in each state is in `docs/offline-mode.md`.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';

import '../store/store.dart';

/// Whether offline mode is on: off until it's set, by the Offline tab's switch or the
/// Settings page's row, or by [migrateOfflineMode].
final offlineModeSetting = Setting.flag('offlineMode', false);

/// Whether real-time transit (GTFS-RT) is still fetched while offline mode is on: off
/// until it's set, by its switch under offline mode's. Trips are still planned on the
/// device; only the area's feeds' messages are fetched, from the public cache.
final liveTransitOfflineSetting = Setting.flag(
  'offlineMode.liveTransit',
  false,
);

/// [offlineModeSetting] as stored, or null if it never was.
final _storedOfflineMode = Setting<bool?>(
  offlineModeSetting.key,
  null,
  encode: (value) => value,
  decode: (json) => json is bool ? json : null,
);

/// Search's old Offline/Online choice, `search.online`, which offline mode replaced: as
/// stored, or null if it never was (its default, offline, was never stored).
final _storedSearchOnline = Setting<bool?>(
  'search.online',
  null,
  encode: (value) => value,
  decode: (json) => json is bool ? json : null,
);

/// Sets offline mode from search's old choice, if it was ever made and offline mode
/// hasn't been set: on for those who chose Offline, off for those who chose Online.
/// Nothing for everyone else, for whom it reads as off.
Future<void> migrateOfflineMode(SettingsStore settings) async {
  if (await settings.get(_storedOfflineMode) != null) return;
  final searchOnline = await settings.get(_storedSearchOnline);
  if (searchOnline == null) return;
  await settings.set(offlineModeSetting, !searchOnline);
}

/// Offline mode as the app follows it: [migrateOfflineMode], then the setting as it
/// changes. Tells its listeners when it does.
///
/// What goes online asks [current] when it starts, so a change takes effect for the
/// next request, and one under way finishes. Real-time transit asks [realtimeOff].
///
/// It follows [liveTransitOfflineSetting] too, as [liveTransit], which tells its own
/// listeners: those of offline mode hear only offline mode's changes.
class OfflineMode extends ChangeNotifier {
  OfflineMode(this._settings) {
    _ready = () async {
      try {
        await migrateOfflineMode(_settings);
      } on Object catch (e) {
        debugPrint('offline mode: migrating: $e');
      }
      _watch = _settings.watch(offlineModeSetting).listen(_set);
    }();
    _liveWatch = _settings
        .watch(liveTransitOfflineSetting)
        .listen(
          _setLiveTransit,
          // Unreadable reads as its default, off, so real-time never waits on it.
          onError: (Object e) {
            debugPrint('offline mode: reading live transit: $e');
            if (!_firstLive.isCompleted) _setLiveTransit(false);
          },
        );
  }

  /// Offline mode fixed at [on], and live transit at [liveTransit], for tests and for
  /// builds without settings.
  OfflineMode.fixed(bool on, {bool liveTransit = false})
    : _settings = SettingsStore.inMemory() {
    _value = on;
    _first.complete();
    _liveTransit.value = liveTransit;
    _firstLive.complete();
    _ready = Future.value();
  }

  final SettingsStore _settings;
  late final Future<void> _ready;
  StreamSubscription<bool>? _watch;
  StreamSubscription<bool>? _liveWatch;
  final _first = Completer<void>();
  final _firstLive = Completer<void>();

  /// Whether it's on, or null until the setting has been read (milliseconds after
  /// launch).
  bool? get value => _value;
  bool? _value;

  /// Whether it's on, once the setting has been read.
  Future<bool> current() async {
    await _first.future;
    return _value!;
  }

  /// Turns it on or off, and stores that.
  Future<void> set(bool on) async {
    // After the first read, so it can't land after this and undo it.
    await _ready;
    await _first.future;
    _set(on);
    await _settings.set(offlineModeSetting, on);
  }

  void _set(bool on) {
    if (!_first.isCompleted) _first.complete();
    if (on == _value) return;
    _value = on;
    notifyListeners();
  }

  /// Whether real-time transit is fetched while offline mode is on, or null until the
  /// setting has been read. Tells its own listeners when it changes.
  ValueListenable<bool?> get liveTransit => _liveTransit;
  final _liveTransit = ValueNotifier<bool?>(null);

  /// Turns live transit in offline mode on or off, and stores that.
  Future<void> setLiveTransit(bool on) async {
    await _firstLive.future;
    _setLiveTransit(on);
    await _settings.set(liveTransitOfflineSetting, on);
  }

  void _setLiveTransit(bool on) {
    _liveTransit.value = on;
    if (!_firstLive.isCompleted) _firstLive.complete();
  }

  /// Whether real-time transit mustn't be fetched now: offline mode is on and live
  /// transit isn't. Asked before each fetch.
  Future<bool> realtimeOff() async {
    if (!await current()) return false;
    await _firstLive.future;
    return !_liveTransit.value!;
  }

  @override
  void dispose() {
    _watch?.cancel();
    _liveWatch?.cancel();
    _liveTransit.dispose();
    super.dispose();
  }
}

/// Provides the app's [OfflineMode] to the widgets below it, rebuilding those that
/// depend on it when it changes.
class OfflineModeScope extends InheritedNotifier<OfflineMode> {
  const OfflineModeScope({
    super.key,
    required OfflineMode mode,
    required super.child,
  }) : super(notifier: mode);

  /// The mode, depending on it; null if there's no scope (in some tests).
  static OfflineMode? maybeOf(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<OfflineModeScope>()?.notifier;

  /// The mode, without depending on it; null if there's no scope.
  static OfflineMode? maybeRead(BuildContext context) =>
      context.getInheritedWidgetOfExactType<OfflineModeScope>()?.notifier;
}
