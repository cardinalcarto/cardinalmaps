// Real HTTP, Dart controllers, native MLS/Loro and a disposable delivery
// server. Run with CARDINAL_DELIVERY_TEST_ADDR=127.0.0.1:8788.
import 'dart:io';

import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/shared_maps/controller.dart';
import 'package:cardinal/shared_maps/delivery.dart';
import 'package:cardinal/shared_maps/link.dart';
import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/profile.dart';
import 'package:cardinal/sharing/installation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/io_client.dart';

final address = Platform.environment['CARDINAL_DELIVERY_TEST_ADDR'];

// Widget tests normally stub HTTP. Supply a real, direct client only to
// the loopback delivery transport, leaving other widget traffic stubbed.
class _Loopback extends HttpOverrides {
  MapDelivery open(Uri endpoint) {
    if (!InternetAddress(endpoint.host).isLoopback) {
      throw StateError('Local fixture required');
    }
    final client = createHttpClient(null)..findProxy = (_) => 'DIRECT';
    return MapDelivery(endpoint, client: IOClient(client));
  }
}

Future<SharedMaps> _device({bool offline = false}) async {
  final server = Uri.parse('http://$address');
  if (!InternetAddress(server.host).isLoopback) {
    throw StateError('Local fixture required');
  }
  final dir = await Directory.systemTemp.createTemp('maps-device-');
  final app = SharedMaps(
    folder: () async => '${dir.path}/maps',
    installation: SharingInstallation(
      () async => Directory('${dir.path}/voices'),
    ),
    offline: OfflineMode.fixed(offline),
    server: server.toString(),
    delivery: _Loopback().open,
    pollInterval: const Duration(minutes: 10),
  );
  addTearDown(() async {
    app.dispose();
    app.offline.dispose();
    app.installation.dispose();
    await dir.delete(recursive: true);
  });
  await app.start();
  return app;
}

