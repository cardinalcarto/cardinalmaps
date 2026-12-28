import 'dart:convert';
import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';
import 'package:http/http.dart' as http;
import 'package:speech/speech.dart' as native;

import '../sharing/installation.dart';
import '../user_agent.dart';

const _host = 'cardinal.place';
const _limit = 16 * 1024;
final _aad = utf8.encode('cardinal.place/voice/v1');
final _cipher = AesGcm.with256bits();
final _validId = RegExp(r'^[0-9a-f]{32}$');
final _validCreator = RegExp(r'^[0-9a-f]{64}$');
final _validKey = RegExp(r'^[\w-]{42}[AEIMQUYcgkosw048]$');
const voiceContact = 'report@cardinalcarto.com';

/// These strings are safe to show. Never include the URL, key or response.
class SharingError implements Exception {
  const SharingError(this.message);
  final String message;
}

/// Private installation data. Only installed voices retain the key, so
/// their owner can report them after closing the link.
class VoiceLink {
  VoiceLink._(this._id, this._key, this._creator);

  final String _id;
  final String _key;
  String? _creator;
  String? get creator => _creator;

  static VoiceLink? parse(Uri uri) {
    if (uri.scheme != 'https' || uri.authority != _host || uri.hasQuery) {
      return null;
    }
    final key = uri.fragment.split('&name=').first;
    if (uri.path.split('/') case ['', 'voice', final id]
        when _validId.hasMatch(id) && _validKey.hasMatch(key)) {
      return VoiceLink._(id, key, null);
    }
    return null;
  }

  Map<String, Object?> localRecord() => {
    'id': _id,
    'key': _key,
    'creator': creator,
  };

  static VoiceLink? fromRecord(Object? record) {
    if (record
        case {
          'id': final String id,
          'key': final String key,
          'creator': final String? creator,
        }
        when _validId.hasMatch(id) &&
            _validKey.hasMatch(key) &&
            (creator == null || _validCreator.hasMatch(creator))) {
      return VoiceLink._(id, key, creator);
    }
    return null;
  }

  Uint8List? _bytes;
  Future<Uint8List>? _pending;
  bool get downloaded => _bytes != null;

  /// Fetch and validate only the small speaker tensor. Keep it in memory until
  /// the link is closed, reported or blocked. No speech model is needed here.
  Future<void> prepare({VoiceSharing? sharing}) async {
    final service = sharing ?? VoiceSharing.instance;
    if (downloaded) return service.checkBlocked(creator);
    final pending = _pending ??= service.download(this);
    try {
      final bytes = await pending;
      // A report can suspend the link while the download is in flight.
      if (identical(_pending, pending)) _bytes = bytes;
    } finally {
      if (identical(_pending, pending)) _pending = null;
    }
  }

  void _forget() {
    _bytes = null;
    _pending = null;
  }

  Future<T> withFile<T>(
    Future<T> Function(String path) load, {
    VoiceSharing? sharing,
  }) async {
    await prepare(sharing: sharing);
    final bytes = _bytes;
    if (bytes == null) throw const SharingError('This voice is unavailable.');
    final dir = await Directory.systemTemp.createTemp('cardinal-voice-');
    try {
      final file = await File('${dir.path}/voice.safetensors')
          .writeAsBytes(bytes);
      return await load(file.path);
    } finally {
      await dir.delete(recursive: true);
    }
  }
}

typedef SharedLink = ({String id, String name, DateTime date});
typedef VoiceNotice = ({
  String? id,
  String message,
  DateTime date,
  String kind,
});
typedef VoiceInbox = ({bool banned, List<VoiceNotice> notices});
typedef VoiceSigner = Future<(Uint8List, Uint8List)> Function(
  Uint8List seed,
  Uint8List request,
);

class VoiceSharing {
  VoiceSharing({
    required this.directory,
    required this.sign,
    required this.identifiedOnly,
    SharingInstallation? installation,
  }) : installation = installation ?? SharingInstallation(directory);

  static final instance = VoiceSharing(
    directory: SharingInstallation.instance.directory,
    installation: SharingInstallation.instance,
    identifiedOnly: Platform.isIOS,
    sign: (seed, request) async {
      await native.initSpeech();
      return native.signVoiceRequest(seed: seed, request: request);
    },
  );
  final Future<Directory> Function() directory;
  final VoiceSigner sign;
  final SharingInstallation installation;
  final bool identifiedOnly;

