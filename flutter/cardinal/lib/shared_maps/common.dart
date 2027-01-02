import 'package:material_ui/material_ui.dart';

import '../premium/paywall.dart';
import '../premium/purchases.dart';
import '../saved/saved_feedback.dart';
import 'controller.dart';
import 'model.dart';
import 'sheet.dart';

export 'sheet.dart';

void message(BuildContext context, String text) =>
    showSheetMessage(context, text);

// A fresh reference for this request, unrelated to the installation ID.
String requestCode(String request) =>
    '${request.substring(0, 4)} ${request.substring(4, 8)}'.toUpperCase();

final _asking = Expando<bool>('shared map rules');

/// Only the action the user confirmed may proceed. A second tap while
/// reading or saving the decision must not submit another edit.
Future<bool> agreeToMapRules(BuildContext context) async {
  final maps = SharedMapsScope.maybeRead(context)!;
  if (_asking[maps] == true) return false;
  _asking[maps] = true;
  try {
    if (await maps.hasAcceptedRules()) return context.mounted;
    if (!context.mounted ||
        !await confirm(
          context,
          'Shared map rules',
          'Share only places, notes and profile details you have permission to share. '
              'Keep other people’s private information private.\n\n'
              'No impersonation, scams, harassment, threats, hate, sexual or exploitative content, '
              'or encouragement of violence. You can report abuse and block people on the map.',
          'I agree',
        )) {
      return false;
    }
    await maps.acceptRules();
    return context.mounted;
  } on Object {
    if (context.mounted) {
      message(context, 'Couldn’t save your agreement. Try again.');
    }
    return false;
  } finally {
    _asking[maps] = null;
  }
}

// Reporting, blocking, leaving and removing content must remain available.
const _contributions = {
  'create',
  'join',
  'rename',
  'create_list',
  'rename_list',
  'add',
  'update',
  'add_many',
};

Future<String?> perform(
  BuildContext context,
  String id,
  Fields action, {
  Future<bool> Function()? confirmRetry,
}) async {
  final maps = SharedMapsScope.maybeRead(context)!;
  if (_contributions.contains(action['action']) &&
      !await agreeToMapRules(context)) {
    return null;
  }
  try {
    final before = maps.find(id);
    final MapActionError limit;
    try {
      return await maps.act(id, action);
    } on MapActionError catch (error) {
      if (error == MapActionError.invalid) rethrow;
      limit = error;
    }

    await maps.entitlements.settled();
    if (!context.mounted) return null;
    final locked = !maps.entitlements.allows(PremiumFeature.sharedMaps);
    if (locked && !await _offerUpgrade(context, limit)) return null;
    if (!context.mounted) return null;

    // Sync runs while the store answers and during the dialog. Check the
    // real edit again before checkout if this map changed. It may now be
    // free or invalid. Never apply a destructive action to a changed list.
    final changed = before == null || await maps.changedSince(before);
    if (!context.mounted) return null;
    if (changed) {
      if (confirmRetry != null) {
        message(
          context,
          'This map changed. Review the list before deleting it.',
        );
        return null;
      }
      try {
        return await maps.act(id, action);
      } on MapActionError catch (current) {
        if (current != limit) rethrow;
      }
    }

    if (locked) {
      if (!context.mounted ||
          !await unlockPremium(context, PremiumFeature.sharedMaps)) {
        return null;
      }
      if (!context.mounted) return null;
      if (confirmRetry != null && !await confirmRetry()) return null;
    }
    // Sync can continue during checkout. Retry once with the original
    // request or revision so a stale edit still fails normally.
    if (!context.mounted) return null;
    return await maps.act(id, action);
  } on Object {
    if (context.mounted) {
      message(
        context,
        'Couldn’t save that change. Check your access and try again.',
      );
    }
    return null;
  }
}

Future<bool> _offerUpgrade(BuildContext context, MapActionError limit) {
  final grant = limit == MapActionError.grantAdmin;
  final detail = grant
      ? 'Giving someone Editor access requires Cardinal Premium. '
            'Viewer access is free.'
      : 'Editing a shared map with more than $freeSharedMapPlaces places '
            'requires Cardinal Premium. You can still delete places for free.';
  return confirm(
    context,
    grant ? 'Give Editor access' : 'Edit a larger map',
    '$detail\n\nStart a free trial if you’re eligible.',
    'Upgrade',
  );
}

Future<bool> confirm(
  BuildContext context,
  String title,
  String detail,
  String accept, {
  bool destructive = false,
}) async =>
    await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        scrollable: true,
        title: Text(title),
        content: Text(detail),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            style: destructive
                ? FilledButton.styleFrom(
                    backgroundColor: Theme.of(context).colorScheme.error,
                    foregroundColor: Theme.of(context).colorScheme.onError,
                  )
                : null,
            onPressed: () => Navigator.pop(context, true),
            child: Text(accept),
          ),
        ],
      ),
    ) ??
    false;

const unverified = "Display names aren't verified.";

