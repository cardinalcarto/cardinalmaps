import 'dart:async';
import 'dart:typed_data';

import 'package:cardinal/shared_maps/delivery.dart';
import 'package:cardinal/user_agent.dart';
import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:shared_maps/shared_maps.dart';

void main() {
  final fetch = Outgoing(path: '/v1/maps/fetch', bytes: Uint8List(0));

  // Complete cancellation in the simulated clock's zone as well.
  StreamController<List<int>> body() => StreamController(onCancel: () async {});

  MapDelivery client(Stream<List<int>> stream) {
    debugUserAgent = 'Cardinal/1';
    addTearDown(() => debugUserAgent = null);
    final delivery = MapDelivery(
      Uri.https('maps.example'),
      client: MockClient.streaming(
        (_, _) async => http.StreamedResponse(stream, 200),
      ),
    );
    addTearDown(delivery.close);
    return delivery;
  }

  test('a slow download can continue while making progress', () {
    fakeAsync((time) {
      final stream = body();
      DeliveryReply? reply;
      client(stream.stream).send(fetch).then((value) => reply = value);
      time.flushMicrotasks();
      expect(stream.hasListener, isTrue);
      for (var i = 0; i < 3; i++) {
        time.elapse(const Duration(seconds: 15));
        stream.add([i]);
      }
      stream.close();
      time.flushMicrotasks();
      expect(reply?.bytes, [0, 1, 2]);
    });
  });

  test('a stalled download releases its stream', () {
    fakeAsync((time) {
      final stream = body();
      Object? error;
      client(stream.stream)
          .send(fetch)
          .then<void>(
            (_) => fail('Expected a timeout'),
            onError: (Object e) => error = e,
          );
      time.flushMicrotasks();
      expect(stream.hasListener, isTrue);
      stream.add([1]);
      time.elapse(const Duration(seconds: 31));
      expect(error, isA<TimeoutException>());
      expect(stream.hasListener, isFalse);
      stream.close();
    });
  });

  test(
    'only documented actions can be sent to the configured endpoint',
    () async {
      expect(
        () => MapDelivery(Uri.http('maps.example')),
        throwsFormatException,
      );
      final stream = body();
      final transport = client(stream.stream);
      await expectLater(
        transport.send(Outgoing(path: '/v1/maps/other', bytes: Uint8List(0))),
        throwsFormatException,
      );
      expect(stream.hasListener, isFalse);
      unawaited(stream.close());
    },
  );

  test('a small acknowledgement has its own streaming bound', () async {
    final transport = client(
      Stream.fromIterable([
        Uint8List(256),
        [1],
      ]),
    );
    final append = Outgoing(path: '/v1/maps/append', bytes: Uint8List(0));
    await expectLater(transport.send(append), throwsFormatException);
  });

  test('a timed out upload signals cancellation to the HTTP client', () {
    fakeAsync((time) {
      debugUserAgent = 'Cardinal/1';
      addTearDown(() => debugUserAgent = null);
      var aborted = false;
      final transport = MapDelivery(
        Uri.https('maps.example'),
        client: MockClient.streaming((request, _) async {
          await (request as http.AbortableRequest).abortTrigger;
          aborted = true;
          throw TimeoutException('Cancelled');
        }),
      );
      addTearDown(transport.close);
      Object? error;
      transport
          .send(fetch)
          .then<void>(
            (_) => fail('Expected a timeout'),
            onError: (Object e) => error = e,
          );
      time.elapse(const Duration(seconds: 31));
      expect(error, isA<TimeoutException>());
      expect(aborted, isTrue);
    });
  });

  test('backoff honors bounded delays and discards error pages', () async {
    debugUserAgent = 'Cardinal/1';
    addTearDown(() => debugUserAgent = null);
    for (final (status, header, seconds) in [
      (429, '120', 120),
      (429, '999999', 86400),
      (503, 'unknown', 30),
    ]) {
      final transport = MapDelivery(
        Uri.https('maps.example'),
        client: MockClient(
          (_) async => http.Response(
            'service busy',
            status,
            headers: {'retry-after': header},
          ),
        ),
      );
      addTearDown(transport.close);
      final reply = await transport.send(fetch);
      expect(reply.status, status);
      expect(reply.bytes, isEmpty);
      expect(reply.retryAfter, Duration(seconds: seconds));
    }
  });
}
