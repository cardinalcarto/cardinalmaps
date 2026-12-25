import 'dart:async';
import 'dart:convert';

import 'package:cardinal/explore/explore.dart';
import 'package:cardinal/geocoder/geocoder.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/user_agent.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geocoder/geocoder.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

const _view = (
  west: -122.3456789,
  south: 47.6123456,
  east: -122.3301234,
  north: 47.6254321,
);

Map<String, Object> _poi(String id, double lon, [double lat = 47.62]) => {
  'id': id,
  'kind': 'poi',
  'center': [lon, lat],
  'name': 'Café $id',
  'osm': {
    'tags': {'amenity': 'cafe'},
  },
};

/// Stand in for the mobile classifier, keeping the real controller and HTTP client.
class _Source extends ExploreSource {
  _Source({
    required super.online,
    required super.offlineMode,
    required super.viewport,
  });

  @override
  Future<ExploreResponse> plan(List<String> selected, String? search) async {
    final offline = await offlineMode!.current();
    return (
      plan: ExplorePlan(
        requestChips: [
          if (selected.contains('restaurant') && selected.contains('coffee'))
            'coffee | restaurant'
          else
            ...selected,
          if (search == 'private input') 'pizza | pasta',
        ],
        choices: search == 'undecided'
            ? const [
                ExploreChoice(label: 'Pizza', expression: 'pizza'),
                ExploreChoice(label: 'Pasta', expression: 'pasta'),
              ]
            : const [ExploreChoice(label: 'Coffee', expression: 'coffee')],
        selection: search == 'private input'
            ? const ExploreChoice(label: 'Dining', expression: 'pizza | pasta')
            : null,
      ),
      results: offline && selected.isNotEmpty
          ? (
              places: [
                Place(
                  id: 'local:1',
                  kind: 'poi',
                  center: const LngLat(-122.34, 47.62),
                ),
              ],
              message: null,
            )
          : null,
    );
  }
}

