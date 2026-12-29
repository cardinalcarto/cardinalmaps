import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../speech/voice_moderation.dart';
import 'access_page.dart';
import 'common.dart';
import 'controller.dart';
import 'forms.dart';
import 'link.dart';
import 'model.dart';
import 'share_map.dart';
import 'profile_ui.dart';

/// The top-level sliver in My Maps. Shared maps stay outside the private
/// reorderable tree, with one rule at the boundary.
class SharedMapsEntry extends StatelessWidget {
  const SharedMapsEntry({super.key, required this.hasSavedItems});
  final bool hasSavedItems;

  @override
  Widget build(BuildContext context) {
    final maps = SharedMapsScope.of(context);
    if (!maps.enabled) return const SliverToBoxAdapter();
    final requests = maps.maps.fold(0, (n, map) => n + map.requests.length);
    return SliverToBoxAdapter(
      child: Column(
        children: [
          ListTile(
            leading: const Icon(Icons.group_outlined),
            title: const Text('Shared maps'),
            subtitle: Text(
              requests == 0
                  ? 'Create, join or manage a map'
                  : '$requests pending ${requests == 1 ? 'request' : 'requests'}',
            ),
            trailing: const Icon(Icons.chevron_right),
            onTap: () => context.push<void>(sharedMapsLocation),
          ),
          if (hasSavedItems)
            const Divider(height: 16, indent: 16, endIndent: 16),
        ],
      ),
    );
  }
}

Future<String?> createSharedMap(BuildContext context) async {
  final data = await editFields(
    context,
    title: 'Create shared map',
    accept: 'Create',
    detail: 'Everyone on this map can see the places you share. Editors can invite people and manage access.',
    fields: const [Entry('Map name')],
  );
  if (data == null || !context.mounted) return null;
  return perform(context, '', {'action': 'create', 'title': data[0]});
}

class SharedMapsPage extends StatelessWidget {
  const SharedMapsPage({super.key});

  Future<void> _new(BuildContext context) async {
    final id = await createSharedMap(context);
    if (id != null &&
        context.mounted &&
        ModalRoute.isCurrentOf(context) == true) {
      await context.push<void>(sharedMapLocation(id));
    }
  }

  Future<void> _paste(BuildContext context) async {
    final values = await editFields(
      context,
      title: 'Join with a link',
      accept: 'Review',
      fields: const [Entry('Invitation link', secret: true, limit: 768)],
    );
    if (values == null || !context.mounted) return;
    final link = SharedMapLink.fromPaste(values.single);
    await openScreen<void>(context, JoinMapPage(link: link));
  }

  @override
  Widget build(BuildContext context) {
    final maps = SharedMapsScope.of(context);
    // Delivery gives peers the same loss-of-access response for deletion
    // and removal. Avoid leaving an anonymous empty card in either case,
    // but keep drafts, unconfirmed changes and report outcomes reachable.
    final entries = maps.maps.where(
      (map) => switch (map.status) {
        MapStatus.closed => map.failedReports > 0,
        MapStatus.removed =>
          map.needsDismissal || map.discarded || map.reports > 0,
        _ => true,
      },
    );
    return SharedSheet(
      title: 'Shared maps',
      actions: [
        if (maps.enabled && !maps.readFailed) const ProfileTile(),
        const SyncButton(),
      ],
      slivers: [
        SliverList.list(
          children: [
            const SyncStatus(),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 4),
              child: Wrap(
                spacing: 12,
                runSpacing: 8,
                children: [
                  FilledButton.icon(
                    onPressed: maps.readFailed || !maps.enabled
                        ? null
                        : () => _new(context),
                    icon: const Icon(Icons.add),
                    label: const Text('New map'),
                  ),
                  OutlinedButton.icon(
                    onPressed: maps.readFailed || !maps.available
                        ? null
                        : () => _paste(context),
                    icon: const Icon(Icons.link),
                    label: const Text('Join with link'),
                  ),
                ],
              ),
            ),
            if (entries.isEmpty && !maps.readFailed)
              Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 28,
                  vertical: 32,
                ),
                child: Column(
                  children: [
                    const Icon(Icons.travel_explore_rounded, size: 56),
                    const SizedBox(height: 16),
                    Text(
                      'Plan a trip together',
                      style: Theme.of(context).textTheme.titleLarge,
                      textAlign: TextAlign.center,
                    ),
                    const SizedBox(height: 8),
                    const Text(
                      'Collect places with friends on an end-to-end encrypted map. Your saved places stay private until you add them.',
                      textAlign: TextAlign.center,
                    ),
                  ],
                ),
              ),
            for (final map in entries)
              Card.filled(
                margin: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
                clipBehavior: Clip.antiAlias,
                child: Column(
                  children: [
                    MapHeading(
                      map,
                      trailing: map.canManage
                          ? ShareMapButton(map.id, compact: true)
                          : null,
                      subtitle: [
                        if (map.syncs && maps.needsConnection(map.id))
                          'Sync is off',
                        mapSummary(map),
                        if (map.failedReports > 0 &&
                            map.status != MapStatus.removed)
                          reportFailure(map.failedReports)
                        else if (map.needsDismissal)
                          'Review pending work',
                      ].join(' · '),
                      onTap: () =>
                          context.push<void>(sharedMapLocation(map.id)),
                    ),
                    if (map.joined) MapPeopleTile(map),
                  ],
                ),
              ),
            const ModerationNoticesTile(),
          ],
        ),
        const SliverToBoxAdapter(child: SizedBox(height: 24)),
      ],
    );
  }
}

