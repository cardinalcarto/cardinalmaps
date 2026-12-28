import 'dart:convert';

/// A capability belongs in the fragment. No part of it belongs in app
/// restoration data, a share preview, the query string or a network log.
class SharedMapLink {
  SharedMapLink._(this.fragment, this.map, this.issuer);

  final String fragment;
  final String map;
  final String issuer;

  static Uri url(String fragment) =>
      Uri.https('cardinal.place', '/map/join').replace(fragment: fragment);

  static const _captionEnd = ' · Cardinal Maps';

  // A title can contain a URL. Break its scheme in the caption so the
  // invitation is the only complete URL, including on paste.
  static String shareText(String title, Uri link) =>
      '${title.replaceAll('://', ': //')}$_captionEnd\n$link';

  /// People often paste the whole message. A single-line keyboard may strip
  /// its newline. Only discard our caption, then validate the URL as usual.
  static SharedMapLink? fromPaste(String text) {
    final end = text.lastIndexOf(_captionEnd);
    if (end > 0 && !text.substring(0, end).contains('://')) {
      text = text.substring(end + _captionEnd.length);
    }
    return parse(Uri.tryParse(text.trim()));
  }

  static SharedMapLink? parse(Uri? uri) {
    if (uri == null ||
        uri.scheme != 'https' ||
        (uri.authority != 'cardinal.place' &&
            uri.authority != 'open.cardinal.place') ||
        uri.path != '/map/join' ||
        // A browser that could not hand off to the app returns to the
        // invitation with one of these exact Worker fallback markers.
        (uri.hasQuery &&
            (uri.authority != 'cardinal.place' ||
                !const {'open=1', 'app=test&open=1'}.contains(uri.query))) ||
        uri.fragment.length != 174) {
      return null;
    }
    // Match Link::fragment in crates/shared_maps. The native client verifies
    // the issuer and commitment after decrypting the Welcome.
    final fragment = uri.fragment;
    try {
      final bytes = base64Url.decode(base64Url.normalize(fragment));
      if (bytes.length != 130 ||
          base64Url.encode(bytes).replaceAll('=', '') != fragment ||
          bytes[0] != 1 ||
          bytes[1] != 0) {
        return null;
      }
      String hex(int from, int to) => bytes
          .sublist(from, to)
          .map((n) => n.toRadixString(16).padLeft(2, '0'))
          .join();
      return SharedMapLink._(fragment, hex(2, 18), hex(34, 66));
    } on FormatException {
      return null;
    }
  }
}
