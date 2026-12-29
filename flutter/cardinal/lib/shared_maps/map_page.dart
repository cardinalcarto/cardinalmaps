import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../store/store.dart';
import 'access_page.dart';
import 'common.dart';
import 'controller.dart';
import 'forms.dart';
import 'lists.dart';
import 'model.dart';
import 'share_map.dart';
import 'open_place.dart';
import 'place_editor.dart';
import 'place_menu.dart';
import 'profile_ui.dart';
import 'report_map.dart';
import 'visibility.dart';

class SharedMapPage extends StatelessWidget {
  const SharedMapPage({super.key, required this.id, this.listId});
  final String id;
  final String? listId;

  Future<void> _rename(BuildContext context, SharedMap map) async {
    final values = await editFields(
      context,
      title: 'Rename map',
      accept: 'Save',
      fields: [Entry('Map name', initial: map.title?.text ?? '')],
    );
    if (values == null || !context.mounted) return;
    await perform(context, id, {
      'action': 'rename',
      'title': values.single,
      'expected_op': ?map.title?.op,
    });
  }

  Future<void> _addSaved(
    BuildContext context,
    SharedMap map, {
    bool list = false,
  }) async {
    final places = await openScreen<List<Place>>(
      context,
      SavedPlacePicker(list: list),
    );
    if (places == null || !context.mounted) return;
    if (list) {
      await openScreen<void>(
        context,
        ReviewSavedList(mapId: id, listId: listId, places: places),
      );
    } else {
      await addPlace(context, map, place: places.single, listId: listId);
    }
  }

  Future<void> _delete(BuildContext context, SharedMap map) async {
    final name = map.title?.text ?? 'Shared map';
    if (!await confirm(
          context,
          'Delete map for everyone?',
          '$name and all its lists, places and notes will be permanently deleted.',
          'Delete map',
          destructive: true,
        ) ||
        !context.mounted) {
      return;
    }
    final current = SharedMapsScope.maybeRead(context)?.find(id);
    if (current == null || !current.canManage || !current.canClose) {
      message(context, 'You can no longer delete this map.');
      return;
    }
    final saved = await perform(context, id, {'action': 'close'});
    if (saved != null && context.mounted) finishSharedSheet(context);
  }

  Future<void> _dismiss(BuildContext context, SharedMap map) async {
    if (map.status == MapStatus.removed && map.needsDismissal) {
      final accepted = await confirm(
        context,
        'Dismiss this map?',
        'This deletes any local drafts and report status. Pending reports will stop retrying.',
        'Delete and dismiss',
      );
      if (!accepted || !context.mounted) return;
    }
    final done = await perform(context, id, {'action': 'forget'});
    if (done != null && context.mounted) finishSharedSheet(context);
  }

