import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../saved/saved_feedback.dart';
import '../shared_maps/controller.dart';
import '../shared_maps/open_place.dart';
import '../shared_maps/place_editor.dart';
import '../shared_maps/place_menu.dart';
import '../shared_maps/profile_ui.dart';
import '../shared_maps/sheet.dart';
import '../store/store.dart';
import 'place_section.dart';

PlaceSection? socialSection(
  SharedMaps? maps,
  Place place,
  List<SharedCopy> copies,
  String? displayName,
) {
  final canAdd = maps != null && maps.maps.any((m) => m.canEdit);
  if (copies.isEmpty && !canAdd) return null;
  return PlaceSection(
    key: const ValueKey('social'),
    title: copies.isEmpty ? null : 'Social',
    card: false,
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        for (final copy in copies)
          _Review(
            key: ValueKey((copy.map.id, copy.place.list, copy.place.op)),
            copy: copy,
            displayName: displayName,
            me: maps?.identity,
          ),
        if (canAdd)
          Builder(
            builder: (context) => ListTile(
              contentPadding: EdgeInsets.zero,
              leading: const Icon(Icons.group_add_outlined),
              title: const Text('Add to shared map'),
              onTap: () async {
                final added = await openScreen<bool>(
                  context,
                  AddToMap(place: place),
                );
                if (added == true && context.mounted) {
                  showSheetMessage(
                    context,
                    'Added to shared map.',
                    bottomOnFullSheet: true,
                  );
                }
              },
            ),
          ),
      ],
    ),
  );
}

class _Review extends StatelessWidget {
  const _Review({
    super.key,
    required this.copy,
    required this.displayName,
    required this.me,
  });
  final SharedCopy copy;
  final String? displayName;
  final String? me;

  @override
  Widget build(BuildContext context) {
    final (:map, :place) = copy;
    final author = map.member(place.author);
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final byline = memberByline(author, me);
    final alias = place.name != displayName;
    return Card.filled(
      color: colors.surfaceContainerLowest,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(18),
        side: BorderSide(color: colors.outlineVariant.withValues(alpha: .55)),
      ),
      margin: const EdgeInsets.only(bottom: 8),
      clipBehavior: Clip.antiAlias,
      child: Padding(
        padding: const EdgeInsetsDirectional.fromSTEB(12, 6, 4, 10),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                MapAvatar(author?.profile.emoji ?? '', size: 36),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    byline,
                    style: theme.textTheme.titleSmall?.copyWith(
                      fontWeight: FontWeight.w600,
                    ),
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                SharedPlaceMenu(map, place),
              ],
            ),
            if (place.note.isNotEmpty || alias)
              Padding(
                padding: const EdgeInsetsDirectional.fromSTEB(0, 4, 10, 6),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    if (alias)
                      Text(place.name, style: theme.textTheme.labelLarge),
                    if (place.note.isNotEmpty)
                      Text(place.note, style: theme.textTheme.bodyLarge),
                  ],
                ),
              ),
            InkWell(
              onTap: () => context.push<void>(
                sharedMapLocation(map.id, list: place.list),
              ),
              borderRadius: BorderRadius.circular(8),
              child: Padding(
                padding: const EdgeInsetsDirectional.fromSTEB(0, 10, 6, 10),
                child: Row(
                  children: [
                    Icon(Icons.map_outlined, color: colors.primary, size: 18),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        map.pathLabel(place.list),
                        style: theme.textTheme.labelLarge?.copyWith(
                          color: colors.primary,
                        ),
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    Icon(Icons.chevron_right, color: colors.primary, size: 18),
                  ],
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
