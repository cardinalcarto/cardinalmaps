import 'package:material_ui/material_ui.dart';

import 'common.dart';
import 'controller.dart';
import 'list_picker.dart';
import 'model.dart';
import 'place_editor.dart';
import 'report_map.dart';
import 'visibility.dart';

/// The same edit, block and reporting controls are available in the list
/// and on every individual review in a place sheet.
class SharedPlaceMenu extends StatelessWidget {
  const SharedPlaceMenu(this.map, this.place, {super.key});
  final SharedMap map;
  final SharedPlace place;

  Future<void> _remove(BuildContext context) async {
    if (!await confirm(
          context,
          'Remove this place?',
          'Remove this copy and its note for everyone. Copies in other lists will stay.',
          'Remove',
        ) ||
        !context.mounted) {
      return;
    }
    await perform(context, map.id, {
      'action': 'delete',
      'id': place.id,
      'expected_op': place.op,
      if (place.list != null) 'list': place.list,
    });
  }

  @override
  Widget build(BuildContext context) {
    final me = SharedMapsScope.of(context).identity;
    PopupMenuItem<VoidCallback> option(String label, VoidCallback action) =>
        PopupMenuItem(
          value: action,
          child: Text(label, maxLines: 2, overflow: TextOverflow.ellipsis),
        );
    return PopupMenuButton<VoidCallback>(
      useRootNavigator: true,
      tooltip: 'Shared place options',
      icon: const Icon(Icons.more_horiz),
      onSelected: (action) {
        if (context.mounted) action();
      },
      itemBuilder: (_) => [
        option(
          place.visible ? 'Hide from map' : 'Show on map',
          () => showOnMap(
            context,
            map,
            !place.visible,
            list: place.list,
            place: place.id,
          ),
        ),
        if (map.canEdit) ...[
          option('Edit place', () => editSharedPlace(context, map.id, place)),
          if (map.lists.isNotEmpty)
            option('Move to list', () => moveSharedPlace(context, map, place)),
          option('Remove place', () => _remove(context)),
          const PopupMenuDivider(),
        ],
        option('Report', () => reportMap(context, map.id)),
        if (place.author != me)
          option('Block last editor', () => block(context, place.author)),
      ],
    );
  }
}
