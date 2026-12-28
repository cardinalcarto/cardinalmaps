import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:url_launcher/url_launcher.dart';

import '../config.dart' show privacyPolicyUrl;
import '../offline/offline_mode.dart';
import '../shared_maps/sheet.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/toast.dart';
import 'voice_share.dart';

class VoiceContact extends StatelessWidget {
  const VoiceContact({super.key});

  @override
  Widget build(BuildContext context) => TextButton(
    onPressed: () => launchUrl(Uri.parse('mailto:$voiceContact')),
    child: const Text(voiceContact),
  );
}

const _reasons = {
  'consent': 'Shared without my permission',
  'impersonation': 'Impersonation or harassment',
  'offensive': 'Offensive content',
  'other': 'Other',
};

typedef _Report = ({String reason, String details});

Future<_Report?> _reportForm(BuildContext context) {
  const detailsLabel = 'Additional information (optional)';
  var reason = 'consent';
  var details = '';
  return showDialog<_Report>(
    context: context,
    builder: (context) => AlertDialog(
      title: const Text('Report voice'),
      scrollable: true,
      insetPadding: const EdgeInsets.all(16),
      clipBehavior: Clip.antiAlias,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const Text(
            'Reporting suspends this link. You send Cardinal the key to the voice so moderators can hear it. '
            'We keep a copy of the voice, its key and your report during review, even if the link expires. '
            'This device signs the report and checks for moderation notices while the app is open.',
          ),
          TextButton(
            onPressed: () => launchUrl(
              Uri.parse('$privacyPolicyUrl#voice-reports'),
              mode: LaunchMode.externalApplication,
            ),
            child: const Text(
              'How we handle reports',
              textAlign: TextAlign.center,
            ),
          ),
          DropdownButtonFormField<String>(
            initialValue: reason,
            isExpanded: true,
            isDense: false,
            style: Theme.of(context).textTheme.bodyMedium,
            decoration: const InputDecoration(labelText: 'Reason'),
            items: [
              for (final item in _reasons.entries)
                DropdownMenuItem(value: item.key, child: Text(item.value)),
            ],
            onChanged: (value) => reason = value ?? reason,
          ),
          const SizedBox(height: 16),
          // A floating label has room for only one line.
          const ExcludeSemantics(child: Text(detailsLabel)),
          Semantics(
            label: detailsLabel,
            child: TextField(
              // Grow with the text so swiping over a long report can
              // reveal the buttons while the keyboard stays open.
              minLines: 2,
              maxLines: null,
              scrollPhysics: const NeverScrollableScrollPhysics(),
              maxLength: 1000,
              decoration: const InputDecoration(
                hintText: 'Only moderators see this.',
              ),
              onChanged: (text) => details = text,
            ),
          ),
          const SizedBox(height: 16),
          // Let the actions scroll with the form so the keyboard can't
          // squeeze the editable area out of the dialog.
          OverflowBar(
            alignment: MainAxisAlignment.end,
            overflowAlignment: OverflowBarAlignment.end,
            spacing: 8,
            overflowSpacing: 8,
            children: [
              TextButton(
                onPressed: () => Navigator.pop(context),
                child: const Text('Cancel'),
              ),
              FilledButton(
                style: FilledButton.styleFrom(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 12,
                    vertical: 8,
                  ),
                  shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(16),
                  ),
                ),
                onPressed: () =>
                    Navigator.pop(context, (reason: reason, details: details)),
                child: const Text(
                  'Send report and key',
                  textAlign: TextAlign.center,
                ),
              ),
            ],
          ),
        ],
      ),
    ),
  );
}

Future<bool> moderateVoice(
  BuildContext context,
  VoiceLink link, {
  required bool report,
}) async {
  final mode = OfflineModeScope.maybeRead(context);
  _Report? submission;
  if (report) {
    submission = await _reportForm(context);
    if (submission == null) return false;
  } else if (await showAppDialog<bool>(
        context: context,
        title: 'Block creator?',
        message: 'This blocks new voice and map links from this creator and hides their shared map contributions on this device. They can still read maps you share. Installed voices can be deleted separately.',
        actions: const [
          AppDialogAction(label: 'Cancel', value: false),
          AppDialogAction(label: 'Block creator', value: true),
        ],
      ) !=
      true) {
    return false;
  }
  if (!context.mounted) return false;
  try {
    if ((report || link.creator == null) && (await mode?.current() ?? false)) {
      throw const SharingError('Turn off offline mode to continue.');
    }
    final service = VoiceSharing.instance;
    if (submission != null) {
      await service.report(
        link,
        submission.reason,
        details: submission.details,
      );
    } else {
      await service.block(link);
    }
    if (context.mounted) {
      showToast(
        context,
        report ? 'Report sent. Link suspended for review.' : 'Creator blocked.',
      );
    }
    return true;
  } on Object catch (error) {
    if (context.mounted) {
      showToast(
        context,
        error is SharingError
            ? error.message
            : 'Couldn’t complete this action. Contact $voiceContact.',
      );
    }
    return false;
  }
}

