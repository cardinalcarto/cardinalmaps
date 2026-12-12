/// Developer mode: off until the version in Settings is tapped seven times, as Android's
/// is turned on. It unlocks keeping more session logs than the usual few, sharing them
/// (`session_logs.dart`), and trying experimental off-route detection.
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

/// Whether navigation uses experimental off-route detection in developer mode: whether
/// you've left the route, and so when to ask for a new one, comes from the probability
/// that you have, estimated from each fix, the roads around the route and where the fixes
/// were matched to them. Off, the default, it's how far from the route's line you are,
/// and the probability is only saved to the navigation log. Outside developer mode it's
/// kept but not followed ([effectiveExperimentalOffRouteDetection]).
final experimentalOffRouteDetection = Setting.flag(
  'experimentalOffRouteDetection',
  false,
);

/// Whether to use experimental off-route detection: [stored] (the
/// [experimentalOffRouteDetection] setting) in developer mode, never otherwise. The choice
/// survives developer mode being turned off, and applies again when it's turned back on.
bool effectiveExperimentalOffRouteDetection({
  required bool developerMode,
  required bool stored,
}) => developerMode && stored;
