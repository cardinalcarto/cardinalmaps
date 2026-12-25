import 'package:cardinal/map/explore_layer.dart';
import 'package:cardinal/map/layers.dart';
import 'package:cardinal/map/overlays.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sparkle/sparkle.dart';

import '../fakes/fake_map.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'only Explore pins replace POI layers in every basemap and theme',
    () async {
      for (final choice in MapStyle.values) {
        for (final dark in [false, true]) {
          final normal = MapLayers(style: choice, dark: dark);
          final active = normal.copyWith(exploring: true);
          final style = await styleFor(active);
          final layers = (style['layers'] as List).cast<Map>();
          final pois = layers.where((l) => l['source-layer'] == 'poi');
          expect(pois, isNotEmpty);
          expect(
            pois.every((l) => l['layout']['visibility'] == 'none'),
            isTrue,
          );
          expect(
            layers.where((l) => l['source'] == exploreSource),
            hasLength(2),
          );
          expect(layers.last['id'], 'selection-pin');
          final restored = await styleFor(active.copyWith(exploring: false));
          final restoredLayers = (restored['layers'] as List).cast<Map>();
          expect(
            restoredLayers.map((l) => l['id']),
            layers.map((l) => l['id']),
          );
          expect(
            restoredLayers.any(
              (l) =>
                  l['source-layer'] == 'poi' &&
                  l['layout']['visibility'] != 'none',
            ),
            isTrue,
          );
        }
      }
    },
  );

  test(
    'an unnamed local place keeps its title and opens only on its own page',
    () {
      final place = Place(
        id: 'local:93',
        kind: 'poi',
        center: const LngLat(30, 10),
        tags: const {'amenity': 'pharmacy'},
      );
      final map = FakeMap();
      final overlays = MapOverlays();
      addTearDown(overlays.dispose);
      overlays.showExplore(map, [place]);
      expect(overlays.shown, isFalse);
      final feature =
          ((map.geoJson[exploreSource] as Map)['features'] as List).single;
      expect(feature['id'], greaterThan(0));
      expect(feature['geometry']['coordinates'], [30, 10]);
      expect(feature['properties']['name'], 'Pharmacy');
      final hit = ClickedFeature(
        source: exploreSource,
        tileZ: 14,
        tileX: 0,
        tileY: 0,
        id: BigInt.from(feature['id']),
        lng: 30,
        lat: 10,
        properties: {'place': feature['properties']['place']},
      );
      expect(exploreHit([hit], overlays.explorePlaces!), same(place));
      overlays.showExplore(map, const []);
      expect(overlays.shown, isFalse);
      expect(exploreHit([hit], overlays.explorePlaces!), isNull);
      overlays.showExplore(map, null);
      expect(overlays.shown, isTrue);
    },
  );
}
