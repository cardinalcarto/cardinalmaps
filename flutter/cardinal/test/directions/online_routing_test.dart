import 'dart:async';
import 'dart:convert';

import 'package:cardinal/directions/online_routing.dart';
import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/directions/transit_plan.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/store/store.dart' show LngLat, SettingsStore;
import 'package:cardinal/transit/nearby_source.dart';
import 'package:cardinal/transit/nearby_transit.dart';
import 'package:cardinal/user_agent.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes/fake_nearby.dart';
import '../fakes/fake_transit.dart';

const _from = LngLat(2.3376, 48.8606);
const _to = LngLat(2.3730, 48.8443);

/// A router at `https://api.example.org/routing/transit` answering every question with
/// [answer], keeping what it was asked in [asked].
OnlineRouter _router(
  List<http.Request> asked,
  http.Response Function(http.Request) answer, {
  Duration timeout = const Duration(seconds: 20),
}) => OnlineRouter(
  Uri.parse('https://api.example.org/routing/transit'),
  timeout: timeout,
  client: MockClient((request) async {
    asked.add(request);
    return answer(request);
  }),
);

http.Response _json(Object? body, [int status = 200]) => http.Response.bytes(
  utf8.encode(jsonEncode(body)),
  status,
  headers: {'content-type': 'application/json'},
);

