import 'package:material_ui/material_ui.dart';

import 'common.dart';
import 'forms.dart';
import 'list_picker.dart';
import 'model.dart';

Future<void> createSharedList(
  BuildContext context,
  SharedMap map,
  String? parent,
) async {
  final values = await editFields(
    context,
    title: 'New list',
    accept: 'Create',
    detail: 'Everyone on this map can see this list.',
    fields: const [Entry('List name')],
  );
  if (values == null || !context.mounted) return;
  await perform(context, map.id, {
    'action': 'create_list',
    'name': values.single,
    'parent': ?parent,
  });
}

class SharedListTile extends StatelessWidget {
  const SharedListTile(
    this.map,
    this.list, {
    super.key,
    this.onTap,
    this.trailing,
  });

  final SharedMap map;
  final SharedList list;
  final VoidCallback? onTap;
  final Widget? trailing;

  @override
  Widget build(BuildContext context) {
    final children = map.listsIn(list.id).length;
    final places = map.placesIn(list.id).length;
    final summary = [
      if (children > 0) children == 1 ? '1 list' : '$children lists',
      places == 1 ? '1 place' : '$places places',
    ];
    return ListTile(
      leading: Icon(
        Icons.folder_rounded,
        color: Theme.of(context).colorScheme.primary,
      ),
      title: Text(list.name, maxLines: 2, overflow: TextOverflow.ellipsis),
      subtitle: Text(
        onTap == null ? map.pathLabel(list.parent) : summary.join(' · '),
        maxLines: 2,
        overflow: TextOverflow.ellipsis,
      ),
      onTap: onTap,
      trailing:
          trailing ?? (onTap == null ? null : const Icon(Icons.chevron_right)),
    );
  }
}

/// Actions apply to the open list only. Ancestors and child rows lead to
/// their own pages, each with one menu.
class SharedListMenu extends StatelessWidget {
  const SharedListMenu(this.map, this.list, {super.key});
  final SharedMap map;
  final SharedList list;

  Future<void> _rename(BuildContext context) async {
    final values = await editFields(
      context,
      title: 'Rename list',
      accept: 'Save',
      fields: [Entry('List name', initial: list.title?.text ?? '')],
    );
    if (values == null || !context.mounted) return;
    await perform(context, map.id, {
      'action': 'rename_list',
      'id': list.id,
      'expected_op': ?list.title?.op,
      'name': values.single,
    });
  }

  Future<void> _move(BuildContext context) async {
    final chosen = await chooseSharedList(context, map, movingList: list.id);
    if (chosen == null || !context.mounted) return;
    await perform(context, map.id, {
      'action': 'move_list',
      'id': list.id,
      'parent': chosen.id,
    });
  }

  Future<void> _delete(BuildContext context) async {
    Future<bool> confirmDeletion() => confirm(
      context,
      'Delete this list?',
      'This deletes the list, all lists inside it and their places and notes for everyone. Copies elsewhere will stay.',
      'Delete list',
    );
    if (!await confirmDeletion() || !context.mounted) return;
    // A checkout can take long enough for another editor to move an
    // entire subtree into this list. Never replay a destructive decision.
    final saved = await perform(context, map.id, {
      'action': 'delete_list',
      'id': list.id,
    }, confirmRetry: confirmDeletion);
    if (saved != null && context.mounted) {
      finishSharedSheet(context);
    }
  }

  @override
  Widget build(BuildContext context) {
    if (!map.canEdit && list.title == null) return const SizedBox.shrink();
    return PopupMenuButton<VoidCallback>(
      useRootNavigator: true,
      tooltip: 'List options',
      onSelected: (callback) {
        if (context.mounted) callback();
      },
      itemBuilder: (_) => [
        if (map.canEdit) ...[
          PopupMenuItem(
            value: () => _rename(context),
            child: const Text('Rename list'),
          ),
          PopupMenuItem(
            value: () => _move(context),
            child: const Text('Move list'),
          ),
          PopupMenuItem(
            value: () => _delete(context),
            child: const Text('Delete list'),
          ),
        ],
        if (list.title case final title?)
          PopupMenuItem(
            value: () =>
                reportActivity(context, map.id, title.op, 'Report list'),
            child: const Text('Report list'),
          ),
      ],
    );
  }
}