void main() {
  // Use real time for native callbacks, file I/O and the delivery service.
  LiveTestWidgetsFlutterBinding().framePolicy =
      LiveTestWidgetsFlutterBindingFramePolicy.onlyPumps;
  test(
    'two apps collaborate through the mobile transport',
    () async {
      final a = await _device();
      final b = await _device();
      final id = await a.act('', {'action': 'create', 'title': 'Weekend'});
      final url = await a.invitation(id);
      expect(a.hasError(id), isFalse);
      final invitation = SharedMapLink.parse(url)!;
      expect(invitation.map, id);
      expect(invitation.issuer, a.identity);
      final submitted = b.profile.encoded;
      expect(
        await b.act('', {'action': 'join', 'fragment': invitation.fragment}),
        id,
      );
      await b.sync();
      expect(b.find(id)?.status, MapStatus.joining);
      expect(b.showNameWarning, isTrue);
      expect(b.find(id)!.requestProfile.encoded, submitted);
      await b.updateProfile(const MapProfile('Bob', '🐢'));
      await a.sync();
      final request = a.find(id)!.requests.single;
      expect(request.author, b.identity);
      expect(request.profile.encoded, submitted);
      expect(b.find(id)!.requestProfile.encoded, submitted);
      expect(b.find(id)!.joiningName, '🐢 Bob');
      expect(request.op, b.find(id)!.requestId);
      expect(a.showNameWarning, isTrue);
      await a.act(id, {
        'action': 'approve',
        'request': request.op,
        'role': 'admin',
      });
      await a.sync();
      await b.sync();
      expect(a.showNameWarning, isFalse);
      expect(b.find(id)?.role, MapRole.admin);
      expect(await b.invitation(id), url);
      expect(b.find(id)?.visible, isFalse);
      await a.sync();
      expect(a.find(id)!.member(b.identity!)!.name, 'Bob');
      expect(a.find(id)!.member(b.identity!)!.profile.emoji, '🐢');
      expect(
        b.find(id)!.member(a.identity!)!.profile.encoded,
        a.profile.encoded,
      );

      Fields pin(String place) => {
        'action': 'add',
        'place': {
          'id': place,
          'name': place,
          'lat': 47.1,
          'lon': -122.2,
          'note': 'shared note',
          'emoji': '',
        },
      };
      await a.offline.set(true);
      await a.act(id, pin('Market'));
      await b.act(id, {
        'action': 'add_many',
        'places': [
          pin('Beach')['place'],
          pin('Jetty')['place'],
          pin('Beach')['place'],
        ],
      });
      await b.sync();
      await a.offline.set(false);
      await a.sync();
      await b.sync();
      for (final device in [a, b]) {
        expect(
          device.find(id)!.places.map((p) => p.name),
          unorderedEquals(['Market', 'Beach', 'Jetty']),
        );
        expect(
          device.find(id)!.place('Jetty')!.op,
          device.find(id)!.place('Beach')!.op,
        );
      }
      final beach = a.find(id)!.place('Beach')!;
      await a.act(id, {'action': 'report', 'op': beach.op, 'reason': 'other'});
      await a.sync();
      expect(a.hasError(id), isFalse);
      await a.block(b.identity!);
      expect(a.find(id)!.places.single.name, 'Market');
      expect(a.find(id)!.member(b.identity!)!.blocked, isTrue);
      expect(await a.installation.isBlocked(b.identity!), isTrue);
      await b.offline.set(true);
      await b.act(id, pin('Offline'));
      await b.act(id, {
        'action': 'report',
        'op': b.find(id)!.place('Market')!.op,
        'reason': 'other',
      });
      await a.act(id, {'action': 'remove', 'target': b.identity});
      await a.sync();
      SharedMap? firstRemoval;
      b.addListener(() {
        final current = b.find(id);
        if (current?.status == MapStatus.removed) firstRemoval ??= current;
      });
      await b.offline.set(false);
      await b.sync();
      expect(firstRemoval?.places, isEmpty);
      expect(firstRemoval?.pending, 1);
      final removed = b.find(id)!;
      expect(removed.status, MapStatus.removed);
      expect(removed.reports, 1);
      expect(removed.failedReports, 0);
      expect(removed.pending, 0);
      expect(removed.syncs, isFalse);
      expect(removed.needsDismissal, isTrue);
      expect(removed.draftPlaces.single, startsWith('Offline\n'));
      expect(removed.places, isEmpty);
      expect(a.find(id)!.place('Offline'), isNull);
      await b.act(id, {'action': 'forget'});
      expect(b.find(id), isNull);
    },
    skip: address == null
        ? 'Set CARDINAL_DELIVERY_TEST_ADDR to a disposable loopback service.'
        : false,
  );
  test(
    'blocking offline cancels an approval and a new join can wait for removal',
    () async {
      final owner = await _device();
      final first = await _device();
      final second = await _device();
      final id = await owner.act('', {'action': 'create', 'title': 'Tea'});
      final link = SharedMapLink.parse(await owner.invitation(id))!;
      final join = {'action': 'join', 'fragment': link.fragment};
      for (final guest in [first, second]) {
        await guest.act('', join);
        await guest.sync();
      }
      await owner.sync();
      await owner.offline.set(true);
      for (final guest in [first, second]) {
        await owner.act(id, {
          'action': 'approve',
          'request': guest.find(id)!.requestId,
          'role': 'viewer',
        });
      }
      await owner.block(first.identity!);
      expect(owner.find(id)!.pending, 1);
      await owner.offline.set(false);
      await owner.sync();
      await first.sync();
      await second.sync();
      expect(first.find(id)!.status, MapStatus.joining);
      expect(second.find(id)!.role, MapRole.viewer);

      await second.act(id, {'action': 'leave'});
      await second.sync();
      expect(second.find(id)!.status, MapStatus.left);
      await second.act('', join);
      await second.sync();
      expect(second.find(id)!.status, MapStatus.conflict);
      await owner.sync();
      await second.act('', join);
      await second.sync();
      expect(second.find(id)!.status, MapStatus.joining);
      await owner.sync();
      expect(owner.find(id)!.requests.single.author, second.identity);
    },
    skip: address == null ? 'Requires the loopback delivery fixture.' : false,
  );
  test(
    'nested copies sync across admission, role changes, edits and blocking',
    () async {
      final a = await _device();
      final b = await _device();
      final map = await a.act('', {'action': 'create', 'title': 'Portland'});
      const poi = 'poi:9223372036854775811';
      Fields edit(String action, String list, String note) => {
        'action': action,
        'list': list,
        'place': {
          'id': poi,
          'name': 'Market',
          'lat': 45.5,
          'lon': -122.6,
          'note': note,
          'emoji': '',
        },
      };
      final parent = await a.act(map, {
        'action': 'create_list',
        'name': 'Food',
      });
      final child = await a.act(map, {
        'action': 'create_list',
        'parent': parent,
        'name': 'Saturday',
      });
      await a.act(map, edit('add', parent, 'Coffee'));
      await a.act(map, edit('add', child, 'Lunch'));
      final link = SharedMapLink.parse(await a.invitation(map))!;
      await b.act('', {'action': 'join', 'fragment': link.fragment});
      await b.sync();
      await a.sync();
      expect(b.find(map)!.status, MapStatus.joining);
      await a.act(map, {
        'action': 'approve',
        'request': a.find(map)!.requests.single.op,
        'role': 'viewer',
      });
      await a.sync();
      await b.sync();
      expect(await b.invitation(map), isNull);
      final joined = b.find(map)!;
      expect(joined.role, MapRole.viewer);
      expect(joined.pathLabel(child), 'Portland › Food › Saturday');
      expect(joined.places, hasLength(2));
      expect(joined.place(poi), isNull);
      expect(joined.place(poi, list: child)?.note, 'Lunch');
      expect(joined.place(poi, list: parent)?.note, 'Coffee');
      expect(joined.visible, isFalse);
      await b.act(map, {'action': 'visible', 'list': child, 'show': true});
      expect(b.find(map)!.visible, isNull);
      expect(b.find(map)!.list(parent)!.visible, isNull);
      expect(b.find(map)!.place(poi, list: child)?.visible, isTrue);
      expect(b.find(map)!.place(poi, list: parent)?.visible, isFalse);
      expect(b.find(map)!.pending, 0);
      expect(a.find(map)!.visible, isFalse);
      await expectLater(
        b.act(map, {'action': 'create_list', 'name': 'Viewer'}),
        throwsA(anything),
      );
      await expectLater(
        b.act(map, edit('update', child, 'Viewer')),
        throwsA(anything),
      );
      await b.act(map, {
        'action': 'report',
        'op': joined.list(child)!.title!.op,
        'reason': 'other',
      });
      await b.sync();
      expect(b.hasError(map), isFalse);
      expect(b.find(map)!.pending, 0);
      await a.act(map, {
        'action': 'set_role',
        'target': b.identity,
        'role': 'admin',
      });
      await a.sync();
      await b.sync();
      expect(b.find(map)!.role, MapRole.admin);

      // Edit the same public place in different lists on two devices.
      await a.offline.set(true);
      await a.act(map, edit('update', parent, 'Order a mocha'));
      await b.act(map, edit('update', child, 'Try the soup'));
      await b.act(map, {
        'action': 'rename_list',
        'id': child,
        'name': 'Sunday',
      });
      await b.sync();
      await a.offline.set(false);
      await a.sync();
      await b.sync();
      for (final app in [a, b]) {
        expect(app.hasError(map), isFalse);
        final current = app.find(map)!;
        expect(current.pathLabel(child), 'Portland › Food › Sunday');
        expect(current.place(poi, list: parent)?.note, 'Order a mocha');
        expect(current.place(poi, list: child)?.note, 'Try the soup');
        expect(current.place(poi, list: child)?.author, b.identity);
        expect(current.places, hasLength(2));
      }
      await a.act(map, {'action': 'move_place', 'id': poi, 'list': child});
      await a.sync();
      await b.sync();
      expect(b.find(map)!.place(poi)?.author, b.identity);
      expect(b.find(map)!.place(poi)?.visible, isTrue);
      expect(b.find(map)!.list(child)!.visible, isTrue);
      expect(a.find(map)!.place(poi)?.visible, isFalse);
      expect(b.find(map)!.placesIn(child), isEmpty);
      // A pending deletion excludes the map from profile propagation. If
      // demotion cancels it, both devices must see the new name without
      // restarting or making a second profile change.
      await b.offline.set(true);
      await b.act(map, {'action': 'close'});
      await b.updateProfile(const MapProfile('Juniper', '🌲'));
      await a.act(map, {
        'action': 'set_role',
        'target': b.identity,
        'role': 'viewer',
      });
      await a.sync();
      await b.offline.set(false);
      await b.sync();
      await a.sync();
      expect(b.find(map)!.role, MapRole.viewer);
      for (final app in [a, b]) {
        expect(app.find(map)!.member(b.identity!)!.name, 'Juniper');
      }
      await a.block(b.identity!);
      final filtered = a.find(map)!;
      expect(filtered.list(child)!.title, isNull);
      expect(filtered.places.single.note, 'Order a mocha');
      expect(filtered.member(b.identity!)!.blocked, isTrue);
      expect(b.find(map)!.places, hasLength(2));
    },
    skip: address == null ? 'Requires the loopback delivery fixture.' : false,
  );
}