  final _random = Random.secure();
  Uint8List _bytes(int size) =>
      Uint8List.fromList(List.generate(size, (_) => _random.nextInt(256)));

  Future<bool> hasIdentity() => installation.hasModerationInbox();

  Future<({Uint8List bytes, String? creator})> _post(
    String suffix,
    List<int> payload,
    int expected,
  ) async {
    final path = '/api/voices$suffix';
    late Uint8List seed;
    try {
      seed = await installation.seed();
    } on FormatException {
      throw const SharingError('Couldn’t read the voice sharing identity.');
    }
    final time = ByteData(8)
      ..setUint64(0, DateTime.now().millisecondsSinceEpoch);
    final body = [...time.buffer.asUint8List(), ..._bytes(16), ...payload];
    final (public, signatures) = await sign(
      seed,
      Uint8List.fromList([...utf8.encode('$path\n'), ...body]),
    );
    final request = http.Request('POST', Uri.https(_host, path))
      ..headers['Content-Type'] = 'application/octet-stream'
      ..bodyBytes = [...public, ...signatures, ...body];
    await installation.enableModerationInbox();
    return _send(request, expected);
  }

  Future<Uri> upload(File file, {required String name}) async {
    if (await file.length() > _limit - 29) throw const FormatException();
    final voice = _validated(await file.readAsBytes());
    final key = await _cipher.newSecretKey();
    final box = await _cipher.encrypt(voice, secretKey: key, aad: _aad);
    final response = await _post('', [1, ...box.concatenation()], 201);
    final data = jsonDecode(utf8.decode(response.bytes));
    if (data case {'id': final String id} when _validId.hasMatch(id)) {
      // Keep deletion handles separate from the original voice. Names
      // never leave this installation, even in share-sheet text.
      final record = File('${(await directory()).path}/link-$id');
      try {
        await record.writeAsString(
          jsonEncode({
            'name': name,
            'date': DateTime.now().toUtc().toIso8601String(),
          }),
          flush: true,
        );
      } on Object {
        await deleteLinks([id]);
        rethrow;
      }
      final fragment = base64Url
          .encode(await key.extractBytes())
          .replaceAll('=', '');
      return Uri.https(_host, '/voice/$id').replace(fragment: fragment);
    }
    throw const FormatException();
  }

  Future<List<SharedLink>> links() async {
    final dir = await directory();
    final result = <SharedLink>[];
    if (!await dir.exists()) return result;
    final cutoff = DateTime.now().subtract(const Duration(days: 7));
    await for (final entry in dir.list(followLinks: false)) {
      final file = entry.uri.pathSegments.last;
      if (entry is! File || !file.startsWith('link-')) continue;
      final id = file.substring(5);
      if (!_validId.hasMatch(id)) continue;
      final record = jsonDecode(await entry.readAsString()) as Map;
      final date = DateTime.parse(record['date'] as String).toLocal();
      // The server enforces expiry. Keep the deletion handle in case
      // the device clock jumped forward and is later corrected.
      if (!date.isAfter(cutoff)) continue;
      result.add((id: id, name: record['name'] as String, date: date));
    }
    return result..sort((a, b) => b.date.compareTo(a.date));
  }

  Future<void> deleteLinks(List<String> ids) async {
    final dir = await directory();
    if (!ids.every(_validId.hasMatch)) throw const FormatException();
    for (var start = 0; start < ids.length; start += 16) {
      final batch = ids.skip(start).take(16).toList();
      await _post('/delete', utf8.encode(jsonEncode(batch)), 204);
      for (final id in batch) {
        final file = File('${dir.path}/link-$id');
        if (await file.exists()) await file.delete();
      }
    }
  }

  // Opening My shared links during a foreground check should neither spend
  // a second request nor race the first response.
  Future<VoiceInbox>? _pendingInbox;

  Future<VoiceInbox> inbox() =>
      _pendingInbox ??= _fetchInbox().whenComplete(() => _pendingInbox = null);

  Future<VoiceInbox> _fetchInbox() async {
    final response = jsonDecode(
      utf8.decode((await _post('/actions', [], 200)).bytes),
    ) as Map;
    return (
      banned: response['banned'] as bool,
      notices: [
        for (final action in response['actions'] as List)
          (
            id: action['id'] as String?,
            kind: action['kind'] as String,
            message: action['message'] as String,
            date: DateTime.parse(action['at'] as String).toLocal(),
          ),
      ],
    );
  }

