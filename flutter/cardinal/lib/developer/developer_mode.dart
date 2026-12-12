/// Developer mode: off until the version in Settings is tapped seven times, as Android's
/// is turned on. It unlocks keeping more session logs than the usual few, and sharing
/// them (`session_logs.dart`).
library;

import '../store/store.dart';

/// Whether developer mode is on: Settings' Developer section, while it is.
final developerMode = Setting.flag('developerMode', false);

/// How many session logs are kept outside developer mode, and the choice until one's
/// made.
const defaultSessionLogWindow = 3;

/// How many session logs developer mode may keep: one of these.
const sessionLogWindows = [3, 10, 30, 100];

/// How many session logs to keep in developer mode, one of [sessionLogWindows]: any
/// other value stored reads as [defaultSessionLogWindow]. Outside developer mode it's
/// kept but not followed ([effectiveSessionLogWindow]).
final sessionLogWindow = Setting<int>(
  'sessionLogWindow',
  defaultSessionLogWindow,
  encode: (value) => value,
  decode: (json) => json is int && sessionLogWindows.contains(json)
      ? json
      : defaultSessionLogWindow,
);

/// How many session logs to keep: [stored] (the [sessionLogWindow] setting) in
/// developer mode, [defaultSessionLogWindow] otherwise. The choice survives developer
/// mode being turned off, and applies again when it's turned back on.
int effectiveSessionLogWindow({
  required bool developerMode,
  required int stored,
}) => developerMode ? stored : defaultSessionLogWindow;
