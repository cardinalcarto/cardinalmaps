import 'package:collection/collection.dart';

/// A longitude and latitude, in degrees.
class LngLat {
  const LngLat(this.lon, this.lat);

  final double lon;
  final double lat;

  @override
  bool operator ==(Object other) =>
      other is LngLat && other.lon == lon && other.lat == lat;

  @override
  int get hashCode => Object.hash(lon, lat);

  @override
  String toString() => 'LngLat($lon, $lat)';
}

/// A bounding box, in degrees.
class Bounds {
  const Bounds({
    required this.west,
    required this.south,
    required this.east,
    required this.north,
  });

  final double west;
  final double south;
  final double east;
  final double north;

  @override
  bool operator ==(Object other) =>
      other is Bounds &&
      other.west == west &&
      other.south == south &&
      other.east == east &&
      other.north == north;

  @override
  int get hashCode => Object.hash(west, south, east, north);

  @override
  String toString() => 'Bounds($west, $south, $east, $north)';
}

/// A street address, from OSM's `addr:*` tags. Administrative areas are in [Place.admins].
class Address {
  const Address({this.housenumber, this.street, this.unit, this.postcode});

  factory Address.fromJson(Map<String, Object?> json) => Address(
    housenumber: json['housenumber'] as String?,
    street: json['street'] as String?,
    unit: json['unit'] as String?,
    postcode: json['postcode'] as String?,
  );

  final String? housenumber;
  final String? street;
  final String? unit;
  final String? postcode;

  Map<String, Object?> toJson() => {
    'housenumber': housenumber,
    'street': street,
    'unit': unit,
    'postcode': postcode,
  };

  @override
  bool operator ==(Object other) =>
      other is Address &&
      other.housenumber == housenumber &&
      other.street == street &&
      other.unit == unit &&
      other.postcode == postcode;

  @override
  int get hashCode => Object.hash(housenumber, street, unit, postcode);
}

/// An administrative area containing a place.
class AdminRef {
  const AdminRef({
    required this.id,
    required this.placetype,
    required this.name,
    this.abbreviation,
  });

  factory AdminRef.fromJson(Map<String, Object?> json) => AdminRef(
    id: json['id'] as String,
    placetype: json['placetype'] as String,
    name: json['name'] as String,
    abbreviation: json['abbreviation'] as String?,
  );

  /// `wof:<id>`; empty for an area known only by its name, as another app names a
  /// place's city and region (see [pointPlace]).
  final String id;

  /// A Who's On First placetype, such as `locality`.
  final String placetype;
  final String name;

  /// A short form such as `WA`.
  final String? abbreviation;

  Map<String, Object?> toJson() => {
    'id': id,
    'placetype': placetype,
    'name': name,
    'abbreviation': abbreviation,
  };

  @override
  bool operator ==(Object other) =>
      other is AdminRef &&
      other.id == id &&
      other.placetype == placetype &&
      other.name == name &&
      other.abbreviation == abbreviation;

  @override
  int get hashCode => Object.hash(id, placetype, name, abbreviation);
}

/// An OSM element's kind.
enum OsmType { node, way, relation }

/// The OSM element a place comes from: its [type] and [id], and the [version] the app
/// has, if known.
class OsmElement {
  const OsmElement(this.type, this.id, {this.version});

  final OsmType type;
  final int id;

  /// The version the app has, if known. [Place] keeps its version itself
  /// ([Place.version]); this is for passing the element around whole.
  final int? version;

  /// [type] as OSM names it (`node`, `way`, `relation`), or null for anything else.
  static OsmType? typeNamed(String? name) =>
      OsmType.values.where((t) => t.name == name).firstOrNull;

  /// The element's page on openstreetmap.org, with its tags and history.
  Uri get browseUri => Uri.https('www.openstreetmap.org', '/${type.name}/$id');

  /// The element in openstreetmap.org's editor.
  Uri get editUri =>
      Uri.https('www.openstreetmap.org', '/edit', {type.name: '$id'});

  @override
  bool operator ==(Object other) =>
      other is OsmElement &&
      other.type == type &&
      other.id == id &&
      other.version == version;

  @override
  int get hashCode => Object.hash(type, id, version);

