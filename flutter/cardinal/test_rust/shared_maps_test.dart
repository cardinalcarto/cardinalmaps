import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/shared_maps/controller.dart';
import 'package:cardinal/shared_maps/delivery.dart';
import 'package:cardinal/shared_maps/link.dart';
import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/profile.dart';
import 'package:cardinal/sharing/installation.dart';
import 'package:crypto/crypto.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:shared_maps/shared_maps.dart';
import 'package:speech/speech.dart';

import '../test/fakes/fake_purchases.dart';

class _BlockDuringRead extends SharingInstallation {
  _BlockDuringRead(super.directory, this.issuer);
  final String issuer;

  @override
  Future<Set<String>> blocked() async {
    final ids = await super.blocked();
    if (!ids.contains(issuer)) await block(issuer);
    return ids;
  }
}

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  late Directory dir;
  late SharingInstallation identity;
  late OfflineMode mode;
  late Entitlements entitlements;
  late List<http.Request> sent;
  late Map<String, int> heads;

  setUp(() async {
    dir = await Directory.systemTemp.createTemp('maps-controller-');
    identity = SharingInstallation(
      () async => Directory('${dir.path}/voice-sharing'),
    );
    mode = OfflineMode.fixed(true);
    entitlements = await fakeEntitlements();
    heads = {};
    sent = [];
  });
  tearDown(() async {
    mode.dispose();
    entitlements.dispose();
    identity.dispose();
    await dir.delete(recursive: true);
  });

  Future<http.Response> handle(http.Request req) async {
    sent.add(req);
    expect(req.headers['User-Agent'], startsWith('Cardinal/'));
    expect(req.url.host, 'example.test');
    expect(req.followRedirects, isFalse);
    expect(req.headers['Content-Type'], 'application/octet-stream');
    final body = latin1.decode(req.bodyBytes);
    expect(body, isNot(contains('Secret garden')));
    expect(body, isNot(contains('Not verified')));
    final map = RegExp(r'"map":"([a-f0-9]{32})"').firstMatch(body)![1]!;
    final head = heads[map] ?? 0;
    final reply = switch (req.url.path) {
      '/proxy/v1/maps/create' => {'head': 0},
      '/proxy/v1/maps/fetch' => {'head': head, 'events': []},
      '/proxy/v1/maps/waiting' => {'requests': []},
      '/proxy/v1/maps/append' => {'seq': heads[map] = head + 1},
      _ => fail('Unexpected delivery call'),
    };
    return http.Response(jsonEncode(reply), 200);
  }

  SharedMaps client({
    MockClientHandler? transport,
    String server = 'https://example.test/proxy/',
  }) => SharedMaps(
    installation: identity,
    offline: mode,
    entitlements: entitlements,
    folder: () async => '${dir.path}/shared-maps',
    server: server,
    delivery: (base) =>
        MapDelivery(base, client: MockClient(transport ?? handle)),
  );

  const create = {'action': 'create', 'title': 'Secret garden'};

  test(
    'map rules survive a restart without creating a sharing identity',
    () async {
      final app = client();
      expect(await app.hasAcceptedRules(), isFalse);
      await app.acceptRules();
      app.dispose();
      final next = client();
      await next.start();
      expect(await next.hasAcceptedRules(), isTrue);
      expect(next.showNameWarning, isTrue);
      expect(await identity.hasIdentity(), isFalse);
      expect(next.readFailed, isFalse);
      expect(sent, isEmpty);
      next.dispose();
    },
  );

  test(
    'offline edits use the resulting number of copies across lists',
    () async {
      final app = client();
      final id = await app.act('', create);
      final parent = await app.act(id, {
        'action': 'create_list',
        'name': 'Walks',
      });
      final child = await app.act(id, {
        'action': 'create_list',
        'name': 'Parks',
        'parent': parent,
      });
      Fields place(int n) => {
        'id': 'poi:$n',
        'name': 'Park $n',
        'note': '',
        'emoji': '',
        'lat': 45.5,
        'lon': -122.6,
      };
      Future<String> edit(Fields action) => app.act(id, action);
      Future<void> limited(Fields action) async {
        final before = app.find(id)!;
        await expectLater(edit(action), throwsA(MapActionError.places));
        expect(app.find(id), same(before));
      }

      await edit({'action': 'add_many', 'places': List.generate(9, place)});
      // Only one new place after skipping duplicates in the destination.
      await edit({
        'action': 'add_many',
        'places': [place(8), place(9), place(9)],
      });
      expect(app.find(id)!.places, hasLength(10));
      await edit({
        'action': 'update',
        'place': {...place(0), 'note': 'At ten'},
      });
      await limited({'action': 'add', 'place': place(10)});
      final copies = {
        'action': 'add_many',
        'list': child,
        'places': [place(0), place(1), place(2)],
      };
      await limited(copies);
      entitlements.apply(const PremiumInfo(active: true));
      await edit(copies);
      await edit({'action': 'add', 'place': place(10)});
      expect(app.find(id)!.places, hasLength(14));
      entitlements.apply(const PremiumInfo(active: false));

      await limited({'action': 'update', 'place': place(0)});
      await limited({'action': 'rename', 'title': 'New title'});
      await limited({'action': 'move_place', 'id': 'poi:9', 'to': child});
      await limited({'action': 'create_list', 'name': 'More'});
      final removeTree = {'action': 'delete_list', 'id': parent};
      await limited(removeTree); // Would leave 11.
      await edit({'action': 'visible', 'show': true});
      await edit({'action': 'delete', 'list': child, 'id': 'poi:0'});
      expect(app.find(id)!.places, hasLength(13));
      await edit({'action': 'delete', 'id': 'poi:10'});
      await edit(removeTree); // Now leaves exactly 10.
      await edit({'action': 'rename', 'title': 'Free again'});
      app.dispose();

      final restored = client();
      addTearDown(restored.dispose);
      await restored.start();
      expect(restored.find(id)!.places, hasLength(10));
      expect(restored.find(id)!.lists, isEmpty);
      expect(restored.find(id)!.place('poi:0')!.note, 'At ten');
      expect(restored.find(id)!.title!.text, 'Free again');
      expect(sent, isEmpty);
    },
  );

  test('a block from voices during startup prevents joining', () async {
    final fragment = base64Url
        .encode([1, 0, ...List.filled(128, 3)])
        .replaceAll('=', '');
    final issuer = SharedMapLink.parse(SharedMapLink.url(fragment))!.issuer;
    identity.dispose();
    identity = _BlockDuringRead(
      () async => Directory('${dir.path}/voice-sharing'),
      issuer,
    );
    final maps = client();
    addTearDown(maps.dispose);
    await expectLater(
      maps.act('', {'action': 'join', 'fragment': fragment}),
      throwsA(anything),
    );
    expect(await identity.isBlocked(issuer), isTrue);
    expect(maps.maps, isEmpty);
  });

  test('only a delivery attempt enables the shared moderation inbox', () async {
    final maps = client();
    await maps.updateProfile(const MapProfile('River', '🦦'));
    expect(await identity.hasModerationInbox(), isFalse);
    await maps.act('', create);
    maps.dispose();
    final restarted = client(
      transport: (request) async {
        expect(await identity.hasModerationInbox(), isTrue);
        return handle(request);
      },
    );
    addTearDown(restarted.dispose);
    await restarted.start();
    await restarted.sync();
    expect(await identity.hasModerationInbox(), isFalse);
    await mode.set(false);
    await restarted.sync();
    expect(sent, isNotEmpty);
    final reopened = SharingInstallation(identity.directory);
    addTearDown(reopened.dispose);
    expect(await reopened.hasModerationInbox(), isTrue);
  });

  for (final aliases in [
    ['River', 'River'],
    ['First alias', 'Other alias'],
    ['Private alias', ''],
  ]) {
    test('old names are reused only by consensus $aliases', () async {
      await initSharedMaps();
      final native = await NativeMaps.open(
        path: '${dir.path}/shared-maps',
        seed: await identity.seed(),
      );
      for (final alias in aliases) {
        await native.act(
          map: '',
          localOnly: true,
          action: jsonEncode({...create, 'name': alias}),
        );
      }
      native.dispose();
      final maps = client();
      addTearDown(maps.dispose);
      await maps.start();
      expect(maps.readFailed, isFalse);
      expect(maps.maps, hasLength(2));
      expect(maps.profile.emoji, isNotEmpty);
      expect(
        maps.profile.name,
        aliases.first == aliases.last ? 'River' : isNot(isIn(aliases)),
      );
      for (final map in maps.maps) {
        expect(
          map.member(maps.identity!)!.profile.encoded,
          maps.profile.encoded,
        );
      }
      expect(sent, isEmpty);
    });
  }

  test(
    'one encrypted profile survives restart and applies to every map',
    () async {
      final maps = client();
      await maps.start();
      expect(await identity.hasIdentity(), isFalse);
      final generated = maps.profile;
      final first = await maps.act('', create);
      final second = await maps.act('', {...create, 'title': 'Park'});
      for (final map in maps.maps) {
        expect(map.member(maps.identity!)!.profile.encoded, generated.encoded);
        expect(map.visible, isFalse);
      }
      await maps.act(first, {'action': 'visible', 'show': true});
      maps.dispose();
      final reopened = client();
      await reopened.start();
      expect(reopened.profile.encoded, generated.encoded);
      expect(reopened.showNameWarning, isTrue);
      expect(reopened.find(first)!.visible, isTrue);
      expect(reopened.find(second)!.visible, isFalse);
      await reopened.updateProfile(const MapProfile('Not verified', '🦉'));
      expect(sent, isEmpty);
      reopened.dispose();
      final again = client();
      addTearDown(again.dispose);
      await again.start();
      await again.act('', create);
      expect(again.profile.encoded, '🦉 Not verified');
      for (final map in again.maps) {
        final member = map.member(again.identity!)!;
        expect(member.name, 'Not verified');
        expect(member.profile.emoji, '🦉');
      }
      await mode.set(false);
      await again.sync();
      expect(again.maps.every((m) => m.pending == 0), isTrue);
    },
  );

  test('a profile saved before joining any maps survives restart', () async {
    final maps = client();
    await maps.updateProfile(const MapProfile('River', '🦦'));
    maps.dispose();
    final reopened = client();
    addTearDown(reopened.dispose);
    await reopened.start();
    expect(reopened.maps, isEmpty);
    expect(reopened.profile.encoded, '🦦 River');
    expect(reopened.showNameWarning, isTrue);
  });

  test(
    'local-only maps and a changed endpoint require per-map consent',
    () async {
      await mode.set(false);
      final local = client(server: '');
      final first = await local.act('', create);
      final second = await local.act('', {...create, 'title': 'Park'});
      await local.act(first, {'action': 'rename', 'title': 'Lunch'});
      local.dispose();
      final configured = client();
      await configured.start();
      await configured.sync();
      expect(sent, isEmpty);
      expect(await identity.hasModerationInbox(), isFalse);
      expect(configured.needsConnection(first), isTrue);
      expect(configured.needsConnection(second), isTrue);
      await configured.enableSync(first);
      await configured.sync();
      expect(configured.find(first)?.status, MapStatus.active);
      expect(configured.find(first)?.pending, 0);
      expect(configured.find(second)?.status, MapStatus.creating);
      expect(sent.where((r) => r.url.path.endsWith('/create')), hasLength(1));
      configured.dispose();
      sent.clear();

      final other = client(server: 'https://example.test/another-service');
      await other.start();
      await other.sync();
      expect(sent, isEmpty);
      expect(other.needsConnection(first), isTrue);
      other.dispose();

      final restored = client(server: 'https://example.test/proxy');
      addTearDown(restored.dispose);
      await restored.start();
      await restored.sync();
      expect(restored.needsConnection(first), isFalse);
      expect(restored.needsConnection(second), isTrue);
      expect(sent, isNotEmpty);
      expect(sent.where((r) => r.url.path.endsWith('/create')), isEmpty);
    },
  );

  for (final server in ['', 'https://example.test/other']) {
    test(
      'a refused edit at "$server" preserves previous delivery consent',
      () async {
        final initial = client();
        final id = await initial.act('', create);
        entitlements.apply(const PremiumInfo(active: true));
        await initial.act(id, {
          'action': 'add_many',
          'places': List.generate(
            11,
            (i) => {
              'id': 'poi:$i',
              'name': 'Park $i',
              'lat': 45.5,
              'lon': -122.6,
              'emoji': '',
              'note': '',
            },
          ),
        });
        initial.dispose();
        entitlements.apply(const PremiumInfo(active: false));
        final local = client(server: server);
        await expectLater(
          local.act(id, {'action': 'rename', 'title': 'Declined'}),
          throwsA(MapActionError.places),
        );
        local.dispose();
        final restored = client();
        addTearDown(restored.dispose);
        await restored.start();
        expect(restored.needsConnection(id), isFalse);
        expect(restored.find(id)!.title!.text, create['title']);
        expect(restored.find(id)!.pending, 1);
      },
    );

    test('local edits at "$server" revoke prior delivery consent', () async {
      final initial = client();
      final id = await initial.act('', create);
      initial.dispose();
      final local = client(server: server);
      await mode.set(false);
      await local.act(id, {'action': 'rename', 'title': 'Local only'});
      await local.sync();
      expect(sent, isEmpty);
      local.dispose();
      final restored = client();
      addTearDown(restored.dispose);
      await restored.start();
      await restored.sync();
      expect(restored.needsConnection(id), isTrue);
      expect(restored.find(id)?.title?.text, 'Local only');
      expect(sent, isEmpty);
      await restored.enableSync(id);
      await restored.sync();
      expect(restored.find(id)?.pending, 0);
      expect(sent, isNotEmpty);
    });
  }

  test(
    'an unpublished draft can be discarded without enabling delivery',
    () async {
      final local = client(server: '');
      final id = await local.act('', create);
      await local.act(id, {'action': 'rename', 'title': 'Local only'});
      await local.act(id, {'action': 'invite'});
      expect(local.canDiscardDraft(local.find(id)!), isTrue);
      // An earlier version could have queued a Close on a never-sent map.
      await local.act(id, {'action': 'close'});
      local.dispose();
      await mode.set(false);
      final restored = client();
      addTearDown(restored.dispose);
      await restored.start();
      expect(restored.find(id)?.status, MapStatus.deleting);
      expect(restored.canDiscardDraft(restored.find(id)!), isTrue);
      await restored.act(id, {'action': 'discard_draft'});
      expect(restored.find(id)?.status, MapStatus.closed);
      expect(restored.find(id)?.title, isNull);
      expect(restored.find(id)?.pending, 0);
      await restored.act(id, {'action': 'forget'});
      await restored.sync();
      expect(restored.maps, isEmpty);
      expect(sent, isEmpty);
    },
  );

  test('enabling delivery invalidates a draft discard confirmation', () async {
    final local = client(server: '');
    final id = await local.act('', create);
    local.dispose();
    final restored = client();
    addTearDown(restored.dispose);
    await restored.start();
    expect(restored.canDiscardDraft(restored.find(id)!), isTrue);
    await restored.enableSync(id);
    expect(restored.canDiscardDraft(restored.find(id)!), isFalse);
    await expectLater(
      restored.act(id, {'action': 'discard_draft'}),
      throwsStateError,
    );
    expect(restored.find(id)?.title?.text, 'Secret garden');
  });

  test(
    'a rejoin with a failed binding cannot use a previous service',
    () async {
      final id = '4' * 32;
      final fragment = base64Url
          .encode([1, 0, ...List.filled(16, 0x44), ...List.filled(112, 3)])
          .replaceAll('=', '');
      final binding = '${dir.path}/shared-maps/$id.delivery';
      // A dismissed map left an old marker behind. The new consent cannot
      // be saved, so neither delivery address may receive the request.
      await Directory('$binding.part').create(recursive: true);
      await File(binding).writeAsString('https://example.test/proxy');
      final other = client(server: 'https://example.test/other');
      await other.act('', {'action': 'join', 'fragment': fragment});
      expect(other.showNameWarning, isTrue);
      await other.updateProfile(const MapProfile('Pine', '🌲'));
      expect(other.needsConnection(id), isTrue);
      other.dispose();
      await mode.set(false);
      final restored = client();
      addTearDown(restored.dispose);
      await restored.start();
      await restored.sync();
      expect(restored.find(id)?.status, MapStatus.joining);
      expect(restored.find(id)?.joiningName, '🌲 Pine');
      expect(restored.showNameWarning, isTrue);
      expect(restored.needsConnection(id), isTrue);
      expect(sent, isEmpty);
    },
  );

  test(
    'offline nested copies survive restart, reorder and sync independently',
    () async {
      final app = client();
      await app.start();
      final id = await app.act('', create);
      final folder = await app.act(id, {
        'action': 'create_list',
        'name': 'Neighborhood walks',
      });
      expect(app.find(id)!.list(folder)!.visible, isFalse);
      await app.act(id, {'action': 'visible', 'list': folder, 'show': true});
      final sub = await app.act(id, {
        'action': 'create_list',
        'name': 'Rainy mornings',
        'parent': folder,
      });
      expect(app.find(id)!.list(sub)!.visible, isTrue);
      const poi = 'poi:18446744073709551615';
      const coffee = 'poi:123';
      const privateNote = 'Leave room for a pastry';
      Fields place(String key, String name, String note) => {
        'id': key,
        'name': name,
        'note': note,
        'lat': 44.5,
        'lon': -123.1,
        'emoji': '',
      };
      await app.act(id, {
        'action': 'add',
        'list': folder,
        'place': place(poi, 'Bakery', 'Go early'),
      });
      await app.act(id, {
        'action': 'add_many',
        'list': sub,
        'places': [
          place(poi, 'Bakery', privateNote),
          place(coffee, 'Coffee cart', ''),
        ],
      });
      expect(app.find(id)!.places.every((copy) => copy.visible), isTrue);
      final pending = app.find(id)!.pending;
      await app.act(id, {
        'action': 'visible',
        'list': sub,
        'place': poi,
        'show': false,
      });
      expect(app.find(id)!.pending, pending);
      await app.act(id, {
        'action': 'move',
        'list': sub,
        'id': coffee,
        'before': poi,
      });
      app.dispose();
      final restored = client();
      addTearDown(restored.dispose);
      await restored.start();
      void verifyCopies() {
        final map = restored.find(id)!;
        expect(
          map.pathLabel(sub),
          'Secret garden › Neighborhood walks › Rainy mornings',
        );
        expect(map.placesIn(null), isEmpty);
        expect(map.placesIn(sub).map((p) => p.id), [coffee, poi]);
        expect(map.place(poi, list: sub)?.note, privateNote);
        expect(map.place(poi, list: folder)?.note, 'Go early');
        expect(map.visible, isNull);
        expect(map.list(folder)!.visible, isNull);
        expect(map.list(sub)!.visible, isNull);
        expect(map.place(poi, list: folder)?.visible, isTrue);
        expect(map.place(poi, list: sub)?.visible, isFalse);
        expect(map.place(coffee, list: sub)?.visible, isTrue);
      }

      verifyCopies();
      expect(sent, isEmpty);
      await mode.set(false);
      await restored.sync();
      expect(restored.hasError(id), isFalse);
      expect(restored.find(id)!.pending, 0);
      verifyCopies();
      expect(sent, isNotEmpty);
      for (final request in sent) {
        final body = latin1.decode(request.bodyBytes);
        for (final value in [
          'Neighborhood walks',
          'Rainy mornings',
          privateNote,
          poi,
        ]) {
          expect(body, isNot(contains(value)));
        }
      }
      await restored.act(id, {'action': 'delete_list', 'id': sub});
      await restored.sync();
      expect(restored.find(id)!.places.single.note, 'Go early');
      expect(restored.find(id)!.list(sub), isNull);
      expect(restored.find(id)!.visible, isTrue);
    },
  );

  test(
    'reopens offline changes and signs with the shared voice identity',
    () async {
      final maps = client();
      await maps.start();
      expect(await identity.hasIdentity(), isFalse);
      final id = await maps.act('', create);
      await maps.act(id, {'action': 'invite'});
      await initSpeech();
      final (keys, _) = await signVoiceRequest(
        seed: await identity.seed(),
        request: [],
      );
      expect(maps.identity, sha256.convert(keys).toString());
      expect(maps.find(id)?.status, MapStatus.creating);
      expect(maps.find(id)!.link!.pending, isTrue);
      expect(sent, isEmpty);
      maps.dispose();
      final restored = client();
      addTearDown(restored.dispose);
      await restored.start();
      expect(restored.identity, maps.identity);
      expect(restored.find(id)?.title?.text, 'Secret garden');
      expect(sent, isEmpty);
      await mode.set(false);
      await restored.sync();
      expect(restored.hasError(id), isFalse);
      expect(restored.find(id)!.pending, 0);
      final invite = restored.find(id)!.link!;
      final link = SharedMapLink.parse(await restored.link(id, invite.id))!;
      expect(link.map, id);
      expect(link.issuer, restored.identity);
      for (final request in sent) {
        expect(
          latin1.decode(request.bodyBytes),
          isNot(contains(link.fragment)),
        );
      }
    },
  );

  test(
    'an edit leaves unrelated maps alone and an idle poll emits nothing',
    () async {
      final maps = client();
      addTearDown(maps.dispose);
      final first = await maps.act('', create);
      final original = maps.find(first);
      final second = await maps.act('', {...create, 'title': 'Lunch'});
      expect(maps.find(first), same(original));
      await maps.act(second, {'action': 'visible', 'show': false});
      expect(maps.find(first), same(original));
      expect(maps.find(second)?.visible, isFalse);
      await mode.set(false);
      await maps.sync();
      expect(maps.maps.every((m) => m.status == MapStatus.active), isTrue);
      final current = maps.maps;
      var notifications = 0;
      maps.addListener(() => notifications++);
      await maps.sync();
      expect(maps.maps, same(current));
      expect(notifications, 0);
      expect(maps.hasError(first) || maps.hasError(second), isFalse);
    },
  );

  test(
    'Share completes while a later sync for another map is still waiting',
    () async {
      final appending = Completer<void>();
      final publish = Completer<void>();
      final otherStarted = Completer<void>();
      final resume = Completer<void>();
      String? other;
      final maps = client(
        transport: (req) async {
          if (req.url.path.endsWith('/append') && !appending.isCompleted) {
            appending.complete();
            await publish.future;
          } else if (other != null &&
              latin1.decode(req.bodyBytes).contains(other)) {
            if (!otherStarted.isCompleted) otherStarted.complete();
            await resume.future;
          }
          return handle(req);
        },
      );
      addTearDown(maps.dispose);
      final first = await maps.act('', create);
      final second = await maps.act('', {...create, 'title': 'Lunch'});
      await mode.set(false);
      await maps.sync();
      final sharing = maps.invitation(first);
      await appending.future;
      other = second;
      final unrelated = maps.sync(second);
      publish.complete();
      await otherStarted.future;
      try {
        final url = await sharing.timeout(const Duration(seconds: 3));
        expect(SharedMapLink.parse(url)?.map, first);
        expect(await maps.invitation(first), url);
      } finally {
        resume.complete();
        await unrelated;
      }
    },
  );

  test('checkout sees committed changes during a slow request poll', () async {
    final waiting = Completer<void>();
    final resume = Completer<void>();
    final maps = client(
      transport: (request) async {
        if (request.url.path.endsWith('/waiting') && !waiting.isCompleted) {
          waiting.complete();
          await resume.future;
        }
        return handle(request);
      },
    );
    addTearDown(maps.dispose);
    final id = await maps.act('', create);
    final before = maps.find(id)!;
    expect(before.status, MapStatus.creating);
    await mode.set(false);
    final turn = maps.sync(id);
    try {
      await waiting.future.timeout(const Duration(seconds: 3));
      // Native accepted the creation but the controller normally refreshes
      // at the end of the HTTP turn.
      expect(maps.find(id), same(before));
      expect(await maps.changedSince(before), isTrue);
      final fresh = maps.find(id)!;
      expect(fresh.status, MapStatus.active);
      expect(await maps.changedSince(fresh), isFalse);
    } finally {
      resume.complete();
      await turn;
    }
  });

  test('a link published during a poll can be shared immediately', () async {
    final fetched = Completer<void>();
    final releaseFetch = Completer<void>();
    final waiting = Completer<void>();
    final resume = Completer<void>();
    var hold = false;
    final maps = client(
      transport: (request) async {
        if (hold &&
            request.url.path.endsWith('/fetch') &&
            !fetched.isCompleted) {
          fetched.complete();
          await releaseFetch.future;
        }
        if (hold &&
            request.url.path.endsWith('/waiting') &&
            !waiting.isCompleted) {
          waiting.complete();
          await resume.future;
        }
        return handle(request);
      },
    );
    addTearDown(maps.dispose);
    await maps.act('', create);
    await maps.act('', {...create, 'title': 'Lunch'});
    await mode.set(false);
    await maps.sync();
    final id = maps.maps.first.id;
    hold = true;
    final poll = maps.sync();
    await fetched.future;
    final pending = Completer<void>();
    maps.addListener(() {
      if (!pending.isCompleted && maps.find(id)?.link?.pending == true) {
        pending.complete();
      }
    });
    final sharing = maps.invitation(id);
    await pending.future;
    releaseFetch.complete();
    await waiting.future;
    try {
      final url = await sharing.timeout(const Duration(seconds: 3));
      expect(SharedMapLink.parse(url)?.map, id);
    } finally {
      resume.complete();
      await poll;
    }
  });

  test(
    'throttling pauses polls for one map and lets other maps sync',
    () async {
      String? limited;
      var attempts = 0;
      final maps = client(
        transport: (req) async {
          if (limited != null &&
              latin1.decode(req.bodyBytes).contains(limited)) {
            attempts++;
            return http.Response('', 429, headers: {'retry-after': '600'});
          }
          return handle(req);
        },
      );
      addTearDown(maps.dispose);
      final first = await maps.act('', create);
      final second = await maps.act('', {...create, 'title': 'Lunch'});
      await mode.set(false);
      await maps.sync();
      expect(maps.find(first)?.pending, 0);
      limited = first;
      await maps.sync();
      expect(maps.hasError(first), isTrue);
      expect(attempts, 1);
      sent.clear();
      await maps.sync();
      expect(attempts, 1);
      expect(sent, isNotEmpty);
      expect(
        sent.every((r) => latin1.decode(r.bodyBytes).contains(second)),
        isTrue,
      );
      limited = null;
      await maps.sync(first);
      expect(maps.hasError(first), isFalse);
      sent.clear();
      await maps.sync();
      expect(
        sent.any((r) => latin1.decode(r.bodyBytes).contains(first)),
        isTrue,
      );
    },
  );

  test('pausing delivery mid-request never blocks local changes', () async {
    final sentCreate = Completer<void>();
    final release = Completer<void>();
    final maps = client(
      transport: (request) async {
        if (!sentCreate.isCompleted) {
          sentCreate.complete();
          await release.future;
        }
        return handle(request);
      },
    );
    addTearDown(maps.dispose);
    await mode.set(false);
    await maps.start();
    final id = await maps.act('', create);
    await sentCreate.future;
    final first = maps.sync();
    await mode.set(true);
    await maps.act(id, {'action': 'rename', 'title': 'Offline edit'});
    expect(maps.find(id)?.title?.text, 'Offline edit');
    release.complete();
    await first;
    expect(sent, hasLength(1));
    expect(maps.find(id)?.pending, 1);
    await mode.set(false);
    await maps.sync();
    expect(maps.find(id)?.pending, 0);
    maps.didChangeAppLifecycleState(AppLifecycleState.paused);
    final n = sent.length;
    await maps.updateProfile(const MapProfile('New name', '🐧'));
    await maps.sync();
    expect(sent, hasLength(n));
    maps.didChangeAppLifecycleState(AppLifecycleState.resumed);
    await maps.sync();
    expect(maps.find(id)?.pending, 0);
  });
}
