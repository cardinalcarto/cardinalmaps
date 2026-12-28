import 'package:material_ui/material_ui.dart';

import '../map/place_layers_sheet.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import 'saved_names.dart';

/// Opens the full-screen sheet for what the map's Saved Places layer shows.
Future<void> showSavedLayersSheet(BuildContext context) {
  final saved = StoreScope.of(context).saved;
  final trees = saved.watch();
  return showPlaceLayersSheet(
    context,
    (context) => StreamBuilder<SavedTree>(
      stream: trees,
      builder: (context, snapshot) {
        final tree = snapshot.data;
        return PlaceLayersSheet(
          title: isCupertinoOf(context)
              ? 'Saved Places on the Map'
              : 'Saved places on the map',
          empty: 'No saved places yet',
          choices: tree == null
              ? null
              : [
                  for (final (:list, depth: _) in tree.walk)
                    LayerChoice(
                      id: list.id,
                      parent: list.parent,
                      name: savedName(list),
                      shown: tree.shownState(list.id),
                      onChanged: (show) => saved.setShown(list, show),
                    ),
                  for (final place in tree.allPlaces)
                    LayerChoice(
                      parent: place.parent,
                      name: savedName(place),
                      emoji: place.emoji,
                      shown: place.shownOnMap,
                      onChanged: (show) => saved.setShown(place, show),
                    ),
                ],
        );
      },
    ),
  );
}
