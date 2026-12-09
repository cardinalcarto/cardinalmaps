// Screenshots of driving routes with congestion, for review: see `render.dart`. No
// router reports congestion today (our own will, once Valinor has GTFS-RT traffic), so
// these are two rows of a made-up OSRM-shaped answer with it (the routing crate's
// `synthetic_osrm_congestion.json`), read by the routing library's real adapter,
// in light and dark, scrubbed on a slowdown; and the same with the first route's
// traffic made heavier by hand (`-edited`), to show heavy and severe, which the answer
// doesn't have. Last, the rows of the same answer as our own router shapes it with its
// legs' details (`synthetic_valinor_congestion.json`, `traffic-valinor-*`), whose runs
// have kinds of road and take their traffic from the segments they cover.
//
// It also writes, for each, the map style the app would draw the routes in, with the
// routes' GeoJSON in it, as `map-<style>[-edited].json`, and `map-view.txt`, the
// `lng,lat,zoom` that frames them, for `sparkle_harness --headless` to render the line.
// The fixture's streets are invented and at sea; to see the line on a map, regenerate
// it locally with `make_synthetic_osrm_congestion.py --origin LNG,LAT` on tiles you
// have (never commit that copy). From this directory:
//
//   ../../crates/target/release/sparkle_harness --style $DIR/map-streets.json \
//     --tiles openmaptiles=washington.mbtiles --sprite sprite=assets/map/sprites \
//     --fonts ~/src/flutter/bin/cache/artifacts/material_fonts --view $LNG,$LAT,13.85 \
//     --size 784x1300 --pixel-ratio 2 --headless --screenshot $DIR/map-streets.png
//
// Build the routing library for the host first, as for `test_rust/`.
import 'dart:convert';
import 'dart:io';

import 'package:cardinal/directions/option_row.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/scrub.dart';
import 'package:cardinal/directions/speed_profile.dart';
import 'package:cardinal/l10n/app_localizations.dart';
import 'package:cardinal/map/route_layer.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:cardinal/units.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:routing/routing.dart';
// ignore: implementation_imports
import 'package:routing/src/rust/frb_generated.dart';

import 'render.dart';

const _fixture =
    '../../crates/routing_flutter/fixtures/synthetic_osrm_congestion.json';
const _valinorFixture =
    '../../crates/routing_flutter/fixtures/synthetic_valinor_congestion.json';

/// A phone's width.
const _width = 392.0;

/// [answer] with its first route slowed by hand: heavy then severe through the middle
/// of the route, its segments' times stretched to match.
Map<String, Object?> _edited(Map<String, Object?> answer) {
  final copy = jsonDecode(jsonEncode(answer)) as Map<String, Object?>;
  final route = (copy['routes']! as List).first as Map;
  final annotation =
      ((route['legs'] as List).first as Map)['annotation'] as Map;
  final congestion = annotation['congestion'] as List;
  final duration = annotation['duration'] as List;
  for (var k = 30; k < 52; k++) {
    final severe = k >= 44;
    congestion[k] = severe ? 'severe' : 'heavy';
    duration[k] = (duration[k] as num) * (severe ? 4 : 2.5);
  }
  return copy;
}

Future<List<DirectionsRoute>> _parse(Map<String, Object?> answer) async {
  final adapter = DirectionsAdapter.valhalla(
    endpointUrl: 'offline:route',
    costing: TravelMode.driving.costing!,
    alternates: 1,
    language: 'en-US',
    units: DistanceUnits.miles,
    wheelchair: false,
  );
  return adapter.parse(body: utf8.encode(jsonEncode(answer)));
}

/// The share of [route]'s graph, by its runs' time, at the middle of its first run in
/// [congestion].
double _middleOf(DirectionsRoute route, DirectionsCongestion congestion) {
  final total = route.runs.fold(0.0, (sum, run) => sum + run.duration);
  var elapsed = 0.0;
  for (final run in route.runs) {
    if (run.congestion == congestion) {
      return (elapsed + run.duration / 2) / total;
    }
    elapsed += run.duration;
  }
  return 0.5;
}