  Future<void> report(
    VoiceLink link,
    String reason, {
    String details = '',
  }) async {
    final response = await _post(
      '/${link._id}/report',
      utf8.encode(
        jsonEncode({'key': link._key, 'reason': reason, 'details': details}),
      ),
      204,
    );
    if (response.creator case final creator?
        when _validCreator.hasMatch(creator)) {
      link._creator = creator;
    }
    link._forget();
  }

  Future<void> block(VoiceLink link) async {
    if (link.creator == null) await link.prepare(sharing: this);
    final creator = link.creator;
    if (creator == null) {
      throw const SharingError(
        'This older link has no creator identity. You can still report it.',
      );
    }
    await installation.block(creator);
    link._forget();
  }

  Future<void> checkBlocked(String? creator) async {
    if (creator != null && await installation.isBlocked(creator)) {
      throw const SharingError('You blocked this creator.');
    }
  }

  Future<Uint8List> download(VoiceLink link) async {
    final path =
        '/api/voices/${link._id}${identifiedOnly ? "/identified" : ""}';
    final result = await _send(
      http.Request('GET', Uri.https(_host, path)),
      200,
    );
    final creator = result.creator;
    if (creator == null && identifiedOnly ||
        creator != null && !_validCreator.hasMatch(creator)) {
      throw const SharingError('This voice has no verified creator.');
    }
    await checkBlocked(creator);
    final bytes = result.bytes;
    if (bytes.length < 256 || bytes.first != 1) throw const FormatException();
    final box = SecretBox.fromConcatenation(
      bytes.sublist(1),
      nonceLength: 12,
      macLength: 16,
    );
    final plain = await _cipher.decrypt(
      box,
      secretKey: SecretKey(base64Url.decode('${link._key}=')),
      aad: _aad,
    );
    final verified = _validated(Uint8List.fromList(plain));
    link._creator = creator;
    return verified;
  }
}

Future<({Uint8List bytes, String? creator})> _send(
  http.Request request,
  int expected,
) async {
  final client = cardinalHttpClient();
  Future<({Uint8List bytes, String? creator})> send() async {
    final response = await client.send(request..followRedirects = false);
    if (response.statusCode == 403) {
      throw const SharingError(
        'Sharing denied. Check My shared links for moderation notices.',
      );
    }
    if (response.statusCode == 410 || response.statusCode == 404) {
      throw const SharingError(
        'This voice link has expired, is unavailable or has no verified creator.',
      );
    }
    if (response.statusCode == 429) {
      throw const SharingError(
        'Too many requests. Wait a minute and try again.',
      );
    }
    if (response.statusCode != expected ||
        (response.contentLength ?? 0) > _limit) {
      throw const FormatException();
    }
    final bytes = BytesBuilder();
    await for (final chunk in response.stream) {
      if (bytes.length + chunk.length > _limit) throw const FormatException();
      bytes.add(chunk);
    }
    return (
      bytes: bytes.takeBytes(),
      creator: response.headers['x-voice-creator'],
    );
  }

  try {
    return await send().timeout(const Duration(seconds: 30));
  } finally {
    client.close();
  }
}

// Validate even authenticated data. Anyone can create a link. Accept only
// speech::Voice's small English speaker tensor, never a serialized model state.
Uint8List _validated(Uint8List bytes) {
  const invalid = FormatException('Invalid shared voice');
  if (bytes.length < 8 || bytes.length > _limit - 29) throw invalid;
  final view = ByteData.sublistView(bytes);
  final size = view.getUint64(0, Endian.little);
  if (size <= 0 || size > 2048 || size % 8 != 0 || 8 + size >= bytes.length) {
    throw invalid;
  }
  final header = jsonDecode(utf8.decode(bytes.sublist(8, 8 + size)));
  if (header
      case {
        '__metadata__': {
          'cardinal.speech.model': 'english_18m_2026-10' || 'english_2026-10',
        },
        'speaker_wavs': {
          'dtype': 'F32',
          'shape': [1, 32, final int frames],
          'data_offsets': [0, final int length],
        },
      }
      when header.length == 2 &&
          frames > 0 &&
          frames <= 126 &&
          length == frames * 128 &&
          length == bytes.length - 8 - size) {
    for (var i = 8 + size; i < bytes.length; i += 4) {
      final value = view.getFloat32(i, Endian.little);
      if (!value.isFinite || value.abs() > 1024) throw invalid;
    }
    return bytes;
  }
  throw invalid;
}
