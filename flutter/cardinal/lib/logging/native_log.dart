import 'package:flutter/services.dart';
import 'package:routing/routing.dart' show SessionLogLevel, SessionLogSource;

/// The Android app's own log lines (`NavLog.kt`), as they're written: `log`
/// `{level, message}` on `cardinal/log`, with level `debug`, `info`, `warning` or
/// `error`.
class NativeLogs {
  NativeLogs(this._sink);

  final void Function(
    SessionLogLevel level,
    SessionLogSource source,
    String message,
  )
  _sink;

  static const _channel = MethodChannel('cardinal/log');

  /// Takes the lines from now on, passing each to the sink as Kotlin's. A level name it
  /// doesn't know is info; anything malformed is passed over.
  void listen() {
    _channel.setMethodCallHandler((call) async {
      if (call.method != 'log') return;
      final arguments = call.arguments;
      if (arguments is! Map) return;
      final message = arguments['message'];
      final name = arguments['level'];
      if (message is! String || name is! String) return;
      final level = switch (name) {
        'debug' => SessionLogLevel.debug,
        'warning' => SessionLogLevel.warning,
        'error' => SessionLogLevel.error,
        _ => SessionLogLevel.info,
      };
      _sink(level, SessionLogSource.kotlin, message);
    });
  }
}