Future<void> _rows(
  WidgetTester tester,
  List<DirectionsRoute> routes,
  Brightness brightness,
  String name, {
  required DirectionsCongestion scrubAt,
}) async {
  await tester.binding.setSurfaceSize(const Size(_width, 300));
  addTearDown(() => tester.binding.setSurfaceSize(null));
  final sink = ScrubSink(onStart: (_, _) {}, onMove: (_, _) {}, onEnd: (_) {});
  await tester.pumpWidget(
    MaterialApp(
      debugShowCheckedModeBanner: false,
      theme: appTheme(brightness, platform: TargetPlatform.android),
      localizationsDelegates: AppLocalizations.localizationsDelegates,
      supportedLocales: AppLocalizations.supportedLocales,
      home: Scaffold(
        body: SafeArea(
          child: Builder(
            builder: (context) {
              final metrics = OptionRowMetrics.of(context);
              final scale = RouteScale.of(routes);
              return Column(
                children: [
                  for (var i = 0; i < routes.length; i++)
                    SizedBox(
                      height: metrics.height,
                      child: OptionRow(
                        routes: routes,
                        index: i,
                        scale: scale,
                        selected: i == 0,
                        driving: true,
                        units: UnitSystem.imperial,
                        now: DateTime(2026, 11, 28, 17, 30),
                        metrics: metrics,
                        onTap: () {},
                        scrub: sink,
                      ),
                    ),
                ],
              );
            },
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
  await screenshot(tester, '$name-rows');
  // Scrubbed on the first row's slowdown.
  final rect = tester.getRect(find.byType(SpeedProfile).first);
  final at = Offset(
    rect.left + rect.width * _middleOf(routes.first, scrubAt),
    rect.center.dy,
  );
  final gesture = await tester.startGesture(at);
  await gesture.moveBy(const Offset(24, 0));
  await tester.pump();
  await gesture.moveTo(at);
  await tester.pump();
  await screenshot(tester, '$name-scrubbed');
  await gesture.up();
  await tester.pumpAndSettle();
}

/// The map style [file] as the app draws routes in it, with [routes] in it.
void _writeMap(
  String file,
  bool dark,
  List<DirectionsRoute> routes,
  String name,
) {
  final style = jsonDecode(
    File('assets/map/$file').readAsStringSync(),
  ) as Map<String, Object?>;
  addRouteLayers(style, dark: dark);
  final sources = style['sources']! as Map<String, Object?>;
  (sources[routeSource]! as Map)['data'] = routesGeoJson(
    routes,
    selected: 0,
    destination: null,
    dark: dark,
  );
  File('$screenshotsDir/map-$name.json').writeAsStringSync(jsonEncode(style));
}

void main() {
  late Map<String, Object?> answer;
  late List<DirectionsRoute> routes;
  late List<DirectionsRoute> edited;
  late List<DirectionsRoute> valinor;

  setUpAll(() async {
    await loadRenderFonts();
    await RustLib.init(
      externalLibrary: ExternalLibrary.open(
        '../../crates/target/release/librouting_flutter.so',
      ),
    );
    answer =
        jsonDecode(File(_fixture).readAsStringSync()) as Map<String, Object?>;
    routes = await _parse(answer);
    edited = await _parse(_edited(answer));
    valinor = await _parse(
      jsonDecode(File(_valinorFixture).readAsStringSync())
          as Map<String, Object?>,
    );
    Directory(screenshotsDir).createSync(recursive: true);
    for (final (file, dark, style) in [
      ('headway.json', false, 'streets'),
      ('headway-dark.json', true, 'streets-dark'),
      ('cardinal-topo.json', false, 'topo'),
      ('cardinal-topo-dark.json', true, 'topo-dark'),
    ]) {
      _writeMap(file, dark, routes, style);
      _writeMap(file, dark, edited, '$style-edited');
    }
    final points = routes.expand((route) => route.geometry);
    double mid(Iterable<double> values) =>
        (values.reduce((a, b) => a < b ? a : b) +
            values.reduce((a, b) => a > b ? a : b)) /
        2;
    File('$screenshotsDir/map-view.txt').writeAsStringSync(
      '${mid(points.map((p) => p.lng))},${mid(points.map((p) => p.lat))},14.6',
    );
  });

  for (final brightness in Brightness.values) {
    testWidgets('the rows, ${brightness.name}', (tester) async {
      await _rows(
        tester,
        routes,
        brightness,
        'traffic-${brightness.name}',
        scrubAt: DirectionsCongestion.moderate,
      );
    });

    testWidgets('the rows slowed by hand, ${brightness.name}', (tester) async {
      await _rows(
        tester,
        edited,
        brightness,
        'traffic-edited-${brightness.name}',
        scrubAt: DirectionsCongestion.severe,
      );
    });

    testWidgets('the rows from Valinor, ${brightness.name}', (tester) async {
      await _rows(
        tester,
        valinor,
        brightness,
        'traffic-valinor-${brightness.name}',
        scrubAt: DirectionsCongestion.moderate,
      );
    });
  }
}
