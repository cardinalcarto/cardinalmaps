import 'dart:convert';

import 'package:cardinal/shared_maps/delivery.dart';
import 'package:cardinal/shared_maps/link.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  String fragment(int version, int role) => base64Url
      .encode([version, role, ...List.generate(128, (i) => i)])
      .replaceAll('=', '');

  test('the access request stays in the fragment', () {
    final bytes = fragment(1, 0);
    final url = SharedMapLink.url(bytes);
    expect(
      url.replace(fragment: '').toString().split('#').first,
      'https://cardinal.place/map/join',
    );
    expect(SharedMapLink.parse(url)!.map, '000102030405060708090a0b0c0d0e0f');
    final handoff = SharedMapLink.parse(
      url.replace(host: 'open.cardinal.place'),
    )!;
    expect(handoff.fragment, bytes);
    expect(handoff.issuer, hasLength(64));
    expect(handoff.toString(), isNot(contains(bytes)));
  });

  test(
    'pasting a titled share accepts its link, never the caption as data',
    () {
      final url = SharedMapLink.url(fragment(1, 0));
      final text = SharedMapLink.shareText('🌱 Garden club', url);
      expect(text, '🌱 Garden club · Cardinal Maps\n$url');
      final caption = SharedMapLink.shareText('Trips https://example.org', url);
      expect(caption, 'Trips https: //example.org · Cardinal Maps\n$url');
      expect(SharedMapLink.fromPaste(caption)?.fragment, url.fragment);
      for (final message in [
        url.toString(),
        text,
        text.replaceAll('\n', ''),
        text.replaceAll('\n', '\r\n'),
        url.replace(query: 'open=1').toString(),
        url.replace(query: 'app=test&open=1').toString(),
      ]) {
        expect(SharedMapLink.fromPaste(message)?.fragment, url.fragment);
      }
      expect(SharedMapLink.fromPaste('$url · Cardinal Maps\n$url'), isNull);
      expect(
        SharedMapLink.fromPaste(
          'Garden · Cardinal Maps\n${url.replace(host: 'example.org')}',
        ),
        isNull,
      );
      expect(
        SharedMapLink.fromPaste('Garden · Cardinal Maps\n$url $url'),
        isNull,
      );
    },
  );

  test('rejects wrong origins, roles, encoding and route shapes', () {
    final url = SharedMapLink.url(fragment(1, 0));
    for (final bad in [
      url.replace(scheme: 'http'),
      url.replace(host: 'cardinal.place.invalid'),
      url.replace(userInfo: 'fake'),
      url.replace(port: 8443),
      url.replace(path: '/map/join/'),
      url.replace(query: 'key=x'),
      url.replace(query: 'open=1&key=x'),
      url.replace(query: 'open=1&open=1'),
      url.replace(host: 'open.cardinal.place', query: 'open=1'),
      url.replace(fragment: fragment(2, 0)),
      url.replace(fragment: fragment(1, 1)),
      url.replace(fragment: fragment(1, 2)),
      url.replace(fragment: fragment(1, 3)),
      url.replace(fragment: 'bad'),
      url.replace(fragment: 'x' * 174),
      url.replace(fragment: '${fragment(1, 0).substring(0, 173)}B'),
    ]) {
      expect(SharedMapLink.parse(bad), isNull);
    }
  });

  test('HTTPS endpoint or local development, no credentials or query', () {
    for (final server in [
      'https://api.example.com/share/',
      'http://127.0.0.1:8788',
      'http://localhost:8788',
      'http://[::1]',
    ]) {
      final base = deliveryEndpoint(server);
      expect(base, isNotNull);
      expect(base!.path.endsWith('/'), isFalse);
    }
    for (final server in [
      '',
      'http://api.example.com',
      'http://10.0.2.2:8788',
      'http://127.0.0.1.example.org',
      'file:///store',
      'https://user@example.org',
      'https://example.org/abc#key',
      'https://example.org?q=test',
    ]) {
      expect(deliveryEndpoint(server), isNull);
    }
  });
}
