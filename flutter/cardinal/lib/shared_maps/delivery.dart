import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/foundation.dart' show kReleaseMode;
import 'package:http/http.dart' as http;
import 'package:shared_maps/shared_maps.dart';

import '../user_agent.dart';

/// The delivery base URL is a build setting. Never take it from a map or
/// invitation. Allow plain HTTP only on loopback in development builds.
Uri? deliveryEndpoint(String url) {
  final uri = Uri.tryParse(url);
  if (uri == null ||
      !uri.hasAuthority ||
      uri.host.isEmpty ||
      uri.userInfo.isNotEmpty ||
      uri.hasFragment ||
      uri.hasQuery) {
    return null;
  }
  const local = {'127.0.0.1', 'localhost', '::1'};
  final development =
      !kReleaseMode && uri.scheme == 'http' && local.contains(uri.host);
  if (uri.scheme != 'https' && !development) return null;
  return uri.replace(path: uri.path.replaceFirst(RegExp(r'/+$'), ''));
}

typedef DeliveryReply = ({int status, Uint8List bytes, Duration? retryAfter});

/// Each response is bounded before it is copied to native code. The largest
/// includes one encrypted Commit and its admission snapshot.
class MapDelivery {
  MapDelivery(Uri endpoint, {http.Client? client})
    : base =
          deliveryEndpoint(endpoint.toString()) ??
          (throw const FormatException('Invalid delivery endpoint')),
      _client = cardinalHttpClient(client);

  final Uri base;
  final http.Client _client;
  // An explicit action list also keeps profile text, map IDs and invitation
  // fragments out of URLs. Only three responses carry large binary fields.
  static const _limits = {
    '/v1/maps/create': 256,
    '/v1/maps/append': 256,
    '/v1/maps/withdraw': 256,
    '/v1/maps/close': 256,
    '/v1/maps/join': 256,
    '/v1/maps/decline': 256,
    '/v1/maps/cancel': 256,
    '/v1/maps/report': 256,
    '/v1/maps/fetch': 24 << 20,
    '/v1/maps/status': 24 << 20,
    '/v1/maps/waiting': 12 << 20,
  };
  static const _idle = Duration(seconds: 30);

  // A full page can take longer than 30 seconds over a mobile connection.
  // Bound stalls separately from total time spent on this map.
  Future<DeliveryReply> send(Outgoing outgoing) async {
    final abort = Completer<void>();
    try {
      return await _send(
        outgoing,
        abort.future,
      ).timeout(const Duration(minutes: 5));
    } on Object {
      // Future.timeout alone leaves the underlying request running.
      abort.complete();
      rethrow;
    }
  }

  Future<DeliveryReply> _send(Outgoing outgoing, Future<void> abort) async {
    final maxBytes = _limits[outgoing.path];
    if (maxBytes == null) throw const FormatException('Invalid action');
    final request =
        http.AbortableRequest(
            'POST',
            base.replace(path: base.path + outgoing.path),
            abortTrigger: abort,
          )
          ..followRedirects = false
          ..headers['Content-Type'] = 'application/octet-stream'
          ..headers['Cache-Control'] = 'no-store'
          ..bodyBytes = outgoing.bytes;
    final response = await _client.send(request).timeout(_idle);
    final status = response.statusCode;
    if (status == 429 || status == 503) {
      // Ignore proxy error pages. These statuses can never retire local work.
      await response.stream.listen(null).cancel();
      final seconds = int.tryParse(response.headers['retry-after'] ?? '');
      final delay = seconds != null && seconds > 0
          ? seconds.clamp(1, 86400)
          : 30;
      return (
        status: status,
        bytes: Uint8List(0),
        retryAfter: Duration(seconds: delay),
      );
    }
    final limit = status == 200 ? maxBytes : 256;
    final bytes = BytesBuilder(copy: false);
    await for (final chunk in response.stream.timeout(_idle)) {
      if (bytes.length + chunk.length > limit) {
        throw const FormatException('Response too large');
      }
      bytes.add(chunk);
    }
    return (status: status, bytes: bytes.takeBytes(), retryAfter: null);
  }

  void close() => _client.close();
}