/// Merely opening the invitation must not send the installation ID or apply
/// for membership. A manual confirmation is required even for direct links.
class JoinMapPage extends StatefulWidget {
  const JoinMapPage({super.key, required this.link});
  final SharedMapLink? link;
  @override
  State<JoinMapPage> createState() => _JoinMapPageState();
}

class _JoinMapPageState extends State<JoinMapPage> {
  bool? _blocked;
  bool _busy = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _check();
  }

  Future<void> _check() async {
    final maps = SharedMapsScope.maybeRead(context);
    final link = widget.link;
    if (link == null || maps == null || !maps.available) return;
    try {
      await maps.start();
      final blocked = await maps.blocked(link.issuer);
      if (mounted) setState(() => _blocked = blocked);
    } on Object {
      if (mounted) setState(() => _error = 'Couldn’t check this invitation.');
    }
  }

  void _open(String id) {
    if (ModalRoute.isCurrentOf(context) == true) {
      context.pushReplacement(sharedMapLocation(id));
    } else {
      finishSharedSheet(context);
    }
  }

  Future<void> _join(SharedMapLink link) async {
    final maps = SharedMapsScope.maybeRead(context)!;
    if (maps.find(link.map)?.openBeforeJoining == true) {
      _open(link.map);
      return;
    }
    setState(() => _busy = true);
    final id = await perform(context, '', {
      'action': 'join',
      'fragment': link.fragment,
    });
    if (!mounted) return;
    setState(() => _busy = false);
    if (id != null) _open(id);
  }

  @override
  Widget build(BuildContext context) {
    final maps = SharedMapsScope.maybeOf(context);
    final link = widget.link;
    final existing = link == null ? null : maps?.find(link.map);
    return SharedSheet(
      title: 'Shared map invitation',
      preview: Padding(
        padding: const EdgeInsets.all(20),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (link == null)
              const Text('Invalid invitation. Ask an editor for a new link.')
            else if (maps == null || !maps.available || maps.readFailed)
              const Text('Shared maps are unavailable.')
            else if (_blocked == true)
              const Text('You blocked the person who made this link.')
            else if (_blocked == null && _error == null)
              const LinearProgressIndicator()
            else if (existing?.openBeforeJoining == true)
              FilledButton(
                onPressed: () => _open(link.map),
                child: Text(
                  existing!.needsDismissal ? 'Review pending work' : 'Open map',
                ),
              )
            else if (_blocked == false) ...[
              const SyncStatus(),
              const Text(
                'Editors will see your name and avatar when they review your request.',
              ),
              const SizedBox(height: 16),
              const ProfileTile(joining: true),
              const SizedBox(height: 18),
              FilledButton(
                onPressed: _busy ? null : () => _join(link),
                child: const Text('Request access'),
              ),
            ],
            if (_error case final error?) Text(error),
          ],
        ),
      ),
    );
  }
}
