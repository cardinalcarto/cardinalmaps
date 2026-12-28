import 'dart:async';
import 'dart:convert';

import 'package:cardinal_address/lookup.dart';
import 'package:cryptography/dart.dart';
import 'package:material_ui/material_ui.dart';
import 'package:go_router/go_router.dart';

import 'geocoder/address.dart';
import 'geocoder/geocoder.dart';
import 'offline/offline_mode.dart';
import 'routes.dart';
import 'shared_maps/common.dart';
import 'shared_maps/link.dart';
import 'shared_maps/maps_page.dart';
import 'speech/shared_voice_page.dart';
import 'speech/voice_share.dart';
import 'store/store.dart';

const _host = 'cardinal.place';

/// Share POIs and areas by ID and addresses by their displayed text and pin.
/// Never include saved names, notes or the original search query.
Uri? sharePlaceLink(Place place) {
  if (place.isDroppedPin) {
    final coordinates = pinCoordinates(place.center);
    return coordinates == null ? null : Uri.https(_host, '/pin/$coordinates');
  }
  if (place.kind == 'address') {
    final address = place.isSharedAddress
        ? place.name
        : addressLines(place).join(', ');
    if (address == null || !_validAddress(address, place.center)) return null;
    final payload = _encode(_addressBytes(address, place.center));
    return payload.length <= _maxPayload
        ? Uri.https(_host, '/address/$payload')
        : null;
  }
  final prefix = switch (place.kind) {
    'poi' => 'poi',
    'admin' => 'wof',
    _ => null,
  };
  if (prefix == null || !place.id.startsWith('$prefix:')) return null;
  final digits = place.id.substring(prefix.length + 1);
  return isPublicPlaceId(place.id)
      ? Uri.https(_host, '/$prefix/$digits')
      : null;
}

// Same wire format and limits as deploy/cardinal-place/public/address.js.
const _maxPayload = 1536;
String _encode(List<int> bytes) => base64Url.encode(bytes).replaceAll('=', '');

final _unsafeText = RegExp(
  r'[\p{Cc}\p{Cs}\p{Zl}\p{Zp}\p{Bidi_Control}]',
  unicode: true,
);

bool _validAddress(String text, LngLat point) =>
    text.length <= 320 &&
    text.trim().isNotEmpty &&
    !_unsafeText.hasMatch(text) &&
    point.lat.abs() <= 90 &&
    point.lon.abs() <= 180;

List<int> _addressBytes(String address, LngLat point) => utf8.encode(
  jsonEncode({'address': address, 'lat': point.lat, 'lon': point.lon}),
);

AddressLookup? _sharedAddress(String payload) {
  if (payload.length > _maxPayload || !RegExp(r'^[\w-]+$').hasMatch(payload)) {
    return null;
  }
  try {
    final bytes = base64Url.decode(base64Url.normalize(payload));
    if (jsonDecode(utf8.decode(bytes)) case {
      'address': final String text,
      'lat': final num lat,
      'lon': final num lon,
    }) {
      final point = LngLat(lon.toDouble(), lat.toDouble());
      if (!_validAddress(text, point)) return null;
      return AddressLookup(text, point.lat, point.lon);
    }
  } on FormatException {
    return null;
  }
  return null;
}

Future<Place> _validatedAddress(AddressLookup lookup, Geocoder geocoder) async {
  final point = LngLat(lookup.lon, lookup.lat);
  final abort = Completer<void>();
  try {
    final results = await geocoder
        .searchSharedAddress(lookup, abort: abort.future)
        .timeout(
          const Duration(seconds: 5),
          onTimeout: () {
            abort.complete();
            return const <Place>[];
          },
        );
    final label = lookup.resolve(
      results.map(
        (p) => (
          kind: p.kind,
          lon: p.center.lon,
          lat: p.center.lat,
          address: postalAddress(p),
        ),
      ),
    );
    if (label != null) {
      // Keep verified units separate from one another and from saved pins.
      final digest = const DartSha256().hashSync(_addressBytes(label, point));
      return Place(
        id: 'local:address:${_encode(digest.bytes)}',
        kind: 'address',
        name: label,
        center: point,
      );
    }
  } on Object {
    // A failed lookup must never turn the supplied label into a place name.
  }
  return droppedPin(point)!;
}

/// Take public links before the router can treat their paths as internal routes.
/// Only place IDs enter router state. Never persist a voice key or map link.
class ShareLinkObserver with WidgetsBindingObserver {
  ShareLinkObserver(this.router);

  final GoRouter router;
  int _link = 0;

  // Restoration can leave the first frame without a navigator. Wait for the
  // frame that mounts it, without requesting more frames while waiting.
  void _whenReady(void Function(NavigatorState) open) {
    final binding = WidgetsBinding.instance;
    void afterFrame(Duration _) {
      final navigator = router.routerDelegate.navigatorKey.currentState;
      if (navigator == null) {
        binding.addPostFrameCallback(afterFrame);
      } else {
        open(navigator);
      }
    }

    binding.addPostFrameCallback(afterFrame);
    binding.ensureVisualUpdate();
  }

  @override
  Future<bool> didPushRouteInformation(
    RouteInformation routeInformation,
  ) async {
    var uri = routeInformation.uri;
    if (uri.scheme != 'https' && uri.scheme != 'http') return false;
    if (uri.scheme != 'https') return true;
    // The website hands off to either mobile platform on a second host.
    if (uri.authority == 'open.cardinal.place') uri = uri.replace(host: _host);
    if (uri.authority != _host) return true;
    final linkNumber = ++_link;
    if (uri.path == '/map/join') {
      final link = SharedMapLink.parse(uri);
      _whenReady((navigator) {
        unawaited(
          openSharedSheetFromOutside(
            navigator,
            JoinMapPage(link: link),
            stillWanted: () => _link == linkNumber,
          ),
        );
      });
      return true;
    }
    if (uri.path.startsWith('/voice/')) {
      final link = VoiceLink.parse(uri);
      _whenReady((navigator) {
        navigator.push(
          MaterialPageRoute<void>(builder: (_) => SharedVoicePage(link: link)),
        );
      });
      return true;
    }
    if (uri.path.split('/') case ['', 'pin', final coordinates]) {
      final pin = droppedPinFromCoordinates(coordinates);
      if (pin != null) _whenReady((_) => openPlaceFromMap(router, pin.id));
      return true;
    }
    if (uri.path.split('/') case ['', 'address', final payload]) {
      final lookup = _sharedAddress(payload);
      if (lookup != null) {
        _whenReady((navigator) async {
          final context = navigator.context;
          final geocoders = GeocoderScope.of(context);
          final store = StoreScope.of(context);
          final offline =
              await OfflineModeScope.maybeRead(context)?.current() ?? true;
          if (!navigator.mounted || _link != linkNumber) return;
          final place = await _validatedAddress(
            lookup,
            geocoders.chosen(online: !offline),
          );
          if (!navigator.mounted || _link != linkNumber) return;
          if (place.isSharedAddress) await store.places.put(place);
          if (navigator.mounted && _link == linkNumber) {
            openPlaceFromMap(router, place.id);
          }
        });
      }
      return true;
    }
    if (uri.path.split('/') case ['', final prefix, final digits]
        when isPublicPlaceId('$prefix:$digits')) {
      _whenReady((_) => openPlaceFromMap(router, '$prefix:$digits'));
    }
    return true;
  }
}