void main() {
  late OfflineMode mode;
  late Viewport view;
  setUp(() {
    mode = OfflineMode.fixed(false);
    view = _view;
    debugUserAgent = 'Cardinal/1';
  });
  tearDown(() {
    mode.dispose();
    debugUserAgent = null;
  });

  ExploreController controller(http.Client client) {
    final online = OnlineGeocoder(
      Uri.parse('https://example.org/geocoder/'),
      client: client,
    );
    addTearDown(online.close);
    final controller = ExploreController(
      _Source(online: online, offlineMode: mode, viewport: () => view),
    );
    addTearDown(controller.dispose);
    return controller;
  }

  test(
    'sends exact bounds and refetches after a pan within one Search cell',
    () async {
      final requests = <http.Request>[];
      final filters = controller(
        MockClient((request) async {
          requests.add(request);
          return http.Response.bytes(
            utf8.encode(
              jsonEncode({
                'results': [
                  if (requests.length == 1)
                    _poi('poi:1', -122.34)
                  else
                    _poi('poi:2', -122.31),
                ],
              }),
            ),
            200,
          );
        }),
      );
      filters.refresh();
      await pumpEventQueue();
      expect(requests, isEmpty);
      filters.add(filters.suggestions.single);
      await pumpEventQueue();
      final request = requests.single;
      expect(request.method, 'POST');
      expect(request.url.toString(), 'https://example.org/geocoder/v1/explore');
      expect(request.headers['content-type'], startsWith('application/json'));
      expect(request.headers['user-agent'], 'Cardinal/1');
      expect(jsonDecode(request.body), {
        'chips': ['coffee'],
        'bbox': [-122.3456789, 47.6123456, -122.3301234, 47.6254321],
        'lang': isA<String>(),
        'limit': 50,
      });
      expect(filters.results!.places.single.name, 'Café poi:1');
      view = (west: -122.32, south: 47.61, east: -122.305, north: 47.63);
      filters.viewportChanged();
      await pumpEventQueue();
      expect(filters.results!.places.single.id, 'poi:2');
      expect(requests, hasLength(2));
      expect(jsonDecode(requests.last.body)['bbox'], [
        -122.32,
        47.61,
        -122.305,
        47.63,
      ]);
      filters.refresh('uncertain input');
      await pumpEventQueue();
      expect(filters.results!.places.single.id, 'poi:2');
      expect(requests, hasLength(2));
      filters.refresh('private input');
      await pumpEventQueue();
      expect(jsonDecode(requests.last.body)['chips'], [
        'coffee',
        'pizza | pasta',
      ]);
      expect(requests.last.body, isNot(contains('private input')));
      expect(requests, hasLength(3));
    },
  );

  test(
    'clips both sides of the date line and retries a failed request',
    () async {
      view = (west: 179.93, south: 47.56, east: -179.98, north: 47.64);
      var calls = 0;
      late Object bbox;
      final filters = controller(
        MockClient((request) async {
          if (++calls == 1) return http.Response('unavailable', 503);
          bbox = jsonDecode(request.body)['bbox'];
          return http.Response.bytes(
            utf8.encode(
              jsonEncode({
                'results': [
                  _poi('poi:1', 179.95),
                  _poi('poi:2', -179.99),
                  _poi('poi:3', -179.96),
                ],
              }),
            ),
            200,
          );
        }),
      );
      filters.refresh('private input');
      await pumpEventQueue();
      expect(filters.canRetry, isTrue);
      expect(filters.active.single.label, 'Dining');
      filters.refresh(filters.pending);
      await pumpEventQueue();
      expect(bbox, [179.93, 47.56, -179.98, 47.64]);
      expect(filters.canRetry, isFalse);
      expect(filters.results!.places.map((p) => p.id), ['poi:1', 'poi:2']);
    },
  );

  test(
    'pans reuse the grouped request while each place chip is removable',
    () async {
      final requests = <Object?>[];
      final filters = controller(
        MockClient((request) async {
          requests.add(jsonDecode(request.body)['chips']);
          return http.Response('{"results":[]}', 200);
        }),
      );
      const coffee = (label: 'Coffee', expression: 'coffee');
      const restaurant = (label: 'Restaurant', expression: 'restaurant');
      filters.add(coffee);
      await pumpEventQueue();
      filters.add(restaurant);
      await pumpEventQueue();
      expect(filters.active, [coffee, restaurant]);
      filters.viewportChanged();
      await pumpEventQueue();
      filters.remove(coffee);
      await pumpEventQueue();
      expect(requests, [
        ['coffee'],
        ['coffee | restaurant'],
        ['coffee | restaurant'],
        ['restaurant'],
      ]);
    },
  );

  test(
    'restoring an ambiguous search keeps pins for the accepted chips',
    () async {
      final requests = <Object?>[];
      final filters = controller(
        MockClient((request) async {
          requests.add(jsonDecode(request.body)['chips']);
          return http.Response.bytes(
            utf8.encode(
              jsonEncode({
                'results': [_poi('poi:1', -122.34)],
              }),
            ),
            200,
          );
        }),
      );
      filters.active.addAll([
        (label: 'Coffee', expression: 'coffee'),
        (label: 'Restaurant', expression: 'restaurant'),
      ]);
      filters.refresh('undecided');
      await pumpEventQueue();
      expect(requests, [
        ['coffee | restaurant'],
      ]);
      expect(filters.pending, 'undecided');
      expect(filters.choosing, isTrue);
      expect(filters.suggestions.map((chip) => chip.expression), [
        'pizza',
        'pasta',
      ]);
      expect(filters.results!.places.single.id, 'poi:1');
    },
  );

  test(
    'a successful pan clears a places error and keeps pending choices',
    () async {
      var calls = 0;
      final filters = controller(
        MockClient((request) async {
          if (++calls == 2) return http.Response('unavailable', 503);
          return http.Response.bytes(
            utf8.encode(
              jsonEncode({
                'results': [_poi('poi:$calls', -122.34)],
              }),
            ),
            200,
          );
        }),
      );
      filters.add((label: 'Coffee', expression: 'coffee'));
      await pumpEventQueue();
      filters.refresh('undecided');
      await pumpEventQueue();
      expect(filters.results!.places.single.id, 'poi:1');
      filters.viewportChanged();
      await pumpEventQueue();
      expect(filters.results, isNull);
      expect(filters.canRetry, isTrue);
      filters.viewportChanged();
      await pumpEventQueue();
      expect(filters.results!.places.single.id, 'poi:3');
      expect(filters.canRetry, isFalse);
      expect(filters.message, isNull);
      expect(filters.pending, 'undecided');
      expect(filters.suggestions.map((chip) => chip.expression), [
        'pizza',
        'pasta',
      ]);
    },
  );

  test('a pan during classification refreshes accepted chips for an ambiguous search', () async {
    final stalled = Completer<http.Response>();
    var calls = 0;
    final filters = controller(
      MockClient((request) async {
        if (++calls == 2) return stalled.future;
        final west = jsonDecode(request.body)['bbox'][0] as double;
        return http.Response.bytes(
          utf8.encode(
            jsonEncode({
              'results': [_poi('poi:$west', west)],
            }),
          ),
          200,
        );
      }),
    );
    filters.add((label: 'Coffee', expression: 'coffee'));
    await pumpEventQueue();
    filters.refresh('undecided');
    view = (west: -122.33, south: 47.61, east: -122.32, north: 47.63);
    filters.viewportChanged();
    await pumpEventQueue();
    expect(calls, 2);
    expect(filters.results, isNull);
    view = (west: -122.32, south: 47.61, east: -122.305, north: 47.63);
    filters.viewportChanged();
    await pumpEventQueue();
    stalled.complete(http.Response('unavailable', 503));
    await pumpEventQueue();
    expect(filters.canRetry, isFalse);
    expect(filters.choosing, isTrue);
    expect(filters.results!.places.single.id, 'poi:-122.32');
  });

  test(
    'a stalled pan never blocks newer bounds or clears their results',
    () async {
      final replies = <Completer<http.StreamedResponse>>[];
      final boxes = <Object?>[];
      final aborted = <int>[];
      final filters = controller(
        MockClient.streaming((request, body) async {
          final index = replies.length;
          final reply = Completer<http.StreamedResponse>();
          replies.add(reply);
          (request as http.AbortableRequest).abortTrigger!.then(
            (_) => aborted.add(index),
          );
          boxes.add(jsonDecode(await body.bytesToString())['bbox']);
          return reply.future;
        }),
      );
      void respond(int index, double lon) {
        final body = jsonEncode({
          'results': [_poi('poi:$index', lon)],
        });
        replies[index].complete(
          http.StreamedResponse(Stream.value(utf8.encode(body)), 200),
        );
      }

      filters.add((label: 'Coffee', expression: 'coffee'));
      await pumpEventQueue();
      respond(0, -122.34);
      await pumpEventQueue();
      for (var i = 1; i <= 3; i++) {
        view = (west: -122.0 + i, south: 47.61, east: -121.9 + i, north: 47.63);
        filters.viewportChanged();
        await pumpEventQueue();
        expect(boxes.last, [view.west, view.south, view.east, view.north]);
      }
      expect(replies, hasLength(4));
      expect(aborted, [2]);
      respond(3, -118.95);
      await pumpEventQueue();
      expect(aborted, [2, 1]);
      expect(filters.results!.places.single.id, 'poi:3');
      replies[1].completeError(TimeoutException('stalled pan'));
      respond(2, -119.95);
      await pumpEventQueue();
      expect(filters.canRetry, isFalse);
      expect(filters.results!.places.single.id, 'poi:3');
    },
  );

  test(
    'a slow result can update pins while the next pan is in flight',
    () async {
      final replies = <Completer<http.Response>>[];
      final filters = controller(
        MockClient((request) {
          final reply = Completer<http.Response>();
          replies.add(reply);
          return reply.future;
        }),
      );
      filters.add((label: 'Coffee', expression: 'coffee'));
      await pumpEventQueue();
      filters.viewportChanged();
      await pumpEventQueue();
      expect(replies, hasLength(2));
      for (final (i, reply) in replies.indexed) {
        reply.complete(
          http.Response.bytes(
            utf8.encode(
              jsonEncode({
                'results': [_poi('poi:$i', -122.34)],
              }),
            ),
            200,
          ),
        );
        await pumpEventQueue();
        expect(filters.results!.places.single.id, 'poi:$i');
      }
    },
  );

  test('going offline aborts HTTP and discards a late reply', () async {
    final lateReply = Completer<http.StreamedResponse>();
    var aborted = false;
    var calls = 0;
    final filters = controller(
      MockClient.streaming((request, body) async {
        calls++;
        (request as http.AbortableRequest).abortTrigger!.then(
          (_) => aborted = true,
        );
        return lateReply.future;
      }),
    );
    filters.add((label: 'Coffee', expression: 'coffee'));
    await pumpEventQueue();
    expect(calls, 1);
    await mode.set(true);
    filters.modeChanged();
    await pumpEventQueue();
    expect(aborted, isTrue);
    lateReply.complete(
      http.StreamedResponse(Stream.value(utf8.encode('{"results":[]}')), 200),
    );
    await pumpEventQueue();
    expect(filters.results!.places.single.id, 'local:1');
    expect(calls, 1);
  });
}