// The service returns the latest notice first. Keep only a local marker,
// never the moderator's message, when the app shows a notice or the inbox.
final _lastVoiceNotice = Setting<String>(
  'speech.lastVoiceNotice',
  '',
  encode: (value) => value,
  decode: (value) => value is String ? value : '',
);

// A toast means "announced", not "read". Leave the badge until the user
// has actually seen the newest notice in the inbox.
final _lastReadNotice = Setting<String>(
  'speech.lastReadNotice',
  '',
  encode: (value) => value,
  decode: (value) => value is String ? value : '',
);

String _marker(VoiceNotice notice) =>
    '${notice.date.microsecondsSinceEpoch}/${notice.kind}/${notice.id ?? ''}';

/// Check the signed inbox in the foreground, including for people who have
/// only reported voices. A check must never create an identity of its own.
class VoiceNoticeAlerts extends StatefulWidget {
  const VoiceNoticeAlerts({
    super.key,
    required this.navigator,
    required this.service,
    required this.settings,
    required this.onTrip,
    required this.child,
  });

  final GlobalKey<NavigatorState> navigator;
  final VoiceSharing service;
  final SettingsStore settings;
  final bool Function(BuildContext) onTrip;
  final Widget child;

  @override
  State<VoiceNoticeAlerts> createState() => _VoiceNoticeAlertsState();
}

class _VoiceNoticeAlertsState extends State<VoiceNoticeAlerts> {
  late final AppLifecycleListener _lifecycle;
  OfflineMode? _offline;
  Timer? _timer;
  bool _checking = false;
  _SharedLinksPageState? _openPage;
  String? _seen;
  String? _read;
  final _notices = ValueNotifier<({VoiceInbox inbox, bool unread})?>(null);

  @override
  void initState() {
    super.initState();
    _offline = OfflineModeScope.maybeRead(context);
    _offline?.addListener(_schedule);
    _lifecycle = AppLifecycleListener(onStateChange: (_) => _schedule());
    WidgetsBinding.instance.addPostFrameCallback((_) => _schedule());
  }

  bool get _active =>
      mounted &&
      WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed &&
      (_offline == null || _offline!.value == false);

  void _schedule() {
    _timer?.cancel();
    if (!_active) return;
    _timer = Timer.periodic(
      const Duration(hours: 1),
      (_) => unawaited(_check()),
    );
    unawaited(_check());
  }

  Future<void> _remember(VoiceInbox inbox) async {
    final latest = inbox.notices.firstOrNull;
    if (latest == null || _seen == _marker(latest)) return;
    final marker = _marker(latest);
    _seen = marker;
    try {
      await widget.settings.set(_lastVoiceNotice, marker);
    } on Object {
      // Still suppress repeats for this session if local storage is full.
    }
  }

  void _showInbox(VoiceInbox inbox) {
    final latest = inbox.notices.firstOrNull;
    _notices.value = latest == null
        ? null
        : (inbox: inbox, unread: _marker(latest) != _read);
  }

  Future<void> _markRead(VoiceInbox inbox) async {
    final latest = inbox.notices.firstOrNull;
    final marker = latest == null ? null : _marker(latest);
    final changed = marker != null && marker != _read;
    if (changed) _read = marker;
    _showInbox(inbox);
    if (!changed) return;
    unawaited(_remember(inbox));
    try {
      await widget.settings.set(_lastReadNotice, marker);
    } on Object {
      // The badge still clears for this session.
    }
  }

  bool get _canShow => _active && !widget.onTrip(context);

  Future<void> _check() async {
    if (_checking || !_canShow) return;
    _checking = true;
    final VoiceInbox inbox;
    try {
      if (!await widget.service.hasIdentity() || !_active) return;
      _seen ??= await widget.settings.get(_lastVoiceNotice);
      _read ??= await widget.settings.get(_lastReadNotice);
      if (!_canShow || _openPage?._busy == true) return;
      inbox = await widget.service.inbox();
    } on Object {
      // A transient failure can wait for the next foreground check.
      return;
    } finally {
      _checking = false;
    }
    if (_canShow) _present(inbox);
  }

