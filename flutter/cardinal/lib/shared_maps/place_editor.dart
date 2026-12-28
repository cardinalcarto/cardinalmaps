import 'dart:convert';
import 'dart:math';

import 'package:material_ui/material_ui.dart';

import '../geocoder/address.dart';
import '../saved/saved_names.dart';
import '../store/store.dart';
import 'common.dart';
import 'controller.dart';
import 'forms.dart';
import 'list_picker.dart';
import 'lists.dart';
import 'model.dart';

/// Public POIs deduplicate across members. A local database identifier or
/// address hash must never become the identifier sent to a group.
String sharedPlaceId(Place place) {
  final id = place.id;
  if (isPublicPlaceId(id)) return id;
  final random = Random.secure();
  return 'pin-${base64Url.encode(List.generate(18, (_) => random.nextInt(256)))}';
}

String _sharedName(Place place) {
  final title = placeTitle(place);
  // An unresolved non-POI can fall back to its local ID in a private card.
  return title == place.id ? 'Unnamed place' : title.trim();
}

Future<bool> addPlace(
  BuildContext context,
  SharedMap map, {
  required Place place,
  String? listId,
}) async {
  final id = sharedPlaceId(place);
  final current = SharedMapsScope.maybeRead(context)?.find(map.id);
  if (current?.place(id, list: listId) != null) {
    message(context, 'This place is already in this list.');
    return false;
  }
  return await openScreen<bool>(
        context,
        _PlaceEditor(
          mapId: map.id,
          listId: listId,
          id: id,
          lat: place.center.lat,
          lon: place.center.lon,
          name: _sharedName(place),
        ),
      ) ??
      false;
}

/// The choices are private. Only a confirmed copy leaves Saved and it does
/// not carry along a private note, alias, emoji, list path or pin state.
class SavedPlacePicker extends StatelessWidget {
  const SavedPlacePicker({super.key, required this.list});
  final bool list;
  @override
  Widget build(BuildContext context) => SharedSheet(
    title: list ? 'Add saved list' : 'Add saved place',
    slivers: [
      StreamBuilder<SavedTree>(
        stream: StoreScope.of(context).saved.watch(),
        builder: (context, snapshot) {
          final tree = snapshot.data;
          if (snapshot.hasError) {
            return const SharedSheetMessage('Couldn’t read saved places.');
          }
          if (tree == null) {
            return const SliverToBoxAdapter(
              child: Center(child: CircularProgressIndicator()),
            );
          }
          if (list) {
            final parents = [
              for (final (:list, depth: _) in tree.walk)
                if (tree.placesIn(list.id).isNotEmpty) list.id,
            ];
            if (parents.isEmpty) {
              return const SharedSheetMessage(
                'No saved lists with places yet.',
              );
            }
            return SliverList.builder(
              itemCount: parents.length + 1,
              itemBuilder: (context, i) {
                if (i == 0) {
                  return const Padding(
                    padding: EdgeInsets.all(16),
                    child: Text(
                      'Choose a list to review. Only places directly in that list are included.',
                    ),
                  );
                }
                final parent = parents[i - 1];
                final copies = tree.placesIn(parent);
                return ListTile(
                  title: Text(listPath(tree, parent)),
                  subtitle: Text(
                    copies.length == 1 ? '1 place' : '${copies.length} places',
                  ),
                  trailing: const Icon(Icons.chevron_right),
                  onTap: () => Navigator.pop(
                    context,
                    copies.map((p) => p.place).toList(),
                  ),
                );
              },
            );
          }
          if (tree.allPlaces.isEmpty) {
            return const SharedSheetMessage('No saved places yet.');
          }
          return SliverList.builder(
            itemCount: tree.allPlaces.length + 1,
            itemBuilder: (context, i) {
              if (i == 0) {
                return const Padding(
                  padding: EdgeInsets.all(16),
                  child: Text(
                    'Pick a place to review before sharing. Your saved notes and custom names stay private.',
                  ),
                );
              }
              final copy = tree.allPlaces[i - 1];
              return ListTile(
                title: Text(savedName(copy)),
                subtitle: Text(locationPath(tree, copy.parent)),
                trailing: const Icon(Icons.chevron_right),
                onTap: () => Navigator.pop(context, [copy.place]),
              );
            },
          );
        },
      ),
    ],
  );
}

