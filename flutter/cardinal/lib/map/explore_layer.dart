import 'package:sparkle/sparkle.dart';

import '../geocoder/address.dart';
import '../place/kinds.dart';
import '../store/store.dart';
import 'map_fonts.dart';

const exploreSource = 'explore';

/// Small versions of the place card pin. The name can give way to other
/// labels, but each pin must remain visible and tappable at every zoom.
void addExploreLayers(Map<String, Object?> style, {required bool dark}) {
  (style['sources'] as Map<String, Object?>)[exploreSource] = {
    'type': 'geojson',
    'data': exploreGeoJson(const []),
  };
  final layers = style['layers'] as List<Object?>;
  final ink = dark ? '#e8eaed' : '#202124';
  final halo = dark ? '#0f1215' : '#ffffff';
  for (final part in ['trim', 'body']) {
    final body = part == 'body';
    layers.add({
      'id': 'explore-$part',
      'type': 'symbol',
      'source': exploreSource,
      'layout': {
        'icon-image': 'selection_pin_$part',
        'icon-anchor': 'bottom',
        'icon-size': .72,
        'icon-allow-overlap': true,
        if (!body) 'icon-ignore-placement': true,
        if (body) ...{
          'text-field': ['get', 'name'],
          'text-font': styleFont(layers),
          'text-size': 12,
          'text-anchor': 'top',
          'text-offset': [0, .2],
          'text-optional': true,
        },
      },
      'paint': {
        'icon-color': body
            ? [
                'to-color',
                ['get', dark ? 'dark' : 'light'],
              ]
            : halo,
        if (body) ...{
          'text-color': ink,
          'text-halo-color': halo,
          'text-halo-width': 1.5,
        },
      },
    });
  }
}

Map<String, Object?> exploreGeoJson(List<Place> places) {
  String css(int color) => '#${color.toRadixString(16).substring(2)}';
  final features = <Object>[];
  for (final place in places) {
    final group = kindGroup(place.tags);
    features.add({
      'type': 'Feature',
      // Sparkle hit testing requires a nonzero numeric ID. The actual
      // geocoder ID can be a string, including an offline-only ID.
      'id': features.length + 1,
      'properties': {
        'place': place.id,
        'name': placeTitle(place),
        'light': css(group.light.toARGB32()),
        'dark': css(group.dark.toARGB32()),
      },
      'geometry': {
        'type': 'Point',
        'coordinates': [place.center.lon, place.center.lat],
      },
    });
  }
  return {'type': 'FeatureCollection', 'features': features};
}

Place? exploreHit(List<ClickedFeature> features, List<Place> places) {
  for (final feature in features) {
    if (feature.source != exploreSource) continue;
    final id = feature.properties['place'];
    final place = places.where((p) => p.id == id).firstOrNull;
    if (place != null) return place;
  }
  return null;
}