  @override
  String toString() => 'OsmElement(${type.name}/$id v$version)';
}

/// A public Airmail POI or administrative area. Keep unsigned 64-bit IDs
/// as text. Other place IDs can refer to private records on this device.
final _publicPlace = RegExp(r'^(?:poi|wof):([1-9][0-9]{0,19})$');
bool isPublicPlaceId(String id) {
  final digits = _publicPlace.firstMatch(id)?[1];
  return digits != null &&
      (digits.length < 20 || digits.compareTo('18446744073709551615') <= 0);
}

/// A place with its own screen, including a dropped pin.
///
/// What's known about a place depends on where it came from: a map pin knows its center,
/// address, admins and some tags, and a search result also knows its shape. Null fields
/// are unknown, and [merge] fills them in from what's already stored.
class Place {
  const Place({
    required this.id,
    required this.kind,
    this.version,
    this.name,
    this.countryCode,
    required this.center,
    this.bbox,
    this.shape,
    this.address,
    this.matchedAddress,
    this.admins,
    this.tags = const {},
    this.osm,
  });

  /// The geocoder's identifier: `poi:<id>` for POIs with a stable identifier, `wof:<id>`
  /// for administrative areas, `postcode:<country>/<code>` for postcodes, and
  /// `osm:<type>/<id>` otherwise; or, from offline search, `local:<n>` for what has none
  /// of those (see `isLocalPlaceId`); or `point:<lat>,<lng>` for a place known only by
  /// where it is ([pointPlaceId]). A saved place keeps what was stored of it, so one
  /// with a `local:` ID still shows after the device's index is rebuilt without it.
  final String id;

  bool get isDroppedPin => kind == 'pin';

  /// A shared address and pin, stored locally by a digest of both.
  bool get isSharedAddress => id.startsWith('local:address:');

  /// `poi`, `address` or `admin`, as the geocoder says, or [pointPlaceKind]. Open:
  /// others may appear.
  final String kind;

  /// The OSM version of the element, for `poi:` and `osm:` places. Each `poi:` ID
  /// belongs to one element, so a higher version is fresher data.
  final int? version;

  /// The display name. Shared addresses keep their formatted text here.
  /// Null for geocoded addresses and if unknown.
  final String? name;

  /// The country it's in, as an ISO 3166-1 alpha-2 code such as `US`.
  final String? countryCode;

  /// Where to put a pin or label: a point inside the shape.
  final LngLat center;

  final Bounds? bbox;

  /// A GeoJSON geometry.
  final Map<String, Object?>? shape;

  final Address? address;

  /// The address that matched this search, even when the catalog resolves
  /// it to a named POI. Only search rows use it. Never persisted.
  final Address? matchedAddress;

  /// The administrative areas containing the place, smallest first.
  final List<AdminRef>? admins;

  /// OSM tags. Empty for administrative areas, and possibly partial: map tiles carry only
  /// some.
  final Map<String, String> tags;

  /// The OSM element it comes from, without a version (that's [version]): known once
  /// the geocoder has sent the place; null from a map pin alone, for administrative
  /// areas, and for what the geocoder found by other means. A `poi:` ID doesn't say
  /// which element it is, so this is the only way to know.
  final OsmElement? osm;

  /// What to store when [incoming] arrives and this is what's stored.
  ///
  /// If both versions are known and differ, the newer place wins whole: its shape or
  /// address may have changed. Otherwise they describe the same data (an OSM version has
  /// one set of tags), so [incoming]'s fields win, unknown fields keep what's stored, and
  /// tags are combined.
  Place merge(Place incoming) {
    assert(incoming.id == id);
    if (version != null &&
        incoming.version != null &&
        version != incoming.version) {
      return incoming.version! > version! ? incoming : this;
    }
    return Place(
      id: id,
      kind: incoming.kind,
      version: incoming.version ?? version,
      name: incoming.name ?? name,
      countryCode: incoming.countryCode ?? countryCode,
      center: incoming.center,
      bbox: incoming.bbox ?? bbox,
      shape: incoming.shape ?? shape,
      address: incoming.address ?? address,
      admins: incoming.admins ?? admins,
      tags: {...tags, ...incoming.tags},
      osm: incoming.osm ?? osm,
    );
  }

