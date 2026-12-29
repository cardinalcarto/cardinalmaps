import 'dart:io';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

/// Installation identity and local blocks for voices and shared maps.
/// Keep the original on-disk layout so existing blocks and identities survive.
class SharingInstallation extends ChangeNotifier {
  SharingInstallation(this.directory);

  static final instance = SharingInstallation(
    () async => Directory(await _folder('voice-sharing')),
  );

  static Future<String> mapFolder() => _folder('shared-maps');

  // Keep the original paths. On iOS, set the backup exclusion on the
  // directories before writing any keys or replaceable state files in them.
  // Android applies the rules in backup_rules and data_extraction_rules.
  static Future<String> _folder(String name) async {
    if (Platform.isIOS) {
      const channel = MethodChannel('cardinal/sharing');
      final path = await channel.invokeMethod<String>('directory', name);
      if (path == null) throw const FileSystemException('Sharing unavailable');
      return path;
    }
    return '${(await getApplicationSupportDirectory()).path}/$name';
  }

  final Future<Directory> Function() directory;
  static final _id = RegExp(r'^[0-9a-f]{64}$');

  Future<bool> hasIdentity() async =>
      File('${(await directory()).path}/identity').exists();

  // Before maps, every identity belonged to a voice publisher or reporter.
  // Mark new keys before publishing the identity file so a concurrent inbox
  // check cannot mistake a local-only key for one of those legacy identities.
  File _localOnly(Directory dir) => File('${dir.path}/no-sharing-requests');

  Future<bool> hasModerationInbox() async {
    final dir = await directory();
    return await File('${dir.path}/identity').exists() &&
        !await _localOnly(dir).exists();
  }

  // Both services use the same signed moderation inbox. Enable it before
  // sending the first request, in case the response never reaches us.
  Future<void> enableModerationInbox() async {
    final marker = _localOnly(await directory());
    if (!await marker.exists()) return;
    try {
      await marker.delete();
    } on PathNotFoundException {
      // A concurrent sharing request already removed the marker.
    }
  }

  // Both features can start their first operation at the same time.
  Future<Uint8List>? _pending;
  Future<Uint8List> seed() =>
      _pending ??= _readOrCreate().whenComplete(() => _pending = null);

  Future<Uint8List> _readOrCreate() async {
    final dir = await directory();
    await dir.create(recursive: true);
    final file = File('${dir.path}/identity');
    if (!await file.exists()) {
      final random = Random.secure();
      final temp = await File('${file.path}.part').writeAsBytes(
        Uint8List.fromList(List.generate(64, (_) => random.nextInt(256))),
        flush: true,
      );
      await _localOnly(dir).create();
      await temp.rename(file.path);
    }
    final bytes = await file.readAsBytes();
    if (bytes.length != 64) {
      throw const FormatException('Invalid sharing identity');
    }
    return bytes;
  }

  Future<bool> isBlocked(String id) async =>
      _id.hasMatch(id) &&
      await File('${(await directory()).path}/blocked-$id').exists();

  Future<Set<String>> blocked() async {
    final dir = await directory();
    final ids = <String>{};
    if (!await dir.exists()) return ids;
    await for (final entry in dir.list(followLinks: false)) {
      final file = entry.uri.pathSegments.last;
      if (entry is File && file.startsWith('blocked-')) {
        final id = file.substring('blocked-'.length);
        if (_id.hasMatch(id)) ids.add(id);
      }
    }
    return ids;
  }

  Future<void> block(String id) async {
    if (!_id.hasMatch(id)) throw const FormatException('Invalid publisher');
    await File('${(await directory()).path}/blocked-$id')
        .create(recursive: true);
    notifyListeners();
  }
}
