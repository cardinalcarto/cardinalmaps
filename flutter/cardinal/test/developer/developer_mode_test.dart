import 'package:cardinal/developer/developer_mode.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  group('sessionLogWindow', () {
    test('reads each of the choices', () {
      for (final window in [3, 10, 30, 100]) {
        expect(sessionLogWindow.decode(window), window);
      }
      expect(sessionLogWindows, [3, 10, 30, 100]);
    });

    test('reads anything else as 3', () {
      for (final json in <Object?>[7, 'x', null, 10.0, '10', -3]) {
        expect(sessionLogWindow.decode(json), 3, reason: '$json');
      }
      expect(sessionLogWindow.defaultValue, 3);
      expect(defaultSessionLogWindow, 3);
    });

    test('round-trips through the settings store', () async {
      final settings = SettingsStore.inMemory();
      expect(await settings.get(sessionLogWindow), 3);
      await settings.set(sessionLogWindow, 30);
      expect(await settings.get(sessionLogWindow), 30);
      await settings.set(sessionLogWindow, 7);
      expect(await settings.get(sessionLogWindow), 3);
    });
  });

  test('developer mode is off until it is turned on', () async {
    final settings = SettingsStore.inMemory();
    expect(await settings.get(developerMode), isFalse);
    await settings.set(developerMode, true);
    expect(await settings.get(developerMode), isTrue);
  });

  test(
    'effectiveSessionLogWindow follows the choice only in developer mode',
    () {
      expect(effectiveSessionLogWindow(developerMode: false, stored: 3), 3);
      expect(effectiveSessionLogWindow(developerMode: false, stored: 30), 3);
      expect(effectiveSessionLogWindow(developerMode: true, stored: 3), 3);
      expect(effectiveSessionLogWindow(developerMode: true, stored: 30), 30);
    },
  );

  test(
    'experimental off-route detection is off until it is turned on',
    () async {
      final settings = SettingsStore.inMemory();
      expect(await settings.get(experimentalOffRouteDetection), isFalse);
      await settings.set(experimentalOffRouteDetection, true);
      expect(await settings.get(experimentalOffRouteDetection), isTrue);
    },
  );

  test('effectiveExperimentalOffRouteDetection follows the setting only in developer mode', () {
    bool effective({required bool developer, required bool stored}) =>
        effectiveExperimentalOffRouteDetection(
          developerMode: developer,
          stored: stored,
        );
    expect(effective(developer: false, stored: false), isFalse);
    expect(effective(developer: false, stored: true), isFalse);
    expect(effective(developer: true, stored: false), isFalse);
    expect(effective(developer: true, stored: true), isTrue);
  });
}
