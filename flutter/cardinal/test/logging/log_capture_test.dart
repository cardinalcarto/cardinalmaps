import 'dart:ui';

import 'package:cardinal/logging/log_capture.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart' show SessionLogLevel;

/// Runs [body] with debugPrint, FlutterError.onError and the platform dispatcher's
/// onError set to [print], [flutterError] and [platformError], putting back what was
/// there before after.
void _withHooks(
  void Function() body, {
  DebugPrintCallback? print,
  FlutterExceptionHandler? flutterError,
  ErrorCallback? platformError,
}) {
  final savedPrint = debugPrint;
  final savedFlutterError = FlutterError.onError;
  final dispatcher = PlatformDispatcher.instance;
  final savedPlatformError = dispatcher.onError;
  debugPrint = print ?? (message, {wrapWidth}) {};
  FlutterError.onError = flutterError;
  dispatcher.onError = platformError;
  try {
    body();
  } finally {
    debugPrint = savedPrint;
    FlutterError.onError = savedFlutterError;
    dispatcher.onError = savedPlatformError;
  }
}

void main() {
  test('debugPrint goes where it went, and to the sink', () {
    final printed = <(String?, int?)>[];
    final sunk = <(SessionLogLevel, String)>[];
    _withHooks(() {
      final capture = LogCapture((level, message) => sunk.add((level, message)))
        ..install();
      debugPrint('hello');
      debugPrint('wrapped', wrapWidth: 40);
      capture.uninstall();
      debugPrint('after');
    }, print: (message, {wrapWidth}) => printed.add((message, wrapWidth)));
    expect(printed, [('hello', null), ('wrapped', 40), ('after', null)]);
    expect(sunk, [
      (SessionLogLevel.debug, 'hello'),
      (SessionLogLevel.debug, 'wrapped'),
    ]);
  });

  test('a Flutter error goes to the sink once, then to the handler before', () {
    final printed = <String>[];
    final sunk = <(SessionLogLevel, String)>[];
    final handled = <FlutterErrorDetails>[];
    final stack = StackTrace.current;
    final details = FlutterErrorDetails(
      exception: StateError('boom'),
      stack: stack,
    );
    _withHooks(
      () {
        final capture = LogCapture(
          (level, message) => sunk.add((level, message)),
        )..install();
        FlutterError.reportError(details);
        // Printed outside the handler, it's forwarded again.
        debugPrint('later');
        capture.uninstall();
      },
      print: (message, {wrapWidth}) => printed.add(message!),
      flutterError: (details) {
        handled.add(details);
        debugPrint('handler: ${details.exceptionAsString()}');
      },
    );
    expect(handled, [same(details)]);
    expect(printed, ['handler: Bad state: boom', 'later']);
    expect(sunk, [
      (SessionLogLevel.error, 'Bad state: boom\n$stack'),
      (SessionLogLevel.debug, 'later'),
    ]);
  });

  test("the default handler's dump of the error isn't recorded again", () {
    final printed = <String>[];
    final sunk = <(SessionLogLevel, String)>[];
    _withHooks(
      () {
        final capture = LogCapture(
          (level, message) => sunk.add((level, message)),
        )..install();
        FlutterError.reportError(
          FlutterErrorDetails(exception: StateError('dumped')),
        );
        capture.uninstall();
      },
      print: (message, {wrapWidth}) => printed.add(message!),
      flutterError: FlutterError.presentError,
    );
    expect(printed.join('\n'), contains('dumped'));
    expect(sunk, [(SessionLogLevel.error, 'Bad state: dumped\nnull')]);
  });

  test('a Flutter error with no handler before goes to the sink', () {
    final sunk = <(SessionLogLevel, String)>[];
    _withHooks(() {
      final capture = LogCapture((level, message) => sunk.add((level, message)))
        ..install();
      FlutterError.reportError(
        FlutterErrorDetails(exception: StateError('boom')),
      );
      capture.uninstall();
    });
    expect(sunk, [(SessionLogLevel.error, 'Bad state: boom\nnull')]);
  });

  test(
    "an uncaught error goes to the sink, answered by the handler's answer",
    () {
      final sunk = <(SessionLogLevel, String)>[];
      final handled = <Object>[];
      final error = StateError('lost');
      final stack = StackTrace.current;
      late bool answer;
      _withHooks(
        () {
          final capture = LogCapture(
            (level, message) => sunk.add((level, message)),
          )..install();
          answer = PlatformDispatcher.instance.onError!(error, stack);
          capture.uninstall();
        },
        platformError: (error, stack) {
          handled.add(error);
          return true;
        },
      );
      expect(answer, isTrue);
      expect(handled, [same(error)]);
      expect(sunk, [(SessionLogLevel.error, 'Bad state: lost\n$stack')]);
    },
  );

  test('an uncaught error with no handler before is answered false', () {
    final sunk = <(SessionLogLevel, String)>[];
    late bool answer;
    _withHooks(() {
      final capture = LogCapture((level, message) => sunk.add((level, message)))
        ..install();
      answer = PlatformDispatcher.instance.onError!(
        StateError('lost'),
        StackTrace.empty,
      );
      capture.uninstall();
    });
    expect(answer, isFalse);
    expect(sunk, [(SessionLogLevel.error, 'Bad state: lost\n')]);
  });

  test('what the sink logs is not fed back to it', () {
    final printed = <String>[];
    final sunk = <String>[];
    _withHooks(() {
      final capture = LogCapture((level, message) {
        sunk.add(message);
        debugPrint('sink saw $message');
      })..install();
      debugPrint('hello');
      capture.uninstall();
    }, print: (message, {wrapWidth}) => printed.add(message!));
    expect(printed, ['hello', 'sink saw hello']);
    expect(sunk, ['hello']);
  });

  test('a sink that throws breaks nothing', () {
    final printed = <String>[];
    var calls = 0;
    _withHooks(() {
      final capture = LogCapture((level, message) {
        calls++;
        throw StateError('sink');
      })..install();
      debugPrint('one');
      debugPrint('two');
      FlutterError.reportError(FlutterErrorDetails(exception: 'three'));
      capture.uninstall();
    }, print: (message, {wrapWidth}) => printed.add(message!));
    expect(printed, ['one', 'two']);
    expect(calls, 3);
  });

  test('cuts long messages, saying so', () {
    final sunk = <String>[];
    _withHooks(() {
      final capture = LogCapture((level, message) => sunk.add(message))
        ..install();
      debugPrint('a' * maxCapturedLength);
      debugPrint('a' * (maxCapturedLength + 1));
      capture.uninstall();
    });
    expect(sunk[0], 'a' * maxCapturedLength);
    expect(sunk[1], '${'a' * maxCapturedLength}… (truncated)');
  });

  test('never cuts a surrogate pair in two', () {
    final message = '${'a' * (maxCapturedLength - 1)}😀b';
    expect(
      truncateCaptured(message),
      '${'a' * (maxCapturedLength - 1)}… (truncated)',
    );
  });

  test('uninstall puts back the hooks as they were; install twice is once', () {
    void printHook(String? message, {int? wrapWidth}) {}
    void flutterError(FlutterErrorDetails details) {}
    bool platformError(Object error, StackTrace stack) => true;
    _withHooks(
      () {
        final capture = LogCapture((level, message) {})
          ..install()
          ..install();
        expect(debugPrint, isNot(same(printHook)));
        expect(FlutterError.onError, isNot(same(flutterError)));
        expect(PlatformDispatcher.instance.onError, isNot(same(platformError)));
        capture.uninstall();
        expect(debugPrint, same(printHook));
        expect(FlutterError.onError, same(flutterError));
        expect(PlatformDispatcher.instance.onError, same(platformError));
      },
      print: printHook,
      flutterError: flutterError,
      platformError: platformError,
    );
  });
}
