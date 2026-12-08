import 'dart:io';

import 'package:cardinal/map/map_fonts.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('copies the bundled fonts out once', () async {
    final support = await Directory.systemTemp.createTemp('map_fonts');
    addTearDown(() => support.delete(recursive: true));

    final dir = await copyMapFonts(support.path);
    expect(dir, '${support.path}/map/fonts');
    final fonts = Directory(dir).listSync().whereType<File>().toList();
    expect(fonts.map((f) => f.uri.pathSegments.last), {
      'NotoSans[wght].ttf',
      'NotoSans-Italic[wght].ttf',
      'Overpass[wght].ttf',
    });
    for (final font in fonts) {
      expect(font.lengthSync(), greaterThan(100000), reason: font.path);
    }

    // Fonts already there aren't written again.
    final written = {for (final f in fonts) f.path: f.lastModifiedSync()};
    await Future<void>.delayed(const Duration(milliseconds: 20));
    await copyMapFonts(support.path);
    for (final font in fonts) {
      expect(font.lastModifiedSync(), written[font.path]);
    }
  });

  test('puts the fonts\' licenses on the licenses page', () async {
    registerMapFontLicenses();
    final entries = await LicenseRegistry.licenses.toList();
    for (final font in ['Noto Sans', 'Overpass']) {
      final entry = entries.singleWhere((e) => e.packages.contains(font));
      final text = entry.paragraphs.map((p) => p.text).join('\n');
      expect(text, contains('SIL Open Font License'), reason: font);
    }
  });
}