/// From an ordinary place card, choose a writable shared map.
class AddToMap extends StatelessWidget {
  const AddToMap({super.key, required this.place});
  final Place place;
  @override
  Widget build(BuildContext context) {
    final choices = SharedMapsScope.of(context).maps.where((m) => m.canEdit);
    return SharedSheet(
      title: 'Add to shared map',
      slivers: [
        SliverList.list(
          children: [
            if (choices.isEmpty)
              const Padding(
                padding: EdgeInsets.all(16),
                child: Text('Create or join a map as an editor in My Maps.'),
              ),
            for (final map in choices)
              MapHeading(
                map,
                subtitle: mapSummary(map),
                onTap: () async {
                  String? listId;
                  if (map.lists.isNotEmpty) {
                    final selection = await chooseSharedList(
                      context,
                      map,
                      placeId: place.id,
                    );
                    if (selection == null || !context.mounted) return;
                    listId = selection.id;
                  }
                  if (await addPlace(
                        context,
                        map,
                        place: place,
                        listId: listId,
                      ) &&
                      context.mounted) {
                    finishSharedSheet(context, true);
                  }
                },
              ),
          ],
        ),
      ],
    );
  }
}

Future<void> editSharedPlace(
  BuildContext context,
  String map,
  SharedPlace place,
) => openScreen<bool>(
  context,
  _PlaceEditor(
    mapId: map,
    listId: place.list,
    id: place.id,
    lat: place.lat,
    lon: place.lon,
    name: place.name,
    note: place.note,
    emoji: place.emoji,
    originalOp: place.op,
  ),
);

/// A separate page on the sheet stack. Keep the draft here until the local
/// write succeeds, including if the user looks at another place meanwhile.
class _PlaceEditor extends StatefulWidget {
  const _PlaceEditor({
    required this.mapId,
    required this.listId,
    required this.id,
    required this.lat,
    required this.lon,
    required this.name,
    this.note,
    this.emoji = '',
    this.originalOp,
  });
  final String mapId;
  final String? listId;
  final String id;
  final double lat;
  final double lon;
  final String name;
  final String? note;
  final String emoji;
  final String? originalOp;

  bool get editing => originalOp != null;

  @override
  State<_PlaceEditor> createState() => _PlaceEditorState();
}

class _PlaceEditorState extends State<_PlaceEditor> {
  final _form = GlobalKey<FormState>();
  late String _name;
  late String _note;
  bool _saving = false;

