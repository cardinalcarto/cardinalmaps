// An answer with congestion, from a router that reports it (our own, once Valinor has
// GTFS-RT traffic), read by Ferrostar's real adapter in the routing library, has its
// congestion along each route. The answer is the routing crate's synthetic one.
//
// Build the host library first, as for `navigation_test.dart`.
import 'dart:convert';
import 'dart:io';

import 'package:cardinal/directions/route_source.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:routing/routing.dart';
// ignore: implementation_imports
import 'package:routing/src/rust/frb_generated.dart';

String library() {
  final name = Platform.isMacOS
      ? 'librouting_flutter.dylib'
      : Platform.isWindows
      ? 'routing_flutter.dll'
      : 'librouting_flutter.so';
  return '../../crates/target/release/$name';
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() async {
    await RustLib.init(externalLibrary: ExternalLibrary.open(library()));
  });

  // As `OfflineRouteSource` reads its router's answers for driving.
  DirectionsAdapter driving() => DirectionsAdapter.valhalla(
    endpointUrl: 'offline:route',
    costing: TravelMode.driving.costing!,
    alternates: 3,
    language: 'en-US',
    units: DistanceUnits.miles,
    wheelchair: false,
  );

  test('a Valinor answer with congestion has it on its own runs', () async {
    final file = File(
      '../../crates/routing_flutter/fixtures/synthetic_valinor_congestion.json',
    );
    final json = jsonDecode(file.readAsStringSync()) as Map<String, Object?>;
    // In words, and in Valhalla's numbers, as Valinor writes it.
    const numbers = {'low': 1, 'moderate': 17, 'heavy': 32, 'severe': 51};
    final numbered = jsonDecode(jsonEncode(json)) as Map<String, Object?>;
    for (final route in numbered['routes']! as List) {
      for (final leg in (route as Map)['legs'] as List) {
        final annotation = (leg as Map)['annotation'] as Map;
        annotation['congestion'] = [
          for (final word in annotation['congestion'] as List)
            numbers[word] ?? 0,
        ];
      }
    }
    for (final answer in [json, numbered]) {
      final routes = await driving().parse(
        body: utf8.encode(jsonEncode(answer)),
      );
      expect(routes, hasLength(2));
      for (final route in routes) {
        expect(route.congestion, hasLength(route.geometry.length - 1));
        // The runs are Valinor's, with their kinds, and say their traffic.
        expect(route.runs, isNotEmpty);
        expect(route.runs.every((run) => run.kind != null), isTrue);
        expect(route.runs.every((run) => run.congestion != null), isTrue);
        expect(
          route.runs.where(
            (run) => run.congestion == DirectionsCongestion.moderate,
          ),
          isNotEmpty,
        );
      }
    }
  });

  test('an answer all unknown reads as one without congestion', () async {
    final file = File(
      '../../crates/routing_flutter/fixtures/synthetic_valinor_congestion.json',
    );
    final zeros = jsonDecode(file.readAsStringSync()) as Map<String, Object?>;
    final without = jsonDecode(jsonEncode(zeros)) as Map<String, Object?>;
    for (final (answer, congestion) in [(zeros, true), (without, false)]) {
      for (final route in answer['routes']! as List) {
        for (final leg in (route as Map)['legs'] as List) {
          final annotation = (leg as Map)['annotation'] as Map;
          final segments = (annotation['congestion'] as List).length;
          if (congestion) {
            annotation['congestion'] = List.filled(segments, 0);
          } else {
            annotation.remove('congestion');
          }
        }
      }
    }
    final unknown = await driving().parse(body: utf8.encode(jsonEncode(zeros)));
    final none = await driving().parse(body: utf8.encode(jsonEncode(without)));
    for (final (i, route) in unknown.indexed) {
      expect(route.congestion, isEmpty);
      expect(route.runs, none[i].runs);
      expect(route.runs.every((run) => run.congestion == null), isTrue);
    }
  });

  test('an answer with congestion has it along each route', () async {
    final answer = File(
      '../../crates/routing_flutter/fixtures/synthetic_osrm_congestion.json',
    ).readAsBytesSync();
    final json = jsonDecode(utf8.decode(answer)) as Map<String, Object?>;
    // As `OfflineRouteSource` reads its router's answers for driving.
    final adapter = DirectionsAdapter.valhalla(
      endpointUrl: 'offline:route',
      costing: TravelMode.driving.costing!,
      alternates: 3,
      language: 'en-US',
      units: DistanceUnits.miles,
      wheelchair: false,
    );
    final routes = await adapter.parse(body: answer);
    expect(routes, hasLength(2));
    for (final (i, route) in routes.indexed) {
      final leg =
          ((json['routes']! as List)[i] as Map)['legs'] as List<Object?>;
      final words = [
        for (final l in leg)
          ...(((l as Map)['annotation'] as Map)['congestion'] as List)
              .cast<String>(),
      ];
      expect(route.congestion, hasLength(route.geometry.length - 1));
      expect(route.congestion.map((c) => c.name), words);
      expect(route.congestion, contains(DirectionsCongestion.moderate));
      // Its runs say their traffic, and some are slowed.
      expect(route.runs, isNotEmpty);
      expect(route.runs.every((run) => run.congestion != null), isTrue);
      expect(
        route.runs.where(
          (run) => run.congestion == DirectionsCongestion.moderate,
        ),
        isNotEmpty,
      );
    }
  });
}