  static const _deep = DeepCollectionEquality();

  @override
  bool operator ==(Object other) =>
      other is Place &&
      other.id == id &&
      other.kind == kind &&
      other.version == version &&
      other.name == name &&
      other.countryCode == countryCode &&
      other.center == center &&
      other.bbox == bbox &&
      _deep.equals(other.shape, shape) &&
      other.address == address &&
      other.matchedAddress == matchedAddress &&
      _deep.equals(other.admins, admins) &&
      _deep.equals(other.tags, tags) &&
      other.osm == osm;

  @override
  int get hashCode => Object.hash(id, kind, version, name, center);

  @override
  String toString() => 'Place($id, $name, v$version)';
}

// Keep pins separate from pointPlace. A Maps handoff can carry a name and
// address at the same coordinates, and PlaceStore merges records by ID.
const _pinPrefix = 'local:pin:';

/// The only payload of a pin link, also used in its local ID.
String? pinCoordinates(LngLat point) {
  if (!(point.lat.abs() <= 90 && point.lon.abs() <= 180)) return null;
  String fixed(double n) {
    final text = n.toStringAsFixed(6);
    return text == '-0.000000' ? '0.000000' : text;
  }

  return '${fixed(point.lat)},${fixed(point.lon)}';
}

/// Round the stored center too so reopening always lands on the same point.
Place? droppedPin(LngLat point) {
  final coordinates = pinCoordinates(point);
  if (coordinates == null) return null;
  return droppedPinFromCoordinates(coordinates);
}

/// Accept only the exact representation the app emits. See cardinal.place's pin.js.
Place? droppedPinFromCoordinates(String coordinates) {
  if (coordinates.length > 22) return null;
  final point = _parsePoint(coordinates);
  if (point == null || pinCoordinates(point) != coordinates) return null;
  return Place(id: '$_pinPrefix$coordinates', kind: 'pin', center: point);
}

/// Recover a pin after an unsaved place has aged out of the store.
Place? droppedPinFromId(String id) => id.startsWith(_pinPrefix)
    ? droppedPinFromCoordinates(id.substring(_pinPrefix.length))
    : null;

/// The kind of a place known only by where it is, with whatever else another app told
/// of it: see [pointPlace].
const pointPlaceKind = 'point';

/// The ID of the place known only by being at [point]: `point:<lat>,<lng>`, to six
/// decimal places (a tenth of a meter), so the same point is the same place.
String pointPlaceId(LngLat point) =>
    'point:${point.lat.toStringAsFixed(6)},${point.lon.toStringAsFixed(6)}';

/// The point of a [pointPlaceId], or null if [id] is no such ID.
LngLat? pointOfPlaceId(String id) {
  const prefix = 'point:';
  if (!id.startsWith(prefix)) return null;
  return _parsePoint(id.substring(prefix.length));
}

LngLat? _parsePoint(String coordinates) {
  final parts = coordinates.split(',');
  if (parts.length != 2) return null;
  final lat = double.tryParse(parts[0]);
  final lon = double.tryParse(parts[1]);
  if (lat == null || lon == null || !(lat.abs() <= 90 && lon.abs() <= 180)) {
    return null;
  }
  return LngLat(lon, lat);
}

/// A place known only by being at [point], as another app asks for one: no geocoder
/// has it, so its ID ([pointPlaceId]) is all that's needed to make it again, with the
/// [name], [address] and areas the app gave, if any. The areas are by name alone:
/// [city] as a `locality` and [region] as a `region`.
Place pointPlace(
  LngLat point, {
  String? name,
  Address? address,
  String? countryCode,
  String? city,
  String? region,
}) => Place(
  id: pointPlaceId(point),
  kind: pointPlaceKind,
  name: name,
  countryCode: countryCode?.toUpperCase(),
  center: point,
  address: address,
  admins: city == null && region == null
      ? null
      : [
          // Smallest first.
          if (city != null) AdminRef(id: '', placetype: 'locality', name: city),
          if (region != null)
            AdminRef(id: '', placetype: 'region', name: region),
        ],
);
