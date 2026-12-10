/// Developer mode's list of session logs, opened from Settings' Developer section: one
/// row for each finished session, newest first, that opens the share sheet for it.
library;

import 'dart:async';

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoNavigationBar, CupertinoPageScaffold;
import 'package:material_ui/material_ui.dart';

import '../offline/format.dart';
import '../ui/adaptive.dart';
import '../ui/toast.dart';
import 'session_logs.dart';

/// The session logs [SessionLogsScope] has, listed when the page opens and again each
/// time they change. Nothing shows while they're being listed.
class SessionLogsPage extends StatefulWidget {
  const SessionLogsPage({super.key});

  @override
  State<SessionLogsPage> createState() => _SessionLogsPageState();
}

class _SessionLogsPageState extends State<SessionLogsPage> {
  SessionLogs? _logs;

  /// The logs, or null until they've been listed.
  List<SessionLogFile>? _files;

  /// Which listing is the latest, so an earlier one finishing late is dropped.
  int _listing = 0;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (_logs == null) {
      _logs = SessionLogsScope.read(context)..addListener(_list);
      _list();
    }
  }

  @override
  void dispose() {
    _logs?.removeListener(_list);
    super.dispose();
  }

  void _list() => unawaited(() async {
    final listing = ++_listing;
    final List<SessionLogFile> files;
    try {
      files = await _logs!.list();
    } on Object catch (e) {
      // What was listed before stays.
      debugPrint('session logs: listing: $e');
      return;
    }
    if (!mounted || listing != _listing) return;
    setState(() => _files = files);
  }());

  Future<void> _share(BuildContext row, SessionLogFile file) async {
    final box = row.findRenderObject() as RenderBox?;
    final origin = box == null || !box.hasSize
        ? null
        : box.localToGlobal(Offset.zero) & box.size;
    try {
      await _logs!.share(file, origin: origin);
    } on Object catch (e) {
      debugPrint('session logs: sharing ${file.path}: $e');
      if (mounted) showToast(context, "Couldn't share the session log");
    }
  }

  /// When [file] started, in the device's language, clock and time zone: "Dec 10,
  /// 2026, 3:42 PM".
  String _started(BuildContext context, SessionLogFile file) {
    final words = MaterialLocalizations.of(context);
    final time = words.formatTimeOfDay(
      TimeOfDay.fromDateTime(file.started),
      alwaysUse24HourFormat: MediaQuery.alwaysUse24HourFormatOf(context),
    );
    return '${words.formatShortDate(file.started)}, $time';
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final muted = TextStyle(color: theme.colorScheme.onSurfaceVariant);
    final files = _files;
    final list = ListView(
      padding: const EdgeInsets.only(top: 4, bottom: 8),
      children: [
        if (files == null)
          const SizedBox.shrink()
        else if (files.isEmpty)
          // As Saved says it has nothing.
          Padding(
            padding: const EdgeInsets.all(24),
            child: Text(
              'No session logs yet',
              textAlign: TextAlign.center,
              style: theme.textTheme.bodyMedium?.copyWith(
                color: theme.colorScheme.onSurfaceVariant,
              ),
            ),
          )
        else
          AppListSection(
            children: [
              for (final file in files)
                Builder(
                  key: ValueKey(file.path),
                  builder: (row) => AppListTile(
                    title: Text(_started(row, file)),
                    trailing: Text(formatBytes(file.bytes), style: muted),
                    onTap: () => unawaited(_share(row, file)),
                  ),
                ),
            ],
          ),
      ],
    );
    if (isCupertinoOf(context)) {
      return CupertinoPageScaffold(
        backgroundColor: theme.colorScheme.surfaceContainerLow,
        navigationBar: const CupertinoNavigationBar(
          middle: Text('Session logs'),
        ),
        child: SafeArea(
          bottom: false,
          child: Material(type: MaterialType.transparency, child: list),
        ),
      );
    }
    return Scaffold(
      appBar: AppBar(title: const Text('Session logs')),
      body: list,
    );
  }
}
