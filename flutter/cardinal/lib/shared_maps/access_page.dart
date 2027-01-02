import 'package:flutter/services.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import 'common.dart';
import 'controller.dart';
import 'model.dart';
import 'profile_ui.dart';
import 'share_map.dart';

/// A group of faces on the map card leads straight to the membership and
/// invitation controls, including any requests waiting for an editor.
class MapPeopleTile extends StatelessWidget {
  const MapPeopleTile(this.map, {super.key, this.inline = false});
  final SharedMap map;
  final bool inline;

  @override
  Widget build(BuildContext context) {
    final requests = map.requests.length;
    final count = map.members.length;
    final summary = [
      count == 1 ? '1 member' : '$count members',
      if (requests > 0) requests == 1 ? '1 request' : '$requests requests',
    ].join(' · ');
    final theme = Theme.of(context);
    final style = requests > 0
        ? theme.textTheme.labelLarge?.copyWith(color: theme.colorScheme.primary)
        : theme.textTheme.bodyMedium;
    void open() => context.push<void>('${sharedMapLocation(map.id)}/people');
    if (inline) {
      return InkWell(
        onTap: open,
        child: Padding(
          padding: const EdgeInsetsDirectional.fromSTEB(12, 8, 4, 8),
          child: Row(
            children: [
              Semantics(
                label: summary,
                child: Badge.count(
                  count: requests,
                  isLabelVisible: requests > 0,
                  child: MemberAvatars(map, limit: 2),
                ),
              ),
              SizedBox(width: requests == 0 ? 8 : 16),
              Expanded(
                child: Text(
                  'People and sharing',
                  style: theme.textTheme.labelLarge,
                ),
              ),
            ],
          ),
        ),
      );
    }
    return ListTile(
      leading: MemberAvatars(map),
      title: Text(summary, style: style),
      trailing: const Icon(Icons.chevron_right),
      onTap: open,
    );
  }
}

class MapAccessPage extends StatelessWidget {
  const MapAccessPage({super.key, required this.id});
  final String id;

  Future<void> _copy(BuildContext context, MapInvitation link) async {
    final maps = SharedMapsScope.maybeRead(context)!;
    if (!await agreeToMapRules(context)) return;
    try {
      final uri = await maps.link(id, link.id);
      if (!context.mounted) return;
      await Clipboard.setData(ClipboardData(text: uri.toString()));
      if (context.mounted) message(context, 'Link copied.');
    } on Object {
      if (context.mounted) message(context, 'Couldn’t copy this link.');
    }
  }

  Future<void> _reset(BuildContext context, MapInvitation link) async {
    if (!await confirm(
          context,
          'Reset invitation link?',
          'The old link will stop working and pending requests will be cleared. Current members keep access.',
          'Reset link',
        ) ||
        !context.mounted) {
      return;
    }
    final maps = SharedMapsScope.maybeRead(context)!;
    final saved = await perform(context, id, {
      'action': 'reset_link',
      'invite': link.id,
    });
    if (saved == null || !context.mounted) return;
    final current = maps.find(id)?.link;
    if (current == null) return;
    message(
      context,
      current.pending
          ? 'The old link will stop working when the map syncs.'
          : 'Link reset. Share the new link to invite people.',
    );
  }

  static const _editorPermissions =
      'Editors can edit or delete the map, invite people, change roles, and remove members (including you).';

