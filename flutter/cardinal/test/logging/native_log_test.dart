import 'package:cardinal/logging/native_log.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart' show SessionLogLevel, SessionLogSource;

const _channel = MethodChannel('cardinal/log');

/// Sends [method] with [arguments] on `cardinal/log`, as Kotlin would.
Future<void> _send(Object? arguments, {String method = 'log'}) =>
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .handlePlatformMessage(
          _channel.name,
          const StandardMethodCodec().encodeMethodCall(
            MethodCall(method, arguments),
          ),
          (_) {},
        );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late List<(SessionLogLevel, SessionLogSource, String)> sunk;
  setUp(() {
    sunk = [];
    NativeLogs((level, source, message) => sunk.add((level, source, message)))
        .listen();
  });
  tearDown(() => _channel.setMethodCallHandler(null));

  test("passes each line on as Kotlin's, at its level", () async {
    for (final level in ['debug', 'info', 'warning', 'error']) {
      await _send({'level': level, 'message': 'Tag: $level line'});
    }
    expect(sunk, [
      (SessionLogLevel.debug, SessionLogSource.kotlin, 'Tag: debug line'),
      (SessionLogLevel.info, SessionLogSource.kotlin, 'Tag: info line'),
      (SessionLogLevel.warning, SessionLogSource.kotlin, 'Tag: warning line'),
      (SessionLogLevel.error, SessionLogSource.kotlin, 'Tag: error line'),
    ]);
  });

  test('a level it does not know is info', () async {
    await _send({'level': 'verbose', 'message': 'Tag: hello'});
    expect(sunk, [
      (SessionLogLevel.info, SessionLogSource.kotlin, 'Tag: hello'),
    ]);
  });

  test('passes over anything malformed', () async {
    await _send(null);
    await _send('Tag: hello');
    await _send({'level': 'info'});
    await _send({'message': 'Tag: hello'});
    await _send({'level': 'info', 'message': 42});
    await _send({'level': 3, 'message': 'Tag: hello'});
    await _send({'level': 'info', 'message': 'Tag: hello'}, method: 'other');
    expect(sunk, isEmpty);
  });
}
