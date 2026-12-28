import 'dart:math';

import 'package:cardinal/saved/emoji.dart';
import 'package:cardinal/shared_maps/profile.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('default profiles use distinct, paired, single emoji and nouns', () {
    expect(adjectives.toSet(), hasLength(adjectives.length));
    expect(avatars.values.toSet(), hasLength(avatars.length));
    expect(adjectives.length, greaterThanOrEqualTo(100));
    expect(avatars.length, greaterThanOrEqualTo(100));
    for (final word in [...adjectives, ...avatars.values]) {
      expect(word, matches(RegExp(r'^[A-Z][a-z]+$')));
    }
    for (final entry in avatars.entries) {
      expect(lastEmoji(entry.key), entry.key);
      final name = 'Happy ${entry.value}';
      final profile = MapProfile.decode(MapProfile(name, entry.key).encoded);
      expect(profile.name, name);
      expect(profile.emoji, entry.key);
    }
    final random = Random(12);
    final samples = List.generate(200, (_) => MapProfile.generate(random));
    expect(samples.map((p) => p.emoji).toSet().length, greaterThan(50));
    for (final profile in samples) {
      final words = profile.name.split(' ');
      expect(words, hasLength(2));
      expect(adjectives, contains(words.first));
      expect(words.last, avatars[profile.emoji]);
    }
  });

  test('legacy names, custom names, and empty profiles remain readable', () {
    for (final value in ['', 'Old name', '🐢', 'Unknown 🦦', '🐢 🐢 River']) {
      expect(MapProfile.decode(value).encoded, value);
    }
  });
}