class NameWarning extends StatelessWidget {
  const NameWarning({super.key});
  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        color: theme.colorScheme.surfaceContainer,
        borderRadius: BorderRadius.circular(14),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
        child: Row(
          children: [
            const Icon(Icons.info_outline, size: 18),
            const SizedBox(width: 8),
            Expanded(child: Text(unverified, style: theme.textTheme.bodySmall)),
          ],
        ),
      ),
    );
  }
}

class DiscardDraftTile extends StatelessWidget {
  const DiscardDraftTile({super.key, required this.id, this.closePage = false});
  final String id;
  final bool closePage;

  Future<void> _discard(BuildContext context) async {
    if (!await confirm(
          context,
          'Discard this draft?',
          'Delete all local content and pending changes without syncing. If setup previously reached a service, it may keep an empty map record.',
          'Discard draft',
        ) ||
        !context.mounted) {
      return;
    }
    final saved = await perform(context, id, {'action': 'discard_draft'});
    if (saved != null && closePage && context.mounted) {
      finishSharedSheet(context);
    }
  }

  @override
  Widget build(BuildContext context) => ListTile(
    leading: const Icon(Icons.delete_outline),
    title: const Text('Discard draft'),
    onTap: () => _discard(context),
  );
}

class SyncButton extends StatefulWidget {
  const SyncButton({super.key, this.map});
  final String? map;
  @override
  State<SyncButton> createState() => _SyncButtonState();
}

class _SyncButtonState extends State<SyncButton> {
  bool _busy = false;
  @override
  Widget build(BuildContext context) {
    final maps = SharedMapsScope.of(context);
    return IconButton(
      tooltip: 'Sync now',
      onPressed:
          _busy ||
              maps.paused ||
              !maps.available ||
              (widget.map != null && maps.needsConnection(widget.map!))
          ? null
          : () async {
              setState(() => _busy = true);
              try {
                await maps.sync(widget.map);
              } finally {
                if (mounted) setState(() => _busy = false);
              }
            },
      icon: _busy
          ? const SizedBox.square(
              dimension: 18,
              child: CircularProgressIndicator(strokeWidth: 2),
            )
          : const Icon(Icons.sync),
    );
  }
}

class SyncStatus extends StatelessWidget {
  const SyncStatus({super.key, this.map});
  final SharedMap? map;

  Future<void> _connect(
    BuildContext context,
    SharedMaps maps,
    SharedMap current,
  ) async {
    final reporting = current.status == MapStatus.removed;
    if (!reporting && (!await agreeToMapRules(context) || !context.mounted)) {
      return;
    }
    if (!await confirm(
          context,
          reporting ? 'Send pending reports?' : 'Enable sync for this map?',
          reporting
              ? 'Cardinal will send pending reports, including any explanations you wrote, to ${maps.destination}. Your drafts will stay on this device.'
              : 'Cardinal will send pending edits, requests, and reports to ${maps.destination}. Map content is encrypted. Moderators can read report reasons and any explanations you write.',
          'Enable sync',
        ) ||
        !context.mounted) {
      return;
    }
    try {
      await maps.enableSync(current.id);
    } on Object {
      if (context.mounted) message(context, 'Couldn’t enable sync.');
    }
  }

  @override
  Widget build(BuildContext context) {
    final maps = SharedMapsScope.of(context);
    final current = map;
    final connect =
        current != null &&
        current.syncs &&
        !maps.readFailed &&
        maps.needsConnection(current.id);
    final text = switch (maps) {
      _ when maps.readFailed => 'Couldn’t open the local shared map store.',
      _ when !maps.available =>
        'No delivery service is configured. Changes stay on this device.',
      _ when connect =>
        'Sync is off for this map. Changes stay on this device.',
      _ when current?.status == MapStatus.removed && maps.paused =>
        'Offline mode is on. Pending reports will retry when you go online.',
      _
          when current?.status == MapStatus.removed &&
              maps.hasError(current!.id) =>
        'Couldn’t send reports. Cardinal will retry automatically.',
      _ when current?.status == MapStatus.removed => null,
      _ when maps.paused =>
        'Offline mode is on. Changes will sync when you go online.',
      _ when current != null && maps.hasError(current.id) =>
        'Couldn’t sync. Saved changes will retry automatically.',
      _
          when current != null &&
              (current.pending > 0 || current.status == MapStatus.creating) =>
        'Changes waiting to sync',
      _ => null,
    };
    return Column(
      children: [
        if (text != null)
          ListTile(
            leading: const Icon(Icons.cloud_off_outlined),
            title: Text(text, style: Theme.of(context).textTheme.bodyMedium),
            subtitle: connect
                ? Align(
                    alignment: AlignmentDirectional.centerStart,
                    child: TextButton(
                      onPressed: () => _connect(context, maps, current),
                      child: const Text('Enable sync'),
                    ),
                  )
                : null,
          ),
        if (current != null &&
            (current.discarded || current.failedReports > 0) &&
            current.status != MapStatus.removed)
          ListTile(
            leading: const Icon(Icons.warning_amber),
            title: Text(
              [
                if (current.failedReports > 0)
                  reportFailure(current.failedReports),
                if (current.discarded) 'Some changes couldn’t be applied after this map or your access changed.',
              ].join('\n'),
            ),
            trailing: IconButton(
              tooltip: 'Dismiss',
              icon: const Icon(Icons.close),
              onPressed: () =>
                  perform(context, current.id, {'action': 'acknowledge'}),
            ),
          ),
      ],
    );
  }
}

