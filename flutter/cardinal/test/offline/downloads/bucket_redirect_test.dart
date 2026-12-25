import 'dart:io';

import 'package:cardinal/offline/downloads/bucket.dart';
import 'package:cardinal/user_agent.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('public origin 307 preserves release reads across hosts', () async {
    debugUserAgent = 'Cardinal/1.0';
    addTearDown(() => debugUserAgent = null);
    final storage = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => storage.close(force: true));
    final origin = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => origin.close(force: true));
    origin.listen((request) async {
      await request.response.redirect(
        Uri.parse('http://127.0.0.1:${storage.port}${request.uri.path}'),
        status: HttpStatus.temporaryRedirect,
      );
    });
    final requests = <(String, String, String?, String?)>[];
    storage.listen((request) async {
      requests.add((
        request.method,
        request.uri.path,
        request.headers.value('range'),
        request.headers.value('if-match'),
      ));
      final response = request.response;
      if (request.method == 'HEAD') {
        response.contentLength = 100;
      } else if (request.uri.path.endsWith('.json')) {
        response.write('{}');
      } else {
        response.statusCode = HttpStatus.partialContent;
        response.headers.set('content-range', 'bytes 2-3/100');
        response.add([2, 3]);
      }
      await response.close();
    });
    final bucket = Bucket(
      Uri.parse('http://localhost:${origin.port}/releases'),
    );
    addTearDown(bucket.close);
    expect(await bucket.releasePointer(), isEmpty);
    expect((await bucket.head('tiles'))?.bytes, 100);
    final range = await bucket.range('tiles', 2, 2, ifMatch: '"abc"');
    expect(range.bytes, [2, 3]);
    const pointer = bool.fromEnvironment('CARDINAL_CANARY_RELEASES')
        ? 'canary.json'
        : 'latest.json';
    expect(requests, [
      ('GET', '/releases/$pointer', null, null),
      ('HEAD', '/releases/tiles', null, null),
      ('GET', '/releases/tiles', 'bytes=2-3', '"abc"'),
    ]);
  });
}
