import 'dart:ui';

import 'package:flutter/foundation.dart';
import 'package:routing/routing.dart' show SessionLogLevel;

/// The longest message passed on, in UTF-16 code units; longer ones are cut, saying so.
const maxCapturedLength = 64000;

/// Feeds the app's own log output to [sink]: everything printed with debugPrint, and
/// errors nothing caught.
///
/// What's printed still goes where it went, and errors are still reported as they were.
/// What [sink] itself logs isn't fed back to it, and a [sink] that throws is passed over.
class LogCapture {
  LogCapture(this._sink);

  final void Function(SessionLogLevel level, String message) _sink;

  bool _installed = false;
  DebugPrintCallback? _previousPrint;
  FlutterExceptionHandler? _previousFlutterError;
  ErrorCallback? _previousPlatformError;

  /// Whether [_sink] is running, so what it logs isn't fed back to it.
  bool _forwarding = false;

  /// Whether the error handler that was there before is reporting an error already fed
  /// to [_sink], which it prints through debugPrint.
  bool _reporting = false;

  void install() {
    if (_installed) return;
    _installed = true;
    final previousPrint = _previousPrint = debugPrint;
    debugPrint = (String? message, {int? wrapWidth}) {
      previousPrint(message, wrapWidth: wrapWidth);
      if (message != null && !_reporting) {
        _forward(SessionLogLevel.debug, message);
      }
    };
    final previousFlutterError = _previousFlutterError = FlutterError.onError;
    FlutterError.onError = (details) {
      _forward(
        SessionLogLevel.error,
        '${details.exceptionAsString()}\n${details.stack}',
      );
      if (previousFlutterError == null) return;
      final reporting = _reporting;
      _reporting = true;
      try {
        previousFlutterError(details);
      } finally {
        _reporting = reporting;
      }
    };
    final dispatcher = PlatformDispatcher.instance;
    final previousPlatformError = _previousPlatformError = dispatcher.onError;
    dispatcher.onError = (error, stack) {
      _forward(SessionLogLevel.error, '$error\n$stack');
      return previousPlatformError?.call(error, stack) ?? false;
    };
  }

  /// Puts back the three hooks as they were before [install]; for tests.
  void uninstall() {
    if (!_installed) return;
    _installed = false;
    debugPrint = _previousPrint!;
    FlutterError.onError = _previousFlutterError;
    PlatformDispatcher.instance.onError = _previousPlatformError;
    _previousPrint = null;
    _previousFlutterError = null;
    _previousPlatformError = null;
  }

  void _forward(SessionLogLevel level, String message) {
    if (_forwarding) return;
    _forwarding = true;
    try {
      _sink(level, truncateCaptured(message));
    } on Object {
      // Nowhere to say so: saying it would come back here.
    } finally {
      _forwarding = false;
    }
  }
}

/// [message], cut to [maxCapturedLength] with `… (truncated)` after if it's longer.
/// Never in the middle of a surrogate pair, so the cut may be a unit shorter.
@visibleForTesting
String truncateCaptured(String message) {
  if (message.length <= maxCapturedLength) return message;
  var end = maxCapturedLength;
  final last = message.codeUnitAt(end - 1);
  if (last >= 0xD800 && last <= 0xDBFF) end--;
  return '${message.substring(0, end)}… (truncated)';
}
