import 'package:material_ui/material_ui.dart';

import 'common.dart';
import 'controller.dart';
import 'model.dart';

/// A null selection cancels. A selected destination with a null ID is the
/// top level of this shared map.
typedef ListDestination = ({String? id});

Future<ListDestination?> chooseSharedList(
  BuildContext context,
  SharedMap map, {
  String? movingList,
  String? placeId,
}) => openScreen<ListDestination>(
  context,
  _ListPicker(mapId: map.id, movingList: movingList, placeId: placeId),
);

class _ListPicker extends StatelessWidget {
  const _ListPicker({required this.mapId, this.movingList, this.placeId});
  final String mapId;
  final String? movingList;
  final String? placeId;

  @override
  Widget build(BuildContext context) {
    final map = SharedMapsScope.of(context).find(mapId);
    final current = map?.list(movingList);
    final allowed =
        map != null && map.canEdit && (movingList == null || current != null);
    return SharedSheet(
      title: 'Choose a list',
      slivers: [
        if (!allowed)
          const SharedSheetMessage('This map or list is no longer available.')
        else
          SliverList.builder(
            itemCount: map.lists.length + 1,
            itemBuilder: (context, index) {
              final list = index == 0 ? null : map.lists[index - 1];
              final path = map.pathTo(list?.id);
              final inside =
                  current != null &&
                  (list?.id == current.parent ||
                      path.any((item) => item.id == current.id));
              final duplicate =
                  placeId != null &&
                  map.place(placeId!, list: list?.id) != null;
              final detail = [
                if (list == null) 'Top level',
                if (path.length > 1)
                  path.take(path.length - 1).map((p) => p.name).join(' › '),
                if (duplicate) 'Already in this list',
              ].join(' · ');
              return ListTile(
                leading: Icon(
                  list == null ? Icons.map_outlined : Icons.folder_outlined,
                ),
                title: Text(
                  list?.name ?? map.title?.text ?? 'Shared map',
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                ),
                subtitle: detail.isEmpty
                    ? null
                    : Text(
                        detail,
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                      ),
                enabled: !inside && !duplicate,
                onTap: inside || duplicate
                    ? null
                    : () => Navigator.pop(context, (id: list?.id)),
              );
            },
          ),
      ],
    );
  }
}

Future<void> moveSharedPlace(
  BuildContext context,
  SharedMap map,
  SharedPlace place,
) async {
  final destination = await chooseSharedList(context, map, placeId: place.id);
  if (destination == null || !context.mounted) return;
  await perform(context, map.id, {
    'action': 'move_place',
    'id': place.id,
    'expected_op': place.op,
    if (place.list != null) 'list': place.list,
    'to': destination.id,
  });
}