  Widget _pending(BuildContext context, SharedMaps maps, SharedMap map) {
    final sent = map.reports - map.pending - map.failedReports;
    final header = <Widget>[
      if (map.syncs) SyncStatus(map: map),
      Text(mapSummary(map), style: Theme.of(context).textTheme.titleLarge),
      if (map.status == MapStatus.expired)
        const Text('Open the invitation to request access again.'),
      if (map.status == MapStatus.conflict)
        const Text('Try opening the invitation again later.'),
      if (!map.syncs &&
          map.status != MapStatus.removed &&
          map.failedReports > 0)
        Text(reportFailure(map.failedReports)),
      if (map.status == MapStatus.removed) ...[
        if (map.reports > 0)
          ListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Reports'),
            subtitle: Text(
              [
                if (sent > 0) '$sent sent',
                if (map.pending > 0) '${map.pending} pending',
                if (map.failedReports > 0)
                  '${map.failedReports} couldn’t be sent',
              ].join(' · '),
            ),
          ),
        if (map.discarded)
          const Text(
            'Some changes couldn’t be confirmed before you lost access.',
          ),
        if (map.draftTitle != null ||
            map.draftPlaces.isNotEmpty ||
            map.draftLists.isNotEmpty) ...[
          const SizedBox(height: 16),
          const Text(
            'Your drafts are saved only on this device. Select text to copy anything you want to keep before dismissing this map.',
          ),
          if (map.draftTitle case final title?) ...[
            const SizedBox(height: 16),
            SelectableText(
              title,
              style: Theme.of(context).textTheme.titleMedium,
            ),
          ],
          if (map.draftLists.isNotEmpty) ...[
            const SizedBox(height: 16),
            Text('List names', style: Theme.of(context).textTheme.titleSmall),
            SelectableText(map.draftLists.join('\n')),
          ],
        ],
      ],
      if (map.status == MapStatus.joining) ...[
        const SizedBox(height: 16),
        if (!map.cancelling && map.requestId != null) ...[
          if (map.requestProfile.name.isEmpty)
            SelectableText(
              requestCode(map.requestId!),
              style: Theme.of(context).textTheme.headlineSmall,
            )
          else
            RequestIdentity(map.requestProfile, map.requestId!),
          const Text(
            'Share this request code with an editor so they can confirm it’s you.',
          ),
          const SizedBox(height: 16),
        ],
        if (!map.cancelling)
          OutlinedButton(
            onPressed: () => perform(context, id, {'action': 'cancel'}),
            child: const Text('Cancel request'),
          ),
      ],
      if (maps.canDiscardDraft(map)) DiscardDraftTile(id: id),
    ];
    return SliverPadding(
      padding: const EdgeInsets.all(20),
      sliver: SliverList.builder(
        itemCount: header.length + map.draftPlaces.length,
        itemBuilder: (context, i) => i < header.length
            ? header[i]
            : Padding(
                padding: const EdgeInsets.symmetric(vertical: 12),
                child: SelectableText(map.draftPlaces[i - header.length]),
              ),
      ),
    );
  }

  Widget _addButton(BuildContext context, SharedMap map) =>
      PopupMenuButton<VoidCallback>(
        useRootNavigator: true,
        tooltip: listId == null ? 'Add to map' : 'Add to list',
        icon: const Icon(Icons.add),
        onSelected: (action) {
          if (context.mounted) action();
        },
        itemBuilder: (_) => [
          PopupMenuItem(
            value: () => createSharedList(context, map, listId),
            child: const Text('New list'),
          ),
          PopupMenuItem(
            value: () => _addSaved(context, map),
            child: const Text('Add saved place'),
          ),
          PopupMenuItem(
            value: () => _addSaved(context, map, list: true),
            child: const Text('Add saved list'),
          ),
        ],
      );

  @override
  Widget build(BuildContext context) {
    final maps = SharedMapsScope.of(context);
    final map = maps.find(id);
    final lists = map?.listsIn(listId) ?? const <SharedList>[];
    final places = map?.placesIn(listId) ?? const <SharedPlace>[];
    final current = map?.list(listId);
    final missing = listId != null && current == null;
    final largeText = MediaQuery.textScalerOf(context).scale(14) > 18;
    return SharedSheet(
      title: missing
          ? 'Shared list'
          : current?.name ?? map?.title?.text ?? 'Shared map',
      subtitle: map == null || !map.joined || missing
          ? null
          : current == null
          ? mapSummary(map)
          : map.pathLabel(current.parent),
      actions: [
        if (map != null && map.canEdit && !missing) _addButton(context, map),
        if (map != null && map.canManage && !missing)
          ShareMapButton(id, compact: true),
        if (map != null && map.syncs && (!map.joined || missing))
          SyncButton(map: id),
        if (map != null && map.joined && !missing)
          if (map.list(listId) case final list?)
            SharedListMenu(map, list)
          else
            PopupMenuButton<VoidCallback>(
              useRootNavigator: true,
              tooltip: 'Map options',
              onSelected: (action) {
                if (context.mounted) action();
              },
              itemBuilder: (_) => [
                if (map.canEdit)
                  PopupMenuItem(
                    value: () => _rename(context, map),
                    child: const Text('Rename map'),
                  ),
                PopupMenuItem(
                  value: () => reportMap(context, id),
                  child: const Text('Report map'),
                ),
                if (map.canManage &&
                    map.canClose &&
                    !maps.canDiscardDraft(map)) ...[
                  const PopupMenuDivider(),
                  PopupMenuItem(
                    value: () => _delete(context, map),
                    child: Text(
                      'Delete map',
                      style: TextStyle(
                        color: Theme.of(context).colorScheme.error,
                      ),
                    ),
                  ),
                ],
              ],
            ),
        if (map != null &&
            !map.status.syncs &&
            map.status != MapStatus.unavailable)
          TextButton(
            onPressed: () => _dismiss(context, map),
            child: const Text('Dismiss'),
          ),
      ],
      slivers: [
        if (map == null)
          const SharedSheetMessage('Map unavailable')
        else if (!map.joined)
          _pending(context, maps, map)
        else if (missing)
          const SharedSheetMessage('This list is no longer available.')
        else ...[
          SliverToBoxAdapter(child: SyncStatus(map: map)),
          if (current == null && largeText)
            SliverToBoxAdapter(child: MapPeopleTile(map, inline: true)),
          SliverToBoxAdapter(
            child: Row(
              children: [
                if (current == null && !largeText)
                  Expanded(flex: 6, child: MapPeopleTile(map, inline: true)),
                Expanded(
                  flex: 5,
                  child: SharedVisibilityTile(map, list: current),
                ),
                if (map.syncs) SyncButton(map: id),
                const SizedBox(width: 8),
              ],
            ),
          ),
          const SliverToBoxAdapter(child: Divider(height: 1)),
          if (lists.isEmpty && places.isEmpty)
            SharedSheetMessage(
              map.canEdit
                  ? 'Tap + to add a saved place or list, or open a place on the map and choose “Add to shared map”.'
                  : 'No shared places yet.',
            ),
          SliverList.builder(
            itemCount: lists.length,
            itemBuilder: (context, i) {
              final list = lists[i];
              return SharedListTile(
                map,
                list,
                key: ValueKey(list.id),
                onTap: () =>
                    context.push<void>(sharedMapLocation(id, list: list.id)),
              );
            },
          ),
          SliverReorderableList(
            // A drag tracks an index. Cancel it if the remote order or
            // copy changes before drop, even when the count is unchanged.
            key: ValueKey(Object.hashAll(places.map((p) => (p.id, p.op)))),
            itemCount: places.length,
            onReorderItem: (from, to) {
              if (!map.canEdit || from == to) return;
              final reordered = [...places];
              final place = reordered.removeAt(from);
              perform(context, id, {
                'action': 'move',
                'id': place.id,
                'expected_op': place.op,
                if (listId != null) 'list': listId,
                'before': to < reordered.length ? reordered[to].id : null,
              });
            },
            itemBuilder: (context, i) {
              final place = places[i];
              final author = map.member(place.author);
              final theme = Theme.of(context);
              return ListTile(
                key: ValueKey(place.id),
                leading: map.canEdit
                    ? ReorderableDragStartListener(
                        index: i,
                        child: const Padding(
                          padding: EdgeInsets.symmetric(vertical: 10),
                          child: Icon(Icons.drag_handle),
                        ),
                      )
                    : const Icon(Icons.place_outlined),
                title: Text(
                  place.name,
                  style: theme.textTheme.titleMedium?.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                ),
                subtitle: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    if (place.note.isNotEmpty)
                      Text(
                        place.note,
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                      ),
                    Padding(
                      padding: const EdgeInsets.only(top: 4),
                      child: Row(
                        children: [
                          MapAvatar(author?.profile.emoji ?? '', size: 22),
                          const SizedBox(width: 6),
                          Expanded(
                            child: Text(
                              memberByline(author, maps.identity),
                              style: theme.textTheme.labelMedium?.copyWith(
                                color: theme.colorScheme.onSurfaceVariant,
                              ),
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ],
                ),
                trailing: SharedPlaceMenu(map, place),
                onTap: () =>
                    openSharedPlace(context, id, place.id, list: listId),
              );
            },
          ),
          const SliverToBoxAdapter(child: SizedBox(height: 44)),
        ],
      ],
    );
  }
}
