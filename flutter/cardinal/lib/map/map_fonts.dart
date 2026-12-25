import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// The fonts the bundled styles name, in `assets/map/fonts`. Sparkle finds fonts by the
/// names in the fonts' own tables, so these stand for "Noto Sans Regular", "Noto Sans
/// Bold", "Noto Sans Italic" and "Overpass Heavy". Roboto comes from the system.
const _fonts = [
  'NotoSans[wght].ttf',
  'NotoSans-Italic[wght].ttf',
  'Overpass[wght].ttf',
];

/// Copies the bundled map fonts out to `map/fonts` in the app's [support] folder, where
/// sparkle reads them (`--fonts`), and returns that folder. Fonts already there at their
/// size aren't written again. Each is written aside and renamed into place, so a map
/// starting meanwhile (the car's, the phone's) never reads half a font.
Future<String> copyMapFonts(String support) async {
  final dir = Directory('$support/map/fonts');
  await dir.create(recursive: true);
  for (final name in _fonts) {
    final data = await rootBundle.load('assets/map/fonts/$name');
    final file = File('${dir.path}/$name');
    if (await file.exists() && await file.length() == data.lengthInBytes) {
      continue;
    }
    final partial = File('${file.path}.partial');
    await partial.writeAsBytes(
      data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes),
      flush: true,
    );
    await partial.rename(file.path);
  }
  return dir.path;
}

/// Puts the bundled map fonts' licenses on the licenses page, read when it opens.
void registerMapFontLicenses() {
  LicenseRegistry.addLicense(() async* {
    for (final (font, file) in const [
      ('Noto Sans', 'NotoSans-OFL.txt'),
      ('Overpass', 'Overpass-OFL.txt'),
    ]) {
      final text = await rootBundle.loadString('assets/map/fonts/$file');
      yield LicenseEntryWithLineBreaks([font], text);
    }
  });
}

/// The first plain font list any of the style's [layers] uses, which it's sure to have.
List<Object?> styleFont(List<Object?> layers) {
  for (final layer in layers.cast<Map<String, Object?>>()) {
    final layout = layer['layout'];
    if (layout is! Map<String, Object?>) continue;
    final font = layout['text-font'];
    if (font is List<Object?> &&
        font.isNotEmpty &&
        font.every((f) => f is String && f.contains(' '))) {
      return font;
    }
  }
  return const ['Noto Sans Regular'];
}
