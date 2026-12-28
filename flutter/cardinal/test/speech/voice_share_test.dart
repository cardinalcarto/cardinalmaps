import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:cardinal/speech/voice_share.dart';
import 'package:cryptography/cryptography.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

const id = '0123456789abcdef0123456789abcdef';
const base = 'https://cardinal.place';

Uint8List tensor(String model) {
  final header = jsonEncode({
    '__metadata__': {'cardinal.speech.model': model},
    'speaker_wavs': {
      'shape': [1, 32, 2],
      'data_offsets': [0, 256],
      'dtype': 'F32',
    },
  });
  final size = (header.length + 7) ~/ 8 * 8;
  final data = Uint8List(8 + size + 256);
  data.buffer.asByteData().setUint64(0, size, Endian.little);
  data.setAll(8, utf8.encode(header.padRight(size)));
  return data;
}

void main() {
  late Directory dir;
  late File voice;
  late VoiceSharing service;
  VoiceSharing build({bool ios = false}) => VoiceSharing(
    directory: () async => dir,
    identifiedOnly: ios,
    sign: (seed, request) async => (Uint8List(1984), Uint8List(3373)),
  );
  setUp(() async {
    dir = await Directory.systemTemp.createTemp();
    service = build();
    voice = File('${dir.path}/private.safetensors');
  });
  tearDown(() => dir.delete(recursive: true));

  test(
    'My shared links hides expired shares without deleting voices',
    () async {
      await voice.writeAsString('local voice');
      final now = DateTime.now().toUtc();
      for (final days in [6, 7, 8]) {
        final file = File('${dir.path}/link-${days.toString() * 32}');
        await file.writeAsString(
          jsonEncode({
            'name': 'Shared $days days ago',
            'date': now.subtract(Duration(days: days)).toIso8601String(),
          }),
        );
      }
      expect((await service.links()).single.name, 'Shared 6 days ago');
      expect(await voice.readAsString(), 'local voice');
    },
  );

  test('only complete canonical links carry a key', () {
    final key = 'A' * 43;
    for (final link in [
      '$base/voice/$id',
      '$base/voice/$id?key=$key',
      '$base/voice/abc#$key',
      'http://cardinal.place/voice/$id#$key',
      'https://cardinal.place.example/voice/$id#$key',
      '$base/voice/$id#${key}X',
      '$base/voice/$id#${'a' * 43}',
    ]) {
      expect(VoiceLink.parse(Uri.parse(link)), isNull);
    }
  });

  test('legacy keys and unusable labels can still open a voice', () {
    final link = '$base/voice/$id#${'A' * 43}';
    for (final tail in [
      '',
      '&name=%0Ahi%0Athere',
      '&name=%FF',
      '&name=${'a' * 41}',
    ]) {
      expect(VoiceLink.parse(Uri.parse('$link$tail')), isNotNull);
    }
  });

  test(
    'iOS fails closed without a publisher even with a spoofed name',
    () async {
      final link = VoiceLink.parse(
        Uri.parse('$base/voice/$id#${'A' * 43}&name=Alex'),
      )!;
      await http.runWithClient(
        () => expectLater(
          build(ios: true).download(link),
          throwsA(isA<SharingError>()),
        ),
        () => MockClient((request) async {
          expect(request.url.path, '/api/voices/$id/identified');
          return http.Response.bytes([], 200);
        }),
      );
    },
  );

  test('a local key alone never enables moderation inbox polling', () async {
    final seed = await service.installation.seed();
    expect(await service.installation.hasIdentity(), isTrue);
    expect(await build().hasIdentity(), isFalse);

    final link = VoiceLink.parse(Uri.parse('$base/voice/$id#${'A' * 43}'))!;
    await http.runWithClient(
      () => Future.wait([
        service.report(link, 'consent'),
        service.report(link, 'consent'),
      ]),
      () => MockClient((_) async => http.Response('', 204)),
    );
    expect(await build().hasIdentity(), isTrue);
    expect(await build().installation.seed(), seed);
  });

  test('pre-map voice reporters still get inbox checks', () async {
    await File('${dir.path}/identity').writeAsBytes(List.filled(64, 42));
    expect(await service.hasIdentity(), isTrue);
  });

  test('signed report carries key and reason in body only', () async {
    final link = VoiceLink.parse(Uri.parse('$base/voice/$id#${'A' * 43}'))!;
    await http.runWithClient(
      () => service.report(link, 'consent', details: 'This is me'),
      () => MockClient((request) async {
        expect(request.url.toString(), '$base/api/voices/$id/report');
        expect(jsonDecode(utf8.decode(request.bodyBytes.sublist(5381))), {
          'key': 'A' * 43,
          'reason': 'consent',
          'details': 'This is me',
        });
        return http.Response('', 204);
      }),
    );
  });

  test(
    'the same installation signs notices and deletion in batches of 16',
    () async {
      final seeds = <String>{};
      final batches = <int>[];
      VoiceSharing open() => VoiceSharing(
        directory: () async => dir,
        identifiedOnly: false,
        sign: (seed, request) async {
          seeds.add(base64.encode(seed));
          expect(
            latin1.decode(request),
            anyOf(
              startsWith('/api/voices/actions\n'),
              startsWith('/api/voices/delete\n'),
            ),
          );
          return (Uint8List(1984), Uint8List(3373));
        },
      );
      await http.runWithClient(
        () async {
          final inbox = await open().inbox();
          expect(inbox.banned, isTrue);
          await open().deleteLinks([
            for (var i = 0; i < 18; i++) i.toString().padLeft(32, '0'),
          ]);
        },
        () => MockClient((request) async {
          if (request.url.path.endsWith('/actions')) {
            return http.Response('{"banned":true,"actions":[]}', 200);
          }
          batches.add(
            (jsonDecode(
              utf8.decode(request.bodyBytes.sublist(5381)),
            ) as List).length,
          );
          return http.Response('', 204);
        }),
      );
      expect(seeds, hasLength(1));
      expect(batches, [16, 2]);
    },
  );

  test(
    'manual and automatic inbox checks share only the in-flight request',
    () async {
      var count = 0;
      await http.runWithClient(
        () async {
          await Future.wait([service.inbox(), service.inbox()]);
          expect(count, 1);
          await service.inbox();
          expect(count, 2);
        },
        () => MockClient((request) async {
          count++;
          return http.Response('{"banned":false,"actions":[]}', 200);
        }),
      );
    },
  );

  test('creator blocks survive reopening and affect other links', () async {
    final link = VoiceLink.fromRecord({
      'id': id,
      'key': 'A' * 43,
      'creator': 'a' * 64,
    })!;
    await service.block(link);
    await expectLater(
      build().checkBlocked('a' * 64),
      throwsA(isA<SharingError>()),
    );
    await build().checkBlocked('b' * 64);
  });

  test('revoked and invalid voices never enter the cache', () async {
    final link = VoiceLink.parse(Uri.parse('$base/voice/$id#${'A' * 43}'))!;
    var revoked = true;
    await http.runWithClient(() async {
      await expectLater(
        link.prepare(sharing: service),
        throwsA(isA<SharingError>()),
      );
      expect(link.downloaded, isFalse);
      revoked = false;
      await expectLater(link.prepare(sharing: service), throwsFormatException);
      expect(link.downloaded, isFalse);
    }, () => MockClient((_) async => http.Response('', revoked ? 410 : 200)));
  });

  test('a pending download cannot restore a reported voice', () async {
    final link = VoiceLink.parse(Uri.parse('$base/voice/$id#${'A' * 43}'))!;
    final response = Completer<http.Response>();
    final box = await AesGcm.with256bits().encrypt(
      tensor('english_18m_2026-10'),
      secretKey: SecretKey(Uint8List(32)),
      aad: utf8.encode('cardinal.place/voice/v1'),
    );
    await http.runWithClient(
      () async {
        final opening = link.prepare(sharing: service);
        await service.report(link, 'consent');
        response.complete(
          http.Response.bytes([1, ...box.concatenation()], 200),
        );
        await opening;
        expect(link.downloaded, isFalse);
      },
      () => MockClient(
        (request) async =>
            request.method == 'GET' ? response.future : http.Response('', 204),
      ),
    );
  });

  for (final model in ['english_18m_2026-10', 'english_2026-10']) {
    test(
      'encrypted $model round trip, fresh keys and tamper rejection',
      () async {
        final plain = tensor(model);
        await voice.writeAsBytes(plain);
        late Uint8List encrypted;
        var fetches = 0;
        await http.runWithClient(
          () async {
            final first = await service.upload(
              voice,
              name: 'Zoë O’Neill-Sánchez 2',
            );
            final link = await service.upload(
              voice,
              name: 'Zoë O’Neill-Sánchez 2',
            );
            expect(first.fragment, isNot(link.fragment));
            expect(link.removeFragment().toString(), '$base/voice/$id');
            final parsed = VoiceLink.parse(link)!;
            expect(link.fragment, hasLength(43));
            expect(
              (await service.links()).single.name,
              'Zoë O’Neill-Sánchez 2',
            );
            expect(parsed.toString(), isNot(contains(link.fragment)));
            await Future.wait([
              parsed.prepare(sharing: service),
              parsed.prepare(sharing: service),
            ]);
            expect(parsed.downloaded, isTrue);
            late File temporary;
            expect(
              await parsed.withFile((path) {
                temporary = File(path);
                return temporary.readAsBytes();
              }, sharing: service),
              plain,
            );
            expect(await temporary.exists(), isFalse);
            expect(fetches, 1);
            encrypted.last ^= 1;
            await expectLater(
              VoiceLink.parse(link)!.prepare(sharing: service),
              throwsA(isA<SecretBoxAuthenticationError>()),
            );
            await service.block(VoiceLink.fromRecord(parsed.localRecord())!);
            await expectLater(
              parsed.withFile(
                (_) async => fail('blocked voice opened'),
                sharing: service,
              ),
              throwsA(isA<SharingError>()),
            );
            expect(fetches, 2);
          },
          () => MockClient((request) async {
            expect(request.followRedirects, isFalse);
            if (request.method == 'POST') {
              expect(request.url.toString(), '$base/api/voices');
              expect(
                request.headers['Content-Type'],
                'application/octet-stream',
              );
              encrypted = request.bodyBytes.sublist(5381);
              expect(encrypted.first, 1);
              expect(encrypted.length, plain.length + 29);
              expect(latin1.decode(encrypted), isNot(contains('speaker_wavs')));
              return http.Response(
                jsonEncode({'id': id, 'namedLinks': true}),
                201,
              );
            }
            expect(request.url.toString(), '$base/api/voices/$id');
            fetches++;
            return http.Response.bytes(
              encrypted,
              200,
              headers: {'x-voice-creator': 'a' * 64},
            );
          }),
        );
      },
    );
  }

  test('unexpected, non-finite and oversized tensors never upload', () async {
    final bad = tensor('english_18m_2026-10');
    bad.buffer.asByteData().setFloat32(
      bad.length - 4,
      double.nan,
      Endian.little,
    );
    for (final data in [bad, tensor('other'), Uint8List(16384)]) {
      await voice.writeAsBytes(data);
      await expectLater(
        service.upload(voice, name: 'Zoë O’Neill-Sánchez 2'),
        throwsFormatException,
      );
    }
  });
}
