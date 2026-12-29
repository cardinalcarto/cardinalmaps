import 'dart:convert';

import 'package:cardinal/config.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/map/layers.dart';
import 'package:cardinal/map/route_layer.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:flutter/services.dart';
import 'package:cardinal/store/store.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';

import '../../tool/dark_style.dart';
import '../../tool/dark_topo_style.dart';
import '../../tool/satellite_style.dart' as satellite_tool;
import '../fakes/fake_place_store.dart';
import '../fakes/fake_purchases.dart';
import '../fakes/fake_saved_store.dart';
import '../fakes/fake_navigation.dart';
import '../fakes/fake_routes.dart';

Map<String, Object?> _state(Map<String, Object?> style) =>
    style['state']! as Map<String, Object?>;

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('the topo style carries the chosen units, and no winter mode', () async {
    final style = await styleFor(
      const MapLayers(style: MapStyle.topo, units: ContourUnits.metric),
    );
    expect(style['name'], 'Cardinal Topo');
    expect(_state(style)['units'], {'default': 'metric'});
    expect(_state(style).containsKey('winter'), false);
    expect(jsonEncode(style), isNot(contains('piste')));
  });

  test(
    'all styles put Saved above shared places and selection on top',
    () async {
      for (final s in MapStyle.values) {
        final style = await styleFor(MapLayers(style: s));
        final ids = [
          for (final layer in style['layers']! as List) (layer as Map)['id'],
        ];
        expect(
          ids,
          containsAllInOrder(['shared-markers', 'saved-markers']),
          reason: '$s',
        );
        expect(ids.last, 'selection-pin', reason: '$s');
      }
    },
  );

  test('a dark app gets the dark streets and topo styles', () async {
    final streets = await styleFor(const MapLayers(dark: true));
    expect(streets['id'], endsWith('-dark'));
    expect((await styleFor(const MapLayers()))['id'], isNot(endsWith('-dark')));
    final topo = await styleFor(
      const MapLayers(style: MapStyle.topo, dark: true),
    );
    expect(topo['name'], 'Cardinal Topo (dark)');
    // Topo's settings still apply in the dark.
    expect(_state(topo)['units'], {'default': 'imperial'});
  });

  test(
    'driving and cycling temporarily override either stored basemap',
    () async {
      final settings = SettingsStore.inMemory();
      await settings.set(contourUnits, ContourUnits.metric);
      final navigation = fakeNavigationController();
      addTearDown(navigation.dispose);
      final route = fakeRoute([
        [0.5, 2],
        [1, 4],
      ]);
      for (final choice in MapStyle.values) {
        await settings.set(mapStyleChoice, choice);
        for (final dark in [false, true]) {
          final stored = await MapLayers.read(settings, dark: dark);
          final normal = await styleFor(stored);
          for (final mode in [
            TravelMode.driving,
            TravelMode.cycling,
            TravelMode.walking,
          ]) {
            navigation.start(route: route, mode: mode, wheelchair: false);
            final during = stored.forNavigation(navigation.mode);
            final style = await styleFor(during);
            if (mode == TravelMode.walking) {
              expect(during, stored);
              expect(style, normal);
            } else {
              expect(during, isNot(stored));
              expect(
                style['id'],
                dark ? 'cardinal-driving-dark' : 'cardinal-driving',
              );
              final sources = style['sources']! as Map;
              expect(sources.keys, contains(navigationSource));
              final ids = [
                for (final layer in style['layers']! as List)
                  (layer as Map)['id'],
              ];
              expect(
                ids,
                containsAll([
                  'navigation-ahead',
                  'navigation-traveled',
                  'selection-pin',
                ]),
              );
              expect(ids, isNot(contains('poi')));
              // A theme change does not cancel the override.
              final toggled = during.copyWith(dark: !dark);
              expect(
                (await styleFor(toggled))['id'],
                dark ? 'cardinal-driving' : 'cardinal-driving-dark',
              );
            }
            await navigation.end();
            final after = during.forNavigation(navigation.mode);
            expect(after, stored);
            expect(await styleFor(after), normal);
            expect(await settings.get(mapStyleChoice), choice);
            expect(await settings.get(contourUnits), ContourUnits.metric);
          }
        }
      }
    },
  );

  test('the bundled dark style is the one made from the light style', () async {
    // Fails if the light style changed and tool/dark_style.dart wasn't rerun.
    final light = jsonDecode(
      await rootBundle.loadString('assets/map/$mapStyle'),
    ) as Map<String, Object?>;
    darken(light);
    final bundled = jsonDecode(
      await rootBundle.loadString('assets/map/$darkMapStyle'),
    );
    expect(jsonDecode(jsonEncode(light)), bundled);
  });

  test(
    'the bundled dark topo style is the one made from the light one',
    () async {
      // Fails if the light topo changed and tool/dark_topo_style.dart wasn't rerun, or
      // if it has a color the dark palette doesn't cover.
      final light = jsonDecode(
        await rootBundle.loadString('assets/map/$topoStyle'),
      ) as Map<String, Object?>;
      darkenTopo(light);
      final bundled = jsonDecode(
        await rootBundle.loadString('assets/map/$darkTopoStyle'),
      );
      expect(jsonDecode(jsonEncode(light)), bundled);
    },
  );

  test(
    'the bundled satellite style is the one made from the dark streets style',
    () async {
      // Fails if the streets style changed and tool/satellite_style.dart wasn't rerun,
      // or if it has a layer the tool neither keeps nor drops.
      final streets = jsonDecode(
        await rootBundle.loadString('assets/map/$darkMapStyle'),
      ) as Map<String, Object?>;
      satellite_tool.satellite(streets);
      final bundled = jsonDecode(
        await rootBundle.loadString('assets/map/$satelliteStyle'),
      );
      expect(jsonDecode(jsonEncode(streets)), bundled);
      expect(satellite_tool.satelliteSource, satelliteSource);
    },
  );

  group('Satellite', () {
    late Map<String, Object?> style;
    late List<Map<String, Object?>> layers;
    setUp(() async {
      style = await styleFor(const MapLayers(style: MapStyle.satellite));
      layers = (style['layers']! as List).cast<Map<String, Object?>>();
    });

    /// The layers drawn from the vector tiles, not the app's overlays.
    Iterable<Map<String, Object?>> own() =>
        layers.where((l) => l['source'] == 'openmaptiles');

    test('is imagery at the bottom, from a raster source the app fills', () {
      expect(style['id'], 'cardinal-satellite');
      expect(layers.first['type'], 'background');
      expect(layers[1], {
        'id': satelliteSource,
        'type': 'raster',
        'source': satelliteSource,
      });
      final sources = style['sources']! as Map<String, Object?>;
      // Its tiles and attribution come from the provider's TileJSON, through sparkle;
      // their size from here, since Stadia Maps' TileJSON doesn't say.
      expect(sources[satelliteSource], {'type': 'raster', 'tileSize': 512});
      // OpenStreetMap is still credited, by the vector source.
      expect(
        (sources['openmaptiles']! as Map)['attribution'],
        contains('OpenStreetMap'),
      );
    });

    test('has roads as thin translucent lines, and no fills', () {
      // Of the map's own layers: the app's overlays (areas, routes) are on top.
      expect(
        own().where(
          (l) =>
              const {'fill', 'fill-extrusion', 'hillshade'}.contains(l['type']),
        ),
        isEmpty,
      );
      final roads = layers.where(
        (l) => (l['id']! as String).startsWith('road_') && l['type'] == 'line',
      );
      expect(roads, isNotEmpty);
      for (final road in roads) {
        final paint = road['paint']! as Map;
        expect(paint['line-opacity'], lessThan(1), reason: '${road['id']}');
        expect(road['id'], isNot(endsWith('_casing')));
      }
      final motorway = layers.firstWhere((l) => l['id'] == 'road_motorway');
      final width = (motorway['paint']! as Map)['line-width'] as Map;
      // Its widest, at zoom 20: well under the streets style's 36.
      expect((width['stops'] as List).last, [20, 14.4]);
    });

    test('keeps names, POIs, transit stops, shields and borders, legible', () {
      final ids = {for (final l in layers) l['id']};
      expect(
        ids,
        containsAll([
          'poi',
          'road_label',
          'road_shield',
          'place_city',
          'water_name_point',
          'boundary_2_z5-',
        ]),
      );
      for (final label in own().where(
        (l) => l['type'] == 'symbol' && l['id'] != 'road_shield',
      )) {
        final paint = label['paint']! as Map;
        if (!paint.containsKey('text-color')) continue;
        expect(paint['text-halo-color'], 'rgba(0,0,0,0.85)');
        expect(paint['text-halo-width'], greaterThanOrEqualTo(1.5));
      }
    });

    test('looks the same in light and dark, with dark overlays', () async {
      final dark = await styleFor(
        const MapLayers(style: MapStyle.satellite, dark: true),
      );
      expect(dark, style);
      final saved = layers.firstWhere((l) => l['id'] == 'saved-markers');
      expect((saved['paint']! as Map)['text-color'], '#e8eaed');
    });

    test('shows as Streets in offline mode, keeping the choice', () async {
      const chosen = MapLayers(style: MapStyle.satellite, offline: true);
      expect(chosen.style, MapStyle.satellite);
      expect(chosen.shownStyle, MapStyle.streets);
      expect(await styleFor(chosen), await styleFor(const MapLayers()));
      final back = chosen.copyWith(offline: false);
      expect(await styleFor(back), style);
      // Offline mode leaves the other styles alone.
      const topo = MapLayers(style: MapStyle.topo, offline: true);
      expect(topo.shownStyle, MapStyle.topo);
    });
  });

  test('only declared global state is set', () {
    final style = <String, Object?>{
      'state': {
        'units': {'default': 'imperial'},
      },
    };
    setGlobalStateDefaults(style, {'units': 'metric', 'winter': true});
    expect(style['state'], {
      'units': {'default': 'metric'},
    });
    final stateless = <String, Object?>{};
    setGlobalStateDefaults(stateless, {'units': 'metric'});
    expect(stateless, isEmpty);
  });

  /// The picker, with `premium` active unless the test gives other [entitlements].
  Future<SettingsStore> pumpPicker(
    WidgetTester tester, [
    SettingsStore? stored,
    Entitlements? entitlements,
  ]) async {
    final settings = stored ?? SettingsStore.inMemory();
    final premium = entitlements ?? await activeEntitlements();
    await tester.pumpWidget(
      PremiumScope(
        entitlements: premium,
        child: MaterialApp(
          home: Scaffold(
            body: Align(
              alignment: Alignment.bottomCenter,
              child: LayerPicker(
                settings: settings,
                saved: FakeSavedStore(FakePlaceStore()),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    return settings;
  }

  testWidgets('the picker stores each choice', (tester) async {
    final settings = await pumpPicker(tester);

    await tester.tap(find.text('Topo'));
    await tester.pump();
    expect(await settings.get(mapStyleChoice), MapStyle.topo);

    await tester.tap(find.text('m'));
    await tester.pump();
    expect(await settings.get(contourUnits), ContourUnits.metric);

    await tester.tap(find.text('Streets'));
    await tester.pump();
    expect(await settings.get(mapStyleChoice), MapStyle.streets);
    // Topo's settings are kept for next time.
    expect(await settings.get(contourUnits), ContourUnits.metric);
  });

  testWidgets("choosing a topo setting chooses topo", (tester) async {
    final settings = await pumpPicker(tester);
    expect(await settings.get(mapStyleChoice), MapStyle.streets);
    await tester.tap(find.text('m'));
    await tester.pump();
    expect(await settings.get(mapStyleChoice), MapStyle.topo);
    expect(await settings.get(contourUnits), ContourUnits.metric);
  });

  testWidgets('nothing in the picker moves when the style changes', (
    tester,
  ) async {
    await pumpPicker(tester);
    Rect where(Finder finder) => tester.getRect(finder);
    final before = [where(find.byType(LayerPicker)), where(find.text('m'))];
    await tester.tap(find.text('Topo'));
    await tester.pumpAndSettle();
    expect([where(find.byType(LayerPicker)), where(find.text('m'))], before);
  });

  testWidgets('the picker opens on what was stored', (tester) async {
    final stored = SettingsStore.inMemory();
    await stored.set(mapStyleChoice, MapStyle.topo);
    await stored.set(contourUnits, ContourUnits.metric);
    await pumpPicker(tester, stored);
    final topo = tester.getSemantics(
      find
          .ancestor(of: find.text('Topo'), matching: find.byType(Semantics))
          .first,
    );
    expect(topo, isSemantics(isSelected: true));
    expect(
      tester
          .widget<SegmentedButton<ContourUnits>>(
            find.byType(SegmentedButton<ContourUnits>),
          )
          .selected,
      {ContourUnits.metric},
    );
  });
}