const reportReasons = [
  ('offensive', 'Harassment or offensive content'),
  ('impersonation', 'Impersonation'),
  ('consent', 'Shared without permission'),
  ('other', 'Other'),
];

/// Member, list and request reports point to a specific signed operation.
Future<void> reportActivity(
  BuildContext context,
  String map,
  String op,
  String title,
) async {
  final reason = await showDialog<String>(
    context: context,
    builder: (context) => SimpleDialog(
      title: Text(title),
      children: [
        const Padding(
          padding: EdgeInsets.fromLTRB(24, 4, 24, 16),
          child: Text(
            'Cardinal receives the reason, time and identifiers for the map, activity and people involved. Names, places, notes and encryption keys stay private.',
          ),
        ),
        for (final (code, label) in reportReasons)
          SimpleDialogOption(
            onPressed: () => Navigator.pop(context, code),
            child: Text(label),
          ),
        SimpleDialogOption(
          onPressed: () => Navigator.pop(context),
          child: const Text('Cancel'),
        ),
      ],
    ),
  );
  if (reason == null || !context.mounted) return;
  final saved = await perform(context, map, {
    'action': 'report',
    'op': op,
    'reason': reason,
  });
  if (saved != null && context.mounted) {
    message(context, 'Report queued for delivery.');
  }
}

Future<void> block(BuildContext context, String id) async {
  final maps = SharedMapsScope.maybeRead(context)!;
  if (!await confirm(
    context,
    'Block this person?',
    'Hide their display name and items they last edited. Block new interactions and their voice and map links on this device. They can still read shared maps they belong to and keep their current permissions.',
    'Block',
  )) {
    return;
  }
  try {
    await maps.block(id);
    if (context.mounted) message(context, 'Blocked on this device.');
  } on Object {
    if (context.mounted) message(context, 'Couldn’t save this block.');
  }
}

class SharedMapIcon extends StatelessWidget {
  const SharedMapIcon(this.map, {super.key});
  final SharedMap map;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final pairs = [
      (colors.primaryContainer, colors.onPrimaryContainer),
      (colors.secondaryContainer, colors.onSecondaryContainer),
      (colors.tertiaryContainer, colors.onTertiaryContainer),
    ];
    final (fill, ink) = pairs[map.id.hashCode % pairs.length];
    return DecoratedBox(
      decoration: BoxDecoration(
        color: fill,
        borderRadius: BorderRadius.circular(14),
      ),
      child: SizedBox.square(
        dimension: 42,
        child: Icon(
          map.status == MapStatus.joining
              ? Icons.hourglass_top_rounded
              : Icons.map_outlined,
          color: ink,
        ),
      ),
    );
  }
}

class MapHeading extends StatelessWidget {
  const MapHeading(
    this.map, {
    super.key,
    this.onTap,
    this.subtitle,
    this.trailing,
  });
  final SharedMap map;
  final VoidCallback? onTap;
  final String? subtitle;
  final Widget? trailing;

  @override
  Widget build(BuildContext context) => ListTile(
    leading: SharedMapIcon(map),
    title: Text(
      map.title?.text ?? 'Shared map',
      style: Theme.of(context).textTheme.titleMedium
          ?.copyWith(fontWeight: FontWeight.w600),
      maxLines: 2,
      overflow: TextOverflow.ellipsis,
    ),
    subtitle: subtitle == null ? null : Text(subtitle!),
    onTap: onTap,
    trailing: trailing,
  );
}

String reportFailure(int count) => count == 1
    ? 'Your report couldn’t be sent.'
    : '$count reports couldn’t be sent.';

String mapSummary(SharedMap map) => switch (map.status) {
  MapStatus.creating || MapStatus.active => [
    map.role!.label,
    map.places.length == 1 ? '1 place' : '${map.places.length} places',
    if (map.lists.isNotEmpty)
      map.lists.length == 1 ? '1 list' : '${map.lists.length} lists',
  ].join(' · '),
  MapStatus.joining when map.cancelling => 'Cancelling request…',
  MapStatus.joining when !map.sent => 'Waiting to send',
  MapStatus.joining => 'Access requested',
  MapStatus.leaving => 'Waiting to leave',
  MapStatus.deleting => 'Waiting to delete',
  MapStatus.declined => 'Request declined',
  MapStatus.conflict => 'Couldn’t request access',
  MapStatus.expired => 'Request expired',
  MapStatus.revoked => 'This invitation is no longer valid',
  MapStatus.removed => 'You no longer have access',
  MapStatus.left => 'You left this map',
  MapStatus.cancelled => 'Request cancelled',
  MapStatus.closed => 'Map deleted',
  MapStatus.unavailable => 'Couldn’t open this map',
};
