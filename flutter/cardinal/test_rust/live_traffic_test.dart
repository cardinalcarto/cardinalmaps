// Which costing the router is asked for, in the request body Ferrostar's real adapter
// makes: driving from the hosted router with live traffic (`auto_traffic`) while
// `premium` is active, as the entitlement is at each request; `auto` otherwise, and
// always from the device's router. No network: the hosted router is a mock client, and
// the device's a fake that keeps what it's asked. Every request, whatever its costing,
// departs now (`"date_time": {"type": 0}`) with `prioritize_bidirectional`.
//
// Build the host library first, as for `navigation_test.dart`.
import 'dart:convert';
import 'dart:io';

import 'package:cardinal/directions/online_routing.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/offline/offline_area.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/store/store.dart' show LngLat, SettingsStore;
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:routing/routing.dart';
// ignore: implementation_imports
import 'package:routing/src/rust/frb_generated.dart';

import '../test/fakes/fake_purchases.dart';

String library() {
  final name = Platform.isMacOS
      ? 'librouting_flutter.dylib'
      : Platform.isWindows
      ? 'routing_flutter.dll'
      : 'librouting_flutter.so';
  return '../../crates/target/release/$name';
}

/// Any answer the adapter can read: the routing crate's synthetic driving answer. The
/// costing asked for doesn't change how an answer is read.
final answer = File(
  '../../crates/routing_flutter/fixtures/synthetic_osrm_congestion.json',
).readAsBytesSync();

// The navigation fixture's trip, in Andorra.
const from = LngLat(1.5211, 42.5078);
const to = LngLat(1.583, 42.5355);

const statuses = {
  'active': EntitlementStatus(EntitlementState.active),
  'active, offline': EntitlementStatus(EntitlementState.active, offline: true),
  'loading': EntitlementStatus.loading,
  'inactive': EntitlementStatus(EntitlementState.inactive),
  'inactive, offline': EntitlementStatus(
    EntitlementState.inactive,
    offline: true,
  ),
  'unavailable': EntitlementStatus.unavailable,
};

/// The hosted router's [OnlineRouteSource], with the entitlement [premium] says, and
/// the bodies it posts.
(OnlineRouteSource, List<Map<String, Object?>>) online(
  EntitlementStatus Function() premium,
) {
  final sent = <Map<String, Object?>>[];
  final router = OnlineRouter(
    Uri.parse('https://router.test/routing'),
    client: MockClient((request) async {
      sent.add(jsonDecode(request.body) as Map<String, Object?>);
      return http.Response.bytes(answer, 200);
    }),
  );
  return (
    OnlineRouteSource(
      router,
      settings: SettingsStore.inMemory(),
      premium: premium,
    ),
    sent,
  );
}

/// The device's router, keeping what it's asked.
class RecordingRouter implements OfflineRouter {
  final sent = <Map<String, Object?>>[];

  @override
  Future<RouterResponse> route({required List<int> body}) async {
    sent.add(jsonDecode(utf8.decode(body)) as Map<String, Object?>);
    return RouterResponse(status: 200, body: answer);
  }

  @override
  bool get isDisposed => false;