  void _present(VoiceInbox inbox) {
    _showInbox(inbox);
    final latest = inbox.notices.firstOrNull;
    if (latest == null || _marker(latest) == _seen) return;
    final nav = widget.navigator.currentState;
    final overlay = nav?.overlay;
    if (nav == null || !nav.mounted || overlay == null) return;
    if (_openPage case final page?) {
      // Don't stack a second copy of the inbox on top of the first.
      page._updateNotices(inbox);
    } else {
      final title = switch (latest.kind) {
        'map-warning' => 'Shared map warning',
        'warn' => 'Voice sharing warning',
        'ban' => 'Voice sharing suspended',
        'unban' => 'Voice sharing restored',
        'suspended' => 'Shared voice under review',
        'remove' => 'Shared voice removed',
        'dismiss' => 'Voice report dismissed',
        _ => 'New voice moderation notice',
      };
      showToast(
        nav.context,
        title,
        overlay: overlay,
        action: 'View',
        onAction: () {
          if (!_canShow || !nav.mounted || _openPage != null) {
            return;
          }
          final page = SharedLinksPage(
            service: widget.service,
            initialInbox: inbox,
            noticesOnly: latest.kind == 'map-warning',
          );
          if (page.noticesOnly) {
            unawaited(
              openSharedSheetFromOutside(
                nav,
                page,
                stillWanted: () => _canShow && _openPage == null,
              ),
            );
          } else {
            unawaited(nav.push(MaterialPageRoute<void>(builder: (_) => page)));
          }
        },
      );
    }
    unawaited(_remember(inbox));
  }

  @override
  void dispose() {
    _timer?.cancel();
    _offline?.removeListener(_schedule);
    _lifecycle.dispose();
    _notices.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}

/// Reuse the signed foreground inbox, without starting another poll or
/// creating an identity just because someone opens Shared maps.
class ModerationNoticesTile extends StatelessWidget {
  const ModerationNoticesTile({super.key});

  @override
  Widget build(BuildContext context) {
    final alerts = context.findAncestorStateOfType<_VoiceNoticeAlertsState>();
    if (alerts == null) return const SizedBox.shrink();
    return ValueListenableBuilder(
      valueListenable: alerts._notices,
      builder: (context, state, _) {
        if (state == null) return const SizedBox.shrink();
        return ListTile(
          leading: Badge(
            backgroundColor: Colors.red,
            smallSize: 10,
            isLabelVisible: state.unread,
            child: const Icon(Icons.inbox_outlined),
          ),
          title: Text(
            'Moderation notices',
            semanticsLabel: state.unread
                ? 'Moderation notices, unread'
                : 'Moderation notices',
          ),
          trailing: const Icon(Icons.chevron_right),
          onTap: () => openScreen<void>(
            context,
            SharedLinksPage(
              service: alerts.widget.service,
              initialInbox: state.inbox,
              noticesOnly: true,
            ),
          ),
        );
      },
    );
  }
}

class SharedLinksPage extends StatefulWidget {
  const SharedLinksPage({
    super.key,
    this.service,
    this.initialInbox,
    this.noticesOnly = false,
  });
  final VoiceInbox? initialInbox;
  final VoiceSharing? service;

  /// Maps share the installation inbox. Voice deletion handles and expiry
  /// dates are only relevant from the voice management screen.
  final bool noticesOnly;

  @override
  State<SharedLinksPage> createState() => _SharedLinksPageState();
}

class _SharedLinksPageState extends State<SharedLinksPage> {
  VoiceSharing get _service => widget.service ?? VoiceSharing.instance;
  List<SharedLink> _links = [];
  final _selected = <String>{};
  VoiceInbox? _inbox;
  _VoiceNoticeAlertsState? _alerts;
  bool _busy = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _alerts = context.findAncestorStateOfType<_VoiceNoticeAlertsState>();
    _alerts?._openPage = this;
    _inbox = widget.initialInbox;
    if (_inbox case final inbox?) _onDisplay(inbox);
    _refresh(localOnly: _inbox != null);
  }

  @override
  void dispose() {
    if (_alerts?._openPage == this) _alerts?._openPage = null;
    super.dispose();
  }

