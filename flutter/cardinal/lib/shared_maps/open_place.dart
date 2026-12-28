import 'dart:convert';

import 'package:cryptography/dart.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../routes.dart';
import '../store/store.dart';
import 'controller.dart';
import 'model.dart';

typedef SharedCopy = ({SharedMap map, SharedPlace place});

/// Which copy was tapped. Keep this hint out of restoration history.
class SharedPlaceSource {
  const SharedPlaceSource(this.map, this.list);
  final String map;
  final String? list;
  Object? toJson() => null;
}

const _local = 'local:shared:';
bool isSharedPoint(String id) => id.startsWith(_local);

/// Never interpret a member-provided string as an arbitrary local place,
/// address, URL or geocoder query. Only canonical public IDs cross maps.
/// Other entries get a device-local lookup key with no raw coordinates.
String sharedSheetId(String map, String id) {
  if (isPublicPlaceId(id)) return id;
  final digest = const DartSha256().hashSync(utf8.encode('$map/$id'));
  return '$_local${base64Url.encode(digest.bytes)}';
}

/// Membership, not layer visibility, determines which notes appear. Read
/// from the live, block-filtered view, including every distinct list copy.
List<SharedCopy> sharedCopies(
  SharedMaps? maps,
  String id,
  SharedPlaceSource? source,
) {
  if (maps == null || !maps.enabled) return const [];
  final local = id.startsWith(_local);
  if (!local && !isPublicPlaceId(id)) return const [];
  final copies = [
    for (final map in maps.maps)
      if (map.joined)
        for (final place in map.places)
          if ((local ? sharedSheetId(map.id, place.id) : place.id) == id)
            (map: map, place: place),
  ];
  if (source != null) {
    final selected = copies.indexWhere(
      (c) => c.map.id == source.map && c.place.list == source.list,
    );
    if (selected > 0) copies.insert(0, copies.removeAt(selected));
  }
  return copies;
}

/// A tap on either a shared marker or a shared list entry uses the ordinary
/// place sheet. The route contains only the place key. Notes, nicknames,
/// group access and the profile never go into Drift or navigation history.
void openSharedPlace(
  BuildContext context,
  String mapId,
  String id, {
  String? list,
}) {
  final map = SharedMapsScope.maybeRead(context)?.find(mapId);
  if (map == null || !map.joined) return;
  final place = map.place(id, list: list);
  if (place == null) return;
  final router = GoRouter.of(context);
  openPlaceFromMap(
    router,
    sharedSheetId(mapId, id),
    shared: SharedPlaceSource(mapId, list),
  );
}

/// Coordinate-only seeds may be refreshed. A tile or catalog entry with
/// its own identifying data always takes precedence over a shared copy.
bool isSharedFallback(Place place) =>
    isSharedPoint(place.id) ||
    (isPublicPlaceId(place.id) &&
        place.name == null &&
        place.version == null &&
        place.osm == null &&
        place.tags.isEmpty &&
        place.address == null &&
        place.admins == null &&
        place.countryCode == null &&
        place.bbox == null &&
        place.shape == null);

/// Use a live name only for a point or a missing catalog entry. A public
/// POI's own name wins, with friends' aliases shown next to their reviews.
Place? sharedGlance(Place? first, Place? current, List<SharedCopy> copies) {
  if (first == null) return null;
  if (!isSharedPoint(first.id)) {
    if (first.name != null || first.tags.isNotEmpty || first.osm != null) {
      return first;
    }
    if (current != null && (current.name != null || current.tags.isNotEmpty)) {
      return current;
    }
  }
  if (copies.isEmpty) return current ?? first;
  return Place(
    id: first.id,
    kind: first.kind,
    name: copies.first.place.name,
    center: current?.center ?? first.center,
  );
}

/// A public POI may be absent from the offline index. Only the coordinates
/// are needed to enable selection, directions and saving in that case.
Place? sharedFallback(List<SharedCopy> copies, String id) {
  final copy = copies.firstOrNull;
  if (copy == null) return null;
  return Place(
    id: id,
    kind: id.startsWith('poi:')
        ? 'poi'
        : id.startsWith('wof:')
        ? 'admin'
        : pointPlaceKind,
    center: LngLat(copy.place.lon, copy.place.lat),
    name: id.startsWith(_local) ? 'Shared place' : null,
  );
}