  @override
  void dispose() {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

/// An offline area that holds every place, routed by [offlineRouter].
class FakeArea implements OfflineArea {
  FakeArea(this.offlineRouter);

  final OfflineRouter offlineRouter;

  @override
  Future<bool> covers(double lat, double lng) async => true;

  @override
  Future<R> useRouter<R>(Future<R> Function(OfflineRouter router) work) =>
      work(offlineRouter);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

/// Checks that every one of [sent] departs now, keeping the bidirectional search.
void expectDepartsNow(List<Map<String, Object?>> sent) {
  expect(sent, isNotEmpty);
  for (final body in sent) {
    expect(body['date_time'], {'type': 0}, reason: '${body['costing']}');
    expect(body['prioritize_bidirectional'], isTrue);
  }
}

Future<DirectionsRequest> rerouteRequest(DirectionsAdapter adapter) async =>
    adapter.request(from: directionsPoint(from), to: directionsPoint(to));

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() async {
    await RustLib.init(externalLibrary: ExternalLibrary.open(library()));
  });

  group('the hosted router', () {
    for (final MapEntry(key: name, value: status) in statuses.entries) {
      final live = status.unlocked;
      final expected = live ? 'auto_traffic' : 'auto';

      test('drives by $expected while premium is $name', () async {
        final (source, sent) = online(() => status);
        final routes = await source.routes(
          mode: TravelMode.driving,
          wheelchair: false,
          from: from,
          to: to,
        );
        expect(routes, isNotEmpty);
        await source.reroute(
          mode: TravelMode.driving,
          wheelchair: false,
          from: from,
          to: to,
          request: rerouteRequest,
        );
        expect(sent.map((body) => body['costing']), [expected, expected]);
        // The request is otherwise as for `auto`: departing now, no other options.
        expectDepartsNow(sent);
        expect(sent.first['costing_options'], isNull);
        expect(sent.first['alternates'], ValhallaAdapters.alternates);
        expect(sent.last['alternates'], 0);
      });

      test(
        'walks, cycles and rolls as before while premium is $name',
        () async {
          final (source, sent) = online(() => status);
          for (final (mode, wheelchair) in [
            (TravelMode.walking, false),
            (TravelMode.walking, true),
            (TravelMode.cycling, false),
            // Wheelchair means nothing for cycling.
            (TravelMode.cycling, true),
          ]) {
            await source.routes(
              mode: mode,
              wheelchair: wheelchair,
              from: from,
              to: to,
            );
            await source.reroute(
              mode: mode,
              wheelchair: wheelchair,
              from: from,
              to: to,
              request: rerouteRequest,
            );
          }
          expect(sent.map((body) => body['costing']), [
            ...['pedestrian', 'pedestrian'],
            ...['pedestrian', 'pedestrian'],
            ...['bicycle', 'bicycle'],
            ...['bicycle', 'bicycle'],
          ]);
          expect(
            sent.map(
              (body) =>
                  (body['costing_options'] as Map?)?['pedestrian']?['type'],
            ),
            [null, null, 'wheelchair', 'wheelchair', null, null, null, null],
          );
          expectDepartsNow(sent);
        },
      );
    }

    test('a purchase or a lapse changes the next request', () async {
      final store = FakePurchases(holdInfo: true);
      final entitlements = Entitlements(store);
      addTearDown(entitlements.dispose);
      final (source, sent) = online(() => entitlements.status);
      Future<void> drive() => source.routes(
        mode: TravelMode.driving,
        wheelchair: false,
        from: from,
        to: to,
      );
      Future<void> reroute() => source.reroute(
        mode: TravelMode.driving,
        wheelchair: false,
        from: from,
        to: to,
        request: rerouteRequest,
      );

      // The store hasn't answered, and isn't waited for.
      final starting = entitlements.start();
      await drive();
      expect(entitlements.status.state, EntitlementState.loading);

      store.answerInfo(const PremiumInfo(active: false));
      await starting;
      await drive();

      store.update(const PremiumInfo(active: true));
      await pumpEventQueue();
      expect(entitlements.status.unlocked, isTrue);
      await drive();
      // A reroute under way: the entitlement as it is now.
      await reroute();

      store.update(const PremiumInfo(active: false));
      await pumpEventQueue();
      await drive();
      await reroute();

      expect(sent.map((body) => body['costing']), [
        'auto',
        'auto',
        'auto_traffic',
        'auto_traffic',
        'auto',
        'auto',
      ]);
      expectDepartsNow(sent);
    });
  });

  test("the device's router always drives by auto, departing now", () async {
    final router = RecordingRouter();
    final offline = OfflineRouteSource(
      () async => FakeArea(router),
      settings: SettingsStore.inMemory(),
    );
    // The hosted router would drive with live traffic: offline mode is on.
    final (hosted, sentOnline) = online(
      () => const EntitlementStatus(EntitlementState.active),
    );
    final mode = OfflineMode(SettingsStore.inMemory());
    await mode.set(true);
    final source = ModeRouteSource(
      offline: offline,
      online: hosted,
      offlineMode: mode,
    );
    for (final (travel, wheelchair) in [
      (TravelMode.driving, false),
      (TravelMode.walking, false),
      (TravelMode.walking, true),
      (TravelMode.cycling, false),
    ]) {
      await source.routes(
        mode: travel,
        wheelchair: wheelchair,
        from: from,
        to: to,
      );
      await source.reroute(
        mode: travel,
        wheelchair: wheelchair,
        from: from,
        to: to,
        request: rerouteRequest,
      );
    }
    expect(sentOnline, isEmpty);
    expect(router.sent.map((body) => body['costing']), [
      'auto',
      'auto',
      'pedestrian',
      'pedestrian',
      'pedestrian',
      'pedestrian',
      'bicycle',
      'bicycle',
    ]);
    expect(
      router.sent.map(
        (body) => (body['costing_options'] as Map?)?['pedestrian']?['type'],
      ),
      [null, null, null, null, 'wheelchair', 'wheelchair', null, null],
    );
    expectDepartsNow(router.sent);
  });
}