  void _onDisplay(VoiceInbox inbox) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted &&
          _inbox == inbox &&
          ModalRoute.isCurrentOf(context) == true) {
        unawaited(_alerts?._markRead(inbox));
      }
    });
  }

  void _updateNotices(VoiceInbox inbox) {
    setState(() => _inbox = inbox);
    _onDisplay(inbox);
  }

  Future<void> _refresh({List<String>? delete, bool localOnly = false}) async {
    if (_busy) return;
    final mode = OfflineModeScope.maybeRead(context);
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      if (delete != null) {
        if (await mode?.current() ?? false) {
          throw const SharingError('Turn off offline mode to delete links.');
        }
        try {
          await _service.deleteLinks(delete);
        } finally {
          _links = await _service.links();
        }
      } else if (!widget.noticesOnly) {
        _links = await _service.links();
      }
      if (!localOnly && await _service.hasIdentity()) {
        if (await mode?.current() ?? false) {
          throw const SharingError('Turn off offline mode to check notices.');
        }
        _inbox = await _service.inbox();
        if (mounted) _onDisplay(_inbox!);
      }
    } on Object catch (error) {
      _error = error is SharingError
          ? error.message
          : delete != null && _selected.isNotEmpty
          ? 'Some links couldn’t be deleted. Try again.'
          : widget.noticesOnly
          ? 'Couldn’t refresh notices. Try again.'
          : 'Couldn’t refresh links and notices. Try again.';
    } finally {
      _selected.retainAll(_links.map((item) => item.id));
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _delete() async {
    final ids = _selected.toList();
    if (await showAppDialog<bool>(
              context: context,
              title: ids.length == 1
                  ? 'Delete link?'
                  : 'Delete ${ids.length} links?',
              message: 'These links will stop working for everyone. Saved copies and reports awaiting review will remain.',
              actions: const [
                AppDialogAction(label: 'Cancel', value: false),
                AppDialogAction(
                  label: 'Delete',
                  value: true,
                  isDestructive: true,
                ),
              ],
            ) ==
            true &&
        mounted) {
      await _refresh(delete: ids);
    }
  }

  String _date(DateTime date) =>
      '${MaterialLocalizations.of(context).formatMediumDate(date)} · ${TimeOfDay.fromDateTime(date).format(context)}';

  @override
  Widget build(BuildContext context) {
    final all = _selected.length == _links.length;
    final refresh = IconButton(
      onPressed: _busy ? null : () => _refresh(),
      tooltip: 'Refresh',
      icon: const Icon(Icons.refresh),
    );
    final entries = <Widget>[
      if (_busy) const LinearProgressIndicator(),
      if (_error case final message?) Text(message),
      if (!widget.noticesOnly)
        Text(
          'Moderation notices',
          style: Theme.of(context).textTheme.titleMedium,
        ),
      if (_inbox?.banned ?? false)
        const Text(
          'Voice sharing is suspended for this installation. Contact us to appeal.',
        ),
      if (!_busy && _error == null && (_inbox?.notices.isEmpty ?? true))
        const Text('No notices'),
      for (final notice in _inbox?.notices ?? <VoiceNotice>[])
        ListTile(
          title: Text(notice.message),
          subtitle: Text(
            [
              switch (notice.kind) {
                'map-warning' => 'Shared map warning',
                'suspended' => 'Under review',
                'dismiss' => 'Report dismissed',
                'remove' => 'Link removed',
                'warn' => 'Warning',
                'ban' => 'Sharing suspended',
                'unban' => 'Sharing restored',
                _ => 'Update',
              },
              if (notice.id case final id?) id.substring(0, 8),
              _date(notice.date),
            ].join(' · '),
          ),
        ),
      const VoiceContact(),
      if (!widget.noticesOnly) ...[
        const Divider(),
        Text(
          'Links created here',
          style: Theme.of(context).textTheme.titleMedium,
        ),
        const Text(
          'Links expire after 7 days. Delete them here to end sharing sooner. Deleting a voice from your phone keeps its links active.',
        ),
        if (_links.isNotEmpty)
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            children: [
              TextButton(
                onPressed: _busy
                    ? null
                    : () => setState(() {
                        if (all) {
                          _selected.clear();
                        } else {
                          _selected.addAll(_links.map((l) => l.id));
                        }
                      }),
                child: Text(all ? 'Deselect all' : 'Select all'),
              ),
              TextButton(
                onPressed: _busy || _selected.isEmpty ? null : _delete,
                child: Text('Delete selected (${_selected.length})'),
              ),
            ],
          ),
        for (final link in _links)
          CheckboxListTile(
            title: Text(link.name),
            subtitle: Text('${link.id.substring(0, 8)} · ${_date(link.date)}'),
            value: _selected.contains(link.id),
            onChanged: _busy
                ? null
                : (checked) => setState(() {
                    if (checked == true) {
                      _selected.add(link.id);
                    } else {
                      _selected.remove(link.id);
                    }
                  }),
          ),
        if (!_busy && _links.isEmpty)
          const Text('No shared links on this device.'),
      ],
    ];
    if (widget.noticesOnly) {
      return SharedSheet(
        title: 'Moderation notices',
        actions: [refresh],
        slivers: [
          SliverPadding(
            padding: const EdgeInsets.all(16),
            sliver: SliverList.list(children: entries),
          ),
        ],
      );
    }
    return Scaffold(
      appBar: AppBar(title: const Text('My shared links'), actions: [refresh]),
      body: SafeArea(
        child: ListView(padding: const EdgeInsets.all(16), children: entries),
      ),
    );
  }
}
