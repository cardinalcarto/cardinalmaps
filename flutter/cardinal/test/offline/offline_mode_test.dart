import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';

/// Search's old choice, written as the Offline tab wrote it.
final _searchOnline = Setting.flag('search.online', false);

void main() {
  group('migrating from search.online', () {
    Future<bool> migrated(Future<void> Function(SettingsStore) before) async {
      final settings = SettingsStore.inMemory();
      await before(settings);
      final mode = OfflineMode(settings);
      final on = await mode.current();
      expect(await settings.get(offlineModeSetting), on);
      mode.dispose();
      return on;
    }

    test('a fresh install is off', () async {
      expect(await migrated((_) async {}), isFalse);
    });

    test('Offline chosen (stored false) turns it on', () async {
      expect(await migrated((s) => s.set(_searchOnline, false)), isTrue);
    });

    test('Online chosen (stored true) leaves it off', () async {
      expect(await migrated((s) => s.set(_searchOnline, true)), isFalse);
    });

    test('runs once: a set offline mode is never overwritten', () async {
      expect(
        await migrated((s) async {
          await s.set(_searchOnline, false);
          await s.set(offlineModeSetting, false);
        }),
        isFalse,
      );
    });

    test('a stored value that is not a flag reads as never chosen', () async {
      final junk = Setting<Object?>(
        'search.online',
        null,
        encode: (v) => v,
        decode: (j) => j,
      );
      expect(await migrated((s) => s.set(junk, 'offline')), isFalse);
    });
  });

  test('follows the setting, and set stores it', () async {
    final settings = SettingsStore.inMemory();
    final mode = OfflineMode(settings);
    final heard = <bool?>[];
    mode.addListener(() => heard.add(mode.value));
    expect(await mode.current(), isFalse);
    await mode.set(true);
    expect(mode.value, isTrue);
    expect(await settings.get(offlineModeSetting), isTrue);
    await settings.set(offlineModeSetting, false);
    await pumpEventQueue();
    expect(await mode.current(), isFalse);
    expect(heard, [false, true, false]);
  });

  test('is unknown until the setting has been read', () {
    final mode = OfflineMode(SettingsStore.inMemory());
    expect(mode.value, isNull);
  });

  group('live transit', () {
    test('is off by default, and set stores it', () async {
      final settings = SettingsStore.inMemory();
      final mode = OfflineMode(settings);
      await mode.current();
      await pumpEventQueue();
      expect(mode.liveTransit.value, isFalse);
      await mode.setLiveTransit(true);
      expect(mode.liveTransit.value, isTrue);
      expect(await settings.get(liveTransitOfflineSetting), isTrue);
      mode.dispose();
    });

    test('real-time is off only in offline mode without it', () async {
      expect(await OfflineMode.fixed(false).realtimeOff(), isFalse);
      expect(
        await OfflineMode.fixed(false, liveTransit: true).realtimeOff(),
        isFalse,
      );
      expect(await OfflineMode.fixed(true).realtimeOff(), isTrue);
      expect(
        await OfflineMode.fixed(true, liveTransit: true).realtimeOff(),
        isFalse,
      );
    });

    test('its changes are heard by its own listeners only', () async {
      final mode = OfflineMode(SettingsStore.inMemory());
      await mode.current();
      await pumpEventQueue();
      var modeHeard = 0;
      final liveHeard = <bool?>[];
      mode.addListener(() => modeHeard++);
      mode.liveTransit.addListener(() => liveHeard.add(mode.liveTransit.value));
      await mode.setLiveTransit(true);
      await mode.setLiveTransit(false);
      expect(liveHeard, [true, false]);
      expect(modeHeard, 0);
      mode.dispose();
    });

    test('a setting that cannot be read reads as off', () async {
      final mode = OfflineMode(_FailingLiveTransit());
      await mode.set(true);
      expect(await mode.realtimeOff(), isTrue);
      expect(mode.liveTransit.value, isFalse);
      mode.dispose();
    });

    test('a change takes effect for the next fetch', () async {
      final settings = SettingsStore.inMemory();
      await settings.set(offlineModeSetting, true);
      final mode = OfflineMode(settings);
      expect(await mode.realtimeOff(), isTrue);
      await settings.set(liveTransitOfflineSetting, true);
      await pumpEventQueue();
      expect(await mode.realtimeOff(), isFalse);
      mode.dispose();
    });
  });
}

/// Settings whose live transit setting fails to read.
class _FailingLiveTransit implements SettingsStore {
  final _inner = SettingsStore.inMemory();

  @override
  Future<T> get<T>(Setting<T> setting) => _inner.get(setting);

  @override
  Stream<T> watch<T>(Setting<T> setting) =>
      setting.key == liveTransitOfflineSetting.key
      ? Stream<T>.error(StateError('unreadable'))
      : _inner.watch(setting);

  @override
  Future<void> set<T>(Setting<T> setting, T value) =>
      _inner.set(setting, value);
}
