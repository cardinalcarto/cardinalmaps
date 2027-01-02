import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoButton, CupertinoIcons;
import 'package:material_ui/material_ui.dart';

import '../map/place_layers_sheet.dart';
import '../ui/adaptive.dart';
import 'common.dart';
import 'controller.dart';
import 'model.dart';

/// Local to this installation, including for viewers. The containing list
/// distinguishes two copies of the same POI on one map.
void showOnMap(
  BuildContext context,
  SharedMap map,
  bool show, {
  String? list,
  String? place,
}) {
  perform(context, map.id, {
    'action': 'visible',
    'list': ?list,
    'place': ?place,
    'show': show,
  });
}

class SharedVisibilityTile extends StatelessWidget {
  const SharedVisibilityTile(this.map, {super.key, this.list});

  final SharedMap map;
  final SharedList? list;

  @override
  Widget build(BuildContext context) {
    final state = list == null ? map.visible : list!.visible;
    void toggle() => showOnMap(context, map, state != true, list: list?.id);
    final label = Text(
      'Show on map',
      style: Theme.of(context).textTheme.labelLarge,
    );
    if (isCupertinoOf(context)) {
      return Semantics(
        checked: state ?? false,
        mixed: state == null,
        child: CupertinoButton(
          padding: const EdgeInsetsDirectional.fromSTEB(12, 8, 4, 8),
          minimumSize: const Size.square(44),
          onPressed: toggle,
          child: Row(
            children: [
              CupertinoLayerIndicator(state),
              const SizedBox(width: 6),
              Flexible(child: label),
            ],
          ),
        ),
      );
    }
    return CheckboxListTile.adaptive(
      contentPadding: EdgeInsets.zero,
      controlAffinity: ListTileControlAffinity.leading,
      title: label,
      value: state,
      tristate: true,
      onChanged: (_) => toggle(),
    );
  }
}

Future<void> showSharedLayersSheet(BuildContext context) =>
    showPlaceLayersSheet(context, (context) {
      final maps = SharedMapsScope.of(context);
      final cupertino = isCupertinoOf(context);
      final joined = maps.maps.where((m) => m.joined);
      return PlaceLayersSheet(
        title: cupertino ? 'Shared Map Layers' : 'Shared map layers',
        empty: maps.readFailed
            ? 'Couldn’t load shared maps.'
            : 'Create or join a shared map in My Maps to show its places here.',
        choices: [
          for (final map in joined) ...[
            LayerChoice(
              id: (map.id, null),
              name: map.title?.text ?? 'Shared map',
              icon: cupertino ? CupertinoIcons.person_2 : Icons.group_outlined,
              shown: map.visible,
              onChanged: (show) => showOnMap(context, map, show),
            ),
            for (final list in map.lists)
              LayerChoice(
                id: (map.id, list.id),
                parent: (map.id, list.parent),
                name: list.name,
                shown: list.visible,
                onChanged: (show) =>
                    showOnMap(context, map, show, list: list.id),
              ),
          ],
          for (final map in joined)
            for (final place in map.places)
              LayerChoice(
                parent: (map.id, place.list),
                name: place.name,
                emoji: place.emoji.isEmpty ? null : place.emoji,
                shown: place.visible,
                onChanged: (show) => showOnMap(
                  context,
                  map,
                  show,
                  list: place.list,
                  place: place.id,
                ),
              ),
        ],
      );
    });