void main() {
  setUp(() => debugUserAgent = 'Cardinal/0.2.0+2');
  tearDown(() => debugUserAgent = null);

  test('paths go under the base, with or without its trailing slash', () {
    expect(
      OnlineRouter(Uri.parse('https://api.example.org/routing')).url('/route'),
      Uri.parse('https://api.example.org/routing/route'),
    );
    expect(
      OnlineRouter(Uri.parse('https://api.example.org/routing/transit/'))
          .url('/plan'),
      Uri.parse('https://api.example.org/routing/transit/plan'),
    );
  });

  test('only driving with premium active asks for live traffic', () {
    // The request bodies themselves are checked in `test_rust/live_traffic_test.dart`.
    // Every state, with what driving asks for in it, as `docs/premium.md`'s table has it.
    const driving = [
      (EntitlementStatus(EntitlementState.active), 'auto_traffic'),
      (
        EntitlementStatus(EntitlementState.active, offline: true),
        'auto_traffic',
      ),
      (EntitlementStatus.loading, 'auto'),
      (EntitlementStatus(EntitlementState.inactive), 'auto'),
      (EntitlementStatus(EntitlementState.inactive, offline: true), 'auto'),
      (EntitlementStatus.unavailable, 'auto'),
    ];
    for (final (status, costing) in driving) {
      expect(
        onlineCosting(TravelMode.driving, status),
        costing,
        reason: '$status',
      );
      expect(onlineCosting(TravelMode.walking, status), 'pedestrian');
      expect(onlineCosting(TravelMode.cycling, status), 'bicycle');
    }
    // TravelMode itself is unchanged.
    expect(TravelMode.driving.costing, 'auto');
  });

  group('OnlineTransitSource', () {
    test('posts a plan to /plan, with the app\'s User-Agent and no real-time '
        'messages, and reads the answer', () async {
      final asked = <http.Request>[];
      final source = OnlineTransitSource(
        _router(asked, (_) => _json(fakePlanJson())),
      );
      final plan = await source.plan(
        access: TransitAccess.walking,
        from: _from,
        to: _to,
      );
      expect(plan.journeys, isNotEmpty);
      final request = asked.single;
      expect(request.method, 'POST');
      expect(
        request.url,
        Uri.parse('https://api.example.org/routing/transit/plan'),
      );
      expect(request.headers['user-agent'], 'Cardinal/0.2.0+2');
      expect(jsonDecode(request.body), {
        'origin': {'lat': _from.lat, 'lon': _from.lon},
        'destination': {'lat': _to.lat, 'lon': _to.lon},
        'mode': TransitAccess.walking.mode,
      });
    });

    test("an error is the router's kind", () async {
      final source = OnlineTransitSource(
        _router(
          [],
          (_) => _json({
            'error': 'no street near the origin',
            'kind': 'no_street_nearby',
          }, 400),
        ),
      );
      await expectLater(
        source.plan(access: TransitAccess.walking, from: _from, to: _to),
        throwsA(
          isA<TransitPlanError>().having(
            (e) => e.kind,
            'kind',
            'no_street_nearby',
          ),
        ),
      );
    });

    test('a page from in front of the router is a failure', () async {
      final source = OnlineTransitSource(
        _router([], (_) => http.Response('<html>Bad gateway</html>', 502)),
      );
      await expectLater(
        source.plan(access: TransitAccess.walking, from: _from, to: _to),
        throwsA(
          isA<TransitPlanError>()
              .having((e) => e.kind, 'kind', 'failed')
              .having((e) => e.message, 'message', 'status 502'),
        ),
      );
    });

    test("a 499 is a failure, not a question the app gave up on", () async {
      final source = OnlineTransitSource(
        _router([], (_) => http.Response('', 499)),
      );
      await expectLater(
        source.plan(access: TransitAccess.walking, from: _from, to: _to),
        throwsA(
          isA<TransitPlanError>().having((e) => e.kind, 'kind', 'failed'),
        ),
      );
    });

    test('departures from an older router are unsupported', () async {
      final source = OnlineTransitSource(
        _router([], (_) => http.Response('not found', 404)),
      );
      await expectLater(
        source.departures(
          query: (
            feed: 'f',
            boardStopId: 'a',
            alightStopId: 'b',
            around: DateTime.utc(2026, 12, 5, 12),
            before: null,
            after: null,
            ready: null,
          ),
          access: TransitAccess.walking,
        ),
        throwsA(isA<TransitDeparturesUnsupported>()),
      );
    });

    test('abort ends the question', () async {
      final answer = Completer<http.Response>();
      final source = OnlineTransitSource(
        OnlineRouter(
          Uri.parse('https://api.example.org/routing/transit'),
          client: MockClient((_) => answer.future),
        ),
      );
      final abort = Completer<void>();
      final planning = source.plan(
        access: TransitAccess.walking,
        from: _from,
        to: _to,
        abort: abort.future,
      );
      abort.complete();
      await expectLater(planning, throwsA(isA<http.RequestAbortedException>()));
    });
  });

  test('OnlineNearbySource posts to /nearby and reads the answer', () async {
    final asked = <http.Request>[];
    final source = OnlineNearbySource(
      _router(asked, (_) => _json(snapshotNearbyJson())),
    );
    final nearby = await source.nearby(
      location: _from,
      access: TransitAccess.walking,
    );
    expect(nearby.routes, isNotEmpty);
    expect(
      asked.single.url,
      Uri.parse('https://api.example.org/routing/transit/nearby'),
    );
    expect(await source.realtimeArrived(), isFalse);
  });

  test(
    "ModeNearbySource's real-time arrivals are the last question's source's: "
    "never prepare's, and never the device's for a question online",
    () async {
      final mode = OfflineMode(SettingsStore.inMemory());
      await mode.set(true);
      final device = FakeNearbySource(
        immediately: NearbyTransit.decode(
          utf8.encode(jsonEncode(snapshotNearbyJson())),
        ),
      )..realtimeLanding = Completer<bool>();
      final landing = device.realtimeLanding!;
      final source = ModeNearbySource(
        offline: device,
        online: OnlineNearbySource(
          _router([], (_) => _json(snapshotNearbyJson())),
        ),
        offlineMode: mode,
      );
      await source.nearby(location: _from, access: TransitAccess.walking);
      landing.complete(true);
      expect(await source.realtimeArrived(), isTrue);

      await mode.set(false);
      source.prepare();
      await pumpEventQueue();
      // Opening asks nothing: the last question was still the device's.
      expect(await source.realtimeArrived(), isTrue);

      await source.nearby(location: _from, access: TransitAccess.walking);
      expect(await source.realtimeArrived(), isFalse);
    },
  );

  group('ModeTransitSource', () {
    test('goes online while offline mode is off', () async {
      final asked = <http.Request>[];
      final source = ModeTransitSource(
        offline: _Unreachable(),
        online: OnlineTransitSource(
          _router(asked, (_) => _json(fakePlanJson())),
        ),
        offlineMode: OfflineMode.fixed(false),
      );
      await source.plan(access: TransitAccess.walking, from: _from, to: _to);
      expect(asked, hasLength(1));
    });

    test('stays on the device while offline mode is on', () async {
      final asked = <http.Request>[];
      final source = ModeTransitSource(
        offline: _Unreachable(),
        online: OnlineTransitSource(
          _router(asked, (_) => _json(fakePlanJson())),
        ),
        offlineMode: OfflineMode.fixed(true),
      );
      await expectLater(
        source.plan(access: TransitAccess.walking, from: _from, to: _to),
        throwsA(isA<NoOfflineArea>()),
      );
      expect(asked, isEmpty);
    });

    test('stays on the device without a router', () async {
      final source = ModeTransitSource(
        offline: _Unreachable(),
        online: null,
        offlineMode: OfflineMode.fixed(false),
      );
      await expectLater(
        source.plan(access: TransitAccess.walking, from: _from, to: _to),
        throwsA(isA<NoOfflineArea>()),
      );
    });
  });
}

/// The device's transit, with no offline area.
class _Unreachable implements TransitSource {
  @override
  void prepare() {}

  @override
  Future<void> refreshRealtime() async {}

  @override
  Future<TransitPlan> plan({
    required TransitAccess access,
    required LngLat from,
    required LngLat to,
    Future<void>? abort,
  }) => throw const NoOfflineArea();

  @override
  dynamic noSuchMethod(Invocation invocation) => throw const NoOfflineArea();
}
