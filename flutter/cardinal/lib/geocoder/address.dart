import 'package:cardinal_address/cardinal_address.dart';

import '../place/kinds.dart';
import '../store/store.dart';

PostalAddress postalAddress(Place place) =>
    _postalAddress(place, place.address);

PostalAddress _postalAddress(Place place, Address? address) => PostalAddress(
  countryCode: place.countryCode,
  admins: (place.admins ?? const <AdminRef>[]).map(
    (a) => (a.placetype, a.name),
  ),
  housenumber: address?.housenumber,
  street: address?.street,
  postcode: address?.postcode,
  unit: address?.unit,
);

/// Show the address the geocoder matched, retaining the place's name to
/// distinguish tenants at the same address. The place page, recents and
/// saved places still use the canonical title and subtitle.
({String title, String? subtitle}) searchResultText(Place place) {
  if (place.matchedAddress case final matched?) {
    final address = _postalAddress(place, matched);
    if (address.hasStreet) {
      final lines = address.lines(includeUnit: true);
      if (lines.isNotEmpty) {
        final name = place.name;
        final subtitle = [
          if (name != null && name.isNotEmpty && name != lines.first) name,
          if (lines.length > 1) lines.skip(1).join(', '),
        ].join(' · ');
        return (
          title: lines.first,
          subtitle: subtitle.isEmpty ? null : subtitle,
        );
      }
    }
  }
  return (title: placeTitle(place), subtitle: placeSubtitle(place));
}

/// The street address in local order, without the country.
List<String> addressLines(Place place) {
  if (place.address == null) return const [];
  final address = postalAddress(place);
  return address.hasStreet
      ? address.lines(includeUnit: place.kind == 'address')
      : const [];
}

/// The first line of a place's search result or card: its name; for a POI without
/// one, its kind ("Public toilets", see `kindTitle`), or else its street address, or
/// else "Unnamed place"; for an address, its street address.
String placeTitle(Place place) {
  if (place.isDroppedPin) return 'Dropped pin';
  final name = place.name;
  if (name != null && name.isNotEmpty) return name;
  if (_kindTitle(place) case final kind?) return kind;
  final lines = addressLines(place);
  if (lines.isNotEmpty) return lines.first;
  if (place.kind == pointPlaceKind) {
    return '${place.center.lat}, ${place.center.lon}';
  }
  // A POI of no kind the app knows, unnamed and with no address: never its ID.
  return place.kind == 'poi' ? 'Unnamed place' : place.id;
}

/// The kind an unnamed POI is titled by, or null if it has a name or no kind, or isn't
/// a POI: an address searched for keeps its street address as its title, and a street
/// isn't a kind of place.
String? _kindTitle(Place place) =>
    place.kind == 'poi' && !(place.name?.isNotEmpty ?? false)
    ? kindTitle(place.tags)
    : null;

/// The second line: where the place is.
///
/// Its street address by its country's conventions (the rest of it, for an address
/// titled by its first line); else for an administrative area the areas containing
/// it, and for anything else its city and region, also by its country's conventions.
String? placeSubtitle(Place place) {
  if (place.isDroppedPin || place.isSharedAddress) {
    final point = place.center;
    final coordinates =
        '${point.lat.toStringAsFixed(6)}, ${point.lon.toStringAsFixed(6)}';
    return place.isDroppedPin ? coordinates : 'Shared address · $coordinates';
  }
  final lines = addressLines(place);
  // Titled by its name or kind, all its address goes here.
  final named =
      (place.name != null && place.name!.isNotEmpty) ||
      _kindTitle(place) != null;
  if (lines.isNotEmpty) {
    final rest = named ? lines : lines.skip(1);
    return rest.isEmpty ? null : rest.join(', ');
  }
  final admins = place.admins ?? const [];
  if (admins.isEmpty) return null;
  if (place.kind == 'admin') {
    return admins.map((a) => a.name).join(', ');
  }
  final formatted = postalAddress(place).lines().join(', ');
  return formatted.isEmpty ? null : formatted;
}
