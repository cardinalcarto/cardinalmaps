import 'dart:io';

import 'package:cardinal/sharing/installation.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  late Directory dir;
  late SharingInstallation installation;
  setUp(() async {
    dir = await Directory.systemTemp.createTemp();
    installation = SharingInstallation(() async => dir);
  });
  tearDown(() => dir.delete(recursive: true));

  test(
    'reads do not generate an identity and simultaneous signers share one',
    () async {
      expect(await installation.blocked(), isEmpty);
      expect(await installation.hasIdentity(), isFalse);
      final seeds = await Future.wait([
        installation.seed(),
        installation.seed(),
      ]);
      expect(seeds.first, hasLength(64));
      expect(seeds.last, seeds.first);
      expect(await SharingInstallation(() async => dir).seed(), seeds.first);
    },
  );

  test('original voice keys and block files are reused', () async {
    final seed = List.filled(64, 42);
    await File('${dir.path}/identity').writeAsBytes(seed);
    await File('${dir.path}/blocked-${'a' * 64}').create();
    await File('${dir.path}/blocked-invalid').create();
    expect(await installation.seed(), seed);
    expect(await installation.blocked(), {'a' * 64});
    await installation.block('b' * 64);
    expect(await installation.isBlocked('b' * 64), isTrue);
    expect(await installation.blocked(), {'a' * 64, 'b' * 64});
    await expectLater(installation.block('../id'), throwsFormatException);
    await File('${dir.path}/identity').writeAsBytes([0]);
    await expectLater(installation.seed(), throwsFormatException);
  });
}