  Future<void> _save() async {
    if (_saving || !_form.currentState!.validate()) return;
    _form.currentState!.save();
    setState(() => _saving = true);
    final saved = await perform(context, widget.mapId, {
      'action': widget.editing ? 'update' : 'add',
      'list': ?widget.listId,
      'expected_op': ?widget.originalOp,
      'place': {
        'id': widget.id,
        'lat': widget.lat,
        'lon': widget.lon,
        'name': _name,
        'note': _note,
        'emoji': widget.emoji,
      },
    });
    if (!mounted) return;
    if (saved != null) {
      finishSharedSheet(context, true);
    } else {
      setState(() => _saving = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final map = SharedMapsScope.of(context).find(widget.mapId);
    final title = widget.editing ? 'Edit place' : 'Add to shared map';
    if (map == null || !map.canEdit) {
      return SharedSheet(
        title: title,
        slivers: const [SharedSheetMessage('You can no longer edit this map.')],
      );
    }
    final copy = map.place(widget.id, list: widget.listId);
    final conflict = switch (copy) {
      _ when _saving => null,
      _ when widget.listId != null && map.list(widget.listId) == null =>
        'This list is no longer available.',
      null when widget.editing => 'This place is no longer in this list.',
      SharedPlace() when !widget.editing =>
        'This place is already in this list.',
      SharedPlace() when copy.op != widget.originalOp =>
        'This place changed while you were editing.',
      _ => null,
    };
    final locked = _saving || conflict != null;
    return SharedSheet(
      title: title,
      subtitle: map.pathLabel(widget.listId),
      leading: TextButton(
        onPressed: _saving ? null : () => Navigator.pop(context),
        child: const Text('Cancel'),
      ),
      actions: [
        FilledButton(
          onPressed: locked ? null : _save,
          child: Text(widget.editing ? 'Save' : 'Add'),
        ),
      ],
      // The sheet fits the controls above the keyboard. The fixed note
      // viewport and error rows keep that height independent of the draft.
      preview: Padding(
        padding: const EdgeInsets.fromLTRB(16, 12, 16, 12),
        child: Form(
          key: _form,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Entry('Place name', initial: widget.name).field(
                context,
                onSaved: (s) => _name = s,
                reserveError: true,
                readOnly: locked,
                action: TextInputAction.next,
              ),
              const SizedBox(height: 4),
              Entry(
                'Shared note (optional)',
                initial: widget.note ?? '',
                optional: true,
                lines: 6,
                limit: 4096,
              ).field(
                context,
                onSaved: (s) => _note = s,
                reserveError: true,
                readOnly: locked,
              ),
              if (conflict != null)
                Text(
                  '$conflict Copy any changes you want to keep before closing.',
                  style: Theme.of(context).textTheme.bodyMedium,
                )
              else if (!widget.editing)
                Text(
                  'Everyone on this map can see the place name, location and shared note.',
                  style: Theme.of(context).textTheme.bodyMedium,
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// A one-time copy. Freeze the selection at review time. Later edits to a
/// private list must never change the set of places being shared.
class ReviewSavedList extends StatefulWidget {
  const ReviewSavedList({
    super.key,
    required this.mapId,
    this.listId,
    required this.places,
  });
  final String mapId;
  final String? listId;
  final List<Place> places;

  @override
  State<ReviewSavedList> createState() => _ReviewSavedListState();
}

class _ReviewSavedListState extends State<ReviewSavedList> {
  late final _choices = [
    for (final p in widget.places)
      (id: sharedPlaceId(p), name: _sharedName(p), point: p.center),
  ];
  late final _selected = {for (final place in _choices) place.id};
  bool _saving = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final map = SharedMapsScope.of(context).find(widget.mapId);
    // A sync can shrink the selection, never expand it. If someone deletes
    // an existing POI during review, it becomes a choice the user can opt in to.
    if (map == null ||
        !map.canEdit ||
        (widget.listId != null && map.list(widget.listId) == null)) {
      _selected.clear();
    } else {
      _selected.removeAll(map.placesIn(widget.listId).map((place) => place.id));
    }
  }

  Future<void> _add(List<Fields> places) async {
    setState(() => _saving = true);
    final result = await perform(context, widget.mapId, {
      'action': 'add_many',
      if (widget.listId != null) 'list': widget.listId,
      'places': places,
    });
    if (!mounted) return;
    if (result != null) {
      finishSharedSheet(context);
    } else {
      setState(() => _saving = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final map = SharedMapsScope.of(context).find(widget.mapId);
    if (map == null ||
        !map.canEdit ||
        (widget.listId != null && map.list(widget.listId) == null)) {
      return const SharedSheet(
        title: 'Review places',
        slivers: [SharedSheetMessage('You can no longer edit this map.')],
      );
    }
    final present = {for (final place in map.placesIn(widget.listId)) place.id};
    final choices = _choices.where((p) => !present.contains(p.id)).toList();
    final invalid = {
      for (final place in choices)
        if (const Entry('Place name').validate(place.name) != null) place.id,
    };
    final selected = <Fields>[
      for (final p in choices)
        if (_selected.contains(p.id) && !invalid.contains(p.id))
          {
            'id': p.id,
            'name': p.name,
            'lat': p.point.lat,
            'lon': p.point.lon,
            'note': '',
            'emoji': '',
          },
    ];
    final full = selected.length + map.places.length > 2000;
    Widget choice(int i) {
      final place = choices[i];
      final valid = !invalid.contains(place.id);
      return CheckboxListTile(
        title: Text(place.name),
        subtitle: valid
            ? null
            : const Text('Add this place individually to edit its name.'),
        value: valid && _selected.contains(place.id),
        onChanged: !valid || _saving
            ? null
            : (value) => setState(() {
                if (value == true) {
                  _selected.add(place.id);
                } else {
                  _selected.remove(place.id);
                }
              }),
      );
    }

    // Show the destination, explanation and first choices together with
    // the confirmation. The rest of a long list is built as it scrolls.
    final previewCount = min(3, choices.length);
    return SharedSheet(
      title: 'Review places',
      preview: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (map.list(widget.listId) case final list?)
            SharedListTile(map, list)
          else
            MapHeading(map, subtitle: 'Share with everyone on this map'),
          Padding(
            padding: const EdgeInsets.all(16),
            child: Text(
              choices.isEmpty ? 'These places are already in this list.' : 'Share a copy of the selected places. Your list name, custom names, notes and nested lists stay private.',
            ),
          ),
          for (var i = 0; i < previewCount; i++) choice(i),
        ],
      ),
      slivers: [
        SliverList.builder(
          itemCount: choices.length - previewCount,
          itemBuilder: (context, i) => choice(i + previewCount),
        ),
      ],
      footer: choices.isEmpty
          ? null
          : Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (full)
                  const Text(
                    'Choose fewer places. A map can hold 2,000 places.',
                  ),
                Padding(
                  padding: const EdgeInsets.all(12),
                  child: FilledButton(
                    onPressed: _saving || selected.isEmpty || full
                        ? null
                        : () => _add(selected),
                    child: Text(
                      selected.length == 1
                          ? 'Add 1 place'
                          : 'Add ${selected.length} places',
                    ),
                  ),
                ),
              ],
            ),
    );
  }
}