  Future<void> _decision(BuildContext context, MapAccessRequest request) async {
    final decision = await showDialog<String>(
      context: context,
      builder: (context) {
        final maps = SharedMapsScope.of(context);
        final map = maps.find(id);
        if (map == null ||
            !map.canManage ||
            !map.requests.any(
              (current) =>
                  current.op == request.op &&
                  current.author == request.author &&
                  current.profile.encoded == request.profile.encoded,
            )) {
          return AlertDialog(
            title: const Text('Request no longer available'),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(context),
                child: const Text('Close'),
              ),
            ],
          );
        }
        const actionStyle = ButtonStyle(
          padding: WidgetStatePropertyAll(
            EdgeInsets.symmetric(horizontal: 16, vertical: 8),
          ),
        );
        return SimpleDialog(
          title: const Text('Review access request'),
          insetPadding: const EdgeInsets.all(24),
          contentPadding: const EdgeInsets.fromLTRB(24, 12, 24, 20),
          children: [
            RequestIdentity(request.profile, request.op),
            if (maps.showNameWarning && request.profile.name.isNotEmpty) ...[
              const SizedBox(height: 4),
              const NameWarning(),
            ],
            const SizedBox(height: 12),
            const Text('Check this code with the person who asked to join.'),
            const SizedBox(height: 12),
            const Text(_editorPermissions),
            const SizedBox(height: 16),
            for (final role in MapRole.values) ...[
              FilledButton.icon(
                style: actionStyle,
                onPressed: () => Navigator.pop(context, role.name),
                icon: Icon(switch (role) {
                  MapRole.viewer => Icons.visibility_outlined,
                  MapRole.admin => Icons.edit_outlined,
                }),
                label: Text(
                  'Approve as ${role.label}',
                  textAlign: TextAlign.center,
                ),
              ),
              const SizedBox(height: 4),
            ],
            OutlinedButton(
              style: actionStyle,
              onPressed: () => Navigator.pop(context, 'decline'),
              child: const Text('Decline'),
            ),
            const SizedBox(height: 8),
            Wrap(
              alignment: WrapAlignment.center,
              spacing: 8,
              runSpacing: 4,
              children: [
                OutlinedButton(
                  style: actionStyle,
                  onPressed: () => Navigator.pop(context, 'block'),
                  child: const Text('Block'),
                ),
                OutlinedButton(
                  style: actionStyle,
                  onPressed: () => Navigator.pop(context, 'report'),
                  child: const Text(
                    'Report request',
                    textAlign: TextAlign.center,
                  ),
                ),
              ],
            ),
          ],
        );
      },
    );
    if (decision == null || !context.mounted) return;
    if (decision == 'block') return block(context, request.author);
    if (decision == 'report') {
      return reportActivity(context, id, request.op, 'Report request');
    }
    await perform(context, id, {
      'action': decision == 'decline' ? 'decline' : 'approve',
      'request': request.op,
      if (decision != 'decline') 'role': decision,
    });
  }

  Future<void> _role(
    BuildContext context,
    MapMember member,
    MapRole role,
  ) async {
    if (!await confirm(
          context,
          'Change this member to ${role.label}?',
          role == MapRole.admin
              ? _editorPermissions
              : 'This person will only be able to view the map. '
                    'If they created the current link, it will stop working and pending requests will be cleared.',
          'Change role',
        ) ||
        !context.mounted) {
      return;
    }
    await perform(context, id, {
      'action': 'set_role',
      'target': member.author,
      'expected_op': member.op,
      'role': role.name,
    });
  }

  Future<void> _remove(BuildContext context, MapMember member) async {
    if (await confirm(
          context,
          'Remove this member?',
          'This member will lose access to new changes once the removal syncs. They can request access again if they have a working link.',
          'Remove member',
        ) &&
        context.mounted) {
      await perform(context, id, {
        'action': 'remove',
        'target': member.author,
        'expected_op': member.op,
      });
    }
  }

  Future<void> _leave(BuildContext context) async {
    if (!await confirm(
          context,
          'Leave this map?',
          'You’ll lose access to this map. If you created the current invitation link, it will stop working.',
          'Leave map',
        ) ||
        !context.mounted) {
      return;
    }
    final saved = await perform(context, id, {'action': 'leave'});
    if (saved != null && context.mounted) finishSharedSheet(context);
  }

  Widget _member(
    BuildContext context,
    SharedMap map,
    MapMember member,
    String? identity,
  ) {
    final me = member.author == identity;
    final role = member.role == MapRole.admin ? MapRole.viewer : MapRole.admin;
    return ExpansionTile(
      key: ValueKey(member.author),
      leading: MapAvatar(member.profile.emoji, blocked: member.blocked),
      title: Text(
        memberByline(member, identity),
        style: Theme.of(context).textTheme.titleMedium
            ?.copyWith(fontWeight: FontWeight.w600),
        maxLines: 2,
        overflow: TextOverflow.ellipsis,
      ),
      subtitle: Text(
        '${member.role.label}${member.leaving ? ' · Leaving' : ''}',
      ),
      children: [
        if (me)
          ListTile(
            leading: const Icon(Icons.edit_outlined),
            title: const Text('Edit profile'),
            onTap: () => editProfile(context),
          ),
        if (!me &&
            !member.leaving &&
            map.canManage &&
            (!member.blocked || role == MapRole.viewer))
          ListTile(
            title: Text('Make ${role.label.toLowerCase()}'),
            onTap: () => _role(context, member, role),
          ),
        if (!me)
          ListTile(
            leading: const Icon(Icons.flag_outlined),
            title: const Text('Report'),
            onTap: () =>
                reportActivity(context, id, member.op, 'Report member'),
          ),
        if (!me && !member.blocked)
          ListTile(
            leading: const Icon(Icons.block),
            title: const Text('Block'),
            onTap: () => block(context, member.author),
          ),
        if (!me && map.canManage && !member.leaving)
          ListTile(
            leading: const Icon(Icons.person_remove_outlined),
            title: const Text('Remove member'),
            onTap: () => _remove(context, member),
          ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final maps = SharedMapsScope.of(context);
    final map = maps.find(id);
    return SharedSheet(
      title: 'People and sharing',
      actions: [SyncButton(map: id)],
      slivers: [
        if (map == null || !map.joined)
          const SharedSheetMessage('This map is unavailable.')
        else
          SliverList.list(
            children: [
              SyncStatus(map: map),
              MapHeading(
                map,
                trailing: map.canManage ? ShareMapButton(id) : null,
              ),
              if (map.canManage) ...[
                if (map.link case final link?)
                  if (link.pending)
                    const ListTile(
                      leading: Icon(Icons.sync),
                      title: Text('Updating invitation link…'),
                      subtitle: Text('Changes take effect after sync.'),
                    )
                  else
                    Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 16),
                      child: Wrap(
                        spacing: 8,
                        children: [
                          TextButton.icon(
                            onPressed: () => _copy(context, link),
                            icon: const Icon(Icons.copy_outlined),
                            label: const Text('Copy link'),
                          ),
                          TextButton.icon(
                            onPressed: () => _reset(context, link),
                            icon: const Icon(Icons.refresh),
                            label: const Text('Reset link'),
                          ),
                        ],
                      ),
                    ),
                if (map.requests.isNotEmpty) ...[
                  const Divider(),
                  const ListTile(
                    title: Text('Requests'),
                    subtitle: Text(
                      'Match the code with the person who asked to join.',
                    ),
                  ),
                  for (final request in map.requests)
                    RequestIdentity(
                      request.profile,
                      request.op,
                      onReview: () => _decision(context, request),
                    ),
                ],
              ],
              const Divider(),
              const ListTile(
                title: Text('Members'),
                subtitle: Text('Tap a member for options.'),
              ),
              for (final member in map.members)
                _member(context, map, member, maps.identity),
              if (maps.canDiscardDraft(map) || map.members.length > 1) ...[
                const Divider(),
                if (maps.canDiscardDraft(map))
                  DiscardDraftTile(id: id, closePage: true)
                else if (map.canLeave)
                  ListTile(
                    leading: const Icon(Icons.logout),
                    title: const Text('Leave map'),
                    onTap: () => _leave(context),
                  )
                else
                  const ListTile(
                    title: Text(
                      'Make another member an editor before leaving.',
                    ),
                  ),
              ],
              const SizedBox(height: 24),
            ],
          ),
      ],
    );
  }
}
