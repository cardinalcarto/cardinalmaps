// Real HTTP, Dart controllers, native MLS/Loro and a disposable delivery
// server. Run with CARDINAL_DELIVERY_TEST_ADDR=127.0.0.1:8788.
import 'dart:io';

import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/shared_maps/common.dart';
import 'package:cardinal/shared_maps/controller.dart';
import 'package:cardinal/shared_maps/delivery.dart';
import 'package:cardinal/shared_maps/link.dart';
import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/profile.dart';
import 'package:cardinal/sharing/installation.dart';
import 'package:cardinal/store/store.dart';
import 'package:drift/native.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/io_client.dart';
import 'package:material_ui/material_ui.dart';

import 'package:share_plus_platform_interface/share_plus_platform_interface.dart';

import '../test/fakes/fake_purchases.dart';
import '../test/shared_maps/fake_maps.dart' show FakeShare, pumpSharedPage, tap;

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

Future<SharedMaps> _device({bool offline = false, FakePurchases? store}) async {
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
    entitlements: await fakeEntitlements(store),
    server: server.toString(),
    delivery: _Loopback().open,
    pollInterval: const Duration(minutes: 10),
  );
  addTearDown(() async {
    app.dispose();
    app.offline.dispose();
    app.entitlements.dispose();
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
      final approve = {
        'action': 'approve',
        'request': request.op,
        'role': 'admin',
      };
      await expectLater(a.act(id, approve), throwsA(MapActionError.grantAdmin));
      expect(a.find(id)!.requests.single.op, request.op);
      expect(a.showNameWarning, isTrue);
      a.entitlements.apply(const PremiumInfo(active: true));
      await a.act(id, approve);
      a.entitlements.apply(const PremiumInfo(active: false));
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
    'edits accepted offline still sync above ten and after Premium expires',
    () async {
      final a = await _device();
      final b = await _device();
      final id = await a.act('', {'action': 'create', 'title': 'Road trip'});
      final link = SharedMapLink.parse(await a.invitation(id))!;
      final join = {'action': 'join', 'fragment': link.fragment};
      await b.act('', join);
      await b.sync();
      await a.sync();
      a.entitlements.apply(const PremiumInfo(active: true));
      await a.act(id, {
        'action': 'approve',
        'request': b.find(id)!.requestId,
        'role': 'admin',
      });
      await a.sync();
      await b.sync();
      a.entitlements.apply(const PremiumInfo(active: false));

      // Each device is under the free limit until the two batches merge.
      for (final (app, city) in [(a, 'Salem'), (b, 'Eugene')]) {
        await app.offline.set(true);
        await app.act(id, {
          'action': 'add_many',
          'places': List.generate(
            6,
            (i) => {
              'id': '$city-$i',
              'name': '$city $i',
              'lat': 44.0,
              'lon': -123.0,
              'emoji': '',
              'note': '',
            },
          ),
        });
      }
      await a.offline.set(false);
      await a.sync();
      await b.offline.set(false);
      await b.sync();
      await a.sync();
      const rename = {'action': 'rename', 'title': 'Willamette Valley'};
      for (final app in [a, b]) {
        expect(app.find(id)!.places, hasLength(12));
        expect(app.find(id)!.pending, 0);
        await expectLater(app.act(id, rename), throwsA(MapActionError.places));
      }

      await b.offline.set(true);
      b.entitlements.apply(const PremiumInfo(active: true));
      await b.act(id, rename);
      b.entitlements.apply(const PremiumInfo(active: false));
      await b.offline.set(false);
      await b.sync();
      await a.sync();
      expect(a.find(id)!.title!.text, 'Willamette Valley');
      expect(b.find(id)!.pending, 0);

      // Access controls remain available even when neither editor pays.
      final applicant = await _device();
      await applicant.act('', join);
      await applicant.sync();
      await a.sync();
      await a.act(id, {
        'action': 'decline',
        'request': applicant.find(id)!.requestId,
      });
      await a.sync();
      await applicant.sync();
      expect(applicant.find(id)!.status, MapStatus.declined);
      await a.act(id, {'action': 'reset_link', 'invite': a.find(id)!.link!.id});
      expect((await a.invitation(id))!.fragment, isNot(link.fragment));
      await a.act(id, {
        'action': 'set_role',
        'target': b.identity,
        'role': 'viewer',
      });
      await a.sync();
      await b.sync();
      expect(b.find(id)!.role, MapRole.viewer);
      await a.act(id, {'action': 'remove', 'target': b.identity});
      await a.sync();
      await b.sync();
      expect(b.find(id)!.status, MapStatus.removed);
    },
    skip: address == null ? 'Requires the loopback delivery fixture.' : false,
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
      final promote = {
        'action': 'set_role',
        'target': b.identity,
        'role': 'admin',
        'expected_op': a.find(map)!.member(b.identity!)!.op,
      };
      await expectLater(
        a.act(map, {...promote, 'expected_op': '0' * 32}),
        throwsA(MapActionError.invalid),
      );
      await expectLater(
        a.act(map, promote),
        throwsA(MapActionError.grantAdmin),
      );
      expect(a.find(map)!.member(b.identity!)!.role, MapRole.viewer);
      a.entitlements.apply(const PremiumInfo(active: true));
      await a.act(map, promote);
      a.entitlements.apply(const PremiumInfo(active: false));
      await a.sync();
      await b.sync();
      expect(b.find(map)!.role, MapRole.admin);
      await expectLater(a.act(map, promote), throwsA(MapActionError.invalid));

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
  testWidgets(
    'an invited editor can delete a map for everyone from the sheet offline',
    (tester) async {
      final owner = await _device();
      owner.entitlements.apply(const PremiumInfo(active: true));
      final editor = await _device();
      final id = await owner.act('', {
        'action': 'create',
        'title': 'Day hikes',
      });
      final link = SharedMapLink.parse(await owner.invitation(id))!;
      await editor.act('', {'action': 'join', 'fragment': link.fragment});
      await editor.sync();
      await owner.sync();
      await owner.act(id, {
        'action': 'approve',
        'request': editor.find(id)!.requestId,
        'role': 'admin',
      });
      await owner.sync();
      await editor.sync();
      final binding = File('${await editor.folder()}/$id.delivery');
      expect(await binding.exists(), isTrue);
      expect(editor.find(id)!.canClose, isTrue);
      await editor.offline.set(true);
      await pumpSharedPage(tester, editor);
      await tap(tester, find.text('Day hikes'));
      await tap(tester, find.byTooltip('Map options'));
      await tap(tester, find.text('Delete map'));
      await tap(tester, find.widgetWithText(FilledButton, 'Delete map'));
      expect(editor.find(id)!.status, MapStatus.deleting);
      expect(find.text('Waiting to delete'), findsOneWidget);
      expect(find.byTooltip('Share map'), findsNothing);
      await owner.sync();
      expect(owner.find(id)!.joined, isTrue);
      await editor.offline.set(false);
      await editor.sync();
      await tester.pumpAndSettle();
      expect(editor.hasError(id), isFalse);
      expect(editor.find(id), isNull);
      expect(await binding.exists(), isFalse);
      expect(find.text('Day hikes'), findsNothing);
      await owner.sync();
      expect(owner.find(id)!.status, MapStatus.removed);
      expect(owner.find(id)!.members, isEmpty);
      expect(owner.find(id)!.title, isNull);
      await pumpSharedPage(tester, owner);
      expect(find.text('Plan a trip together'), findsOneWidget);
      expect(find.text('Day hikes'), findsNothing);
      await tester.pumpWidget(const SizedBox.shrink());
    },
    skip: address == null,
  );
  testWidgets(
    'both installations see the same submitted profile and code before approval',
    (tester) async {
      final owner = await _device();
      final applicant = await _device();
      const submitted = MapProfile('Mossy Turtle', '🐢');
      await applicant.updateProfile(submitted);
      final id = await owner.act('', {
        'action': 'create',
        'title': 'Riverside',
      });
      final invitation = SharedMapLink.parse(await owner.invitation(id))!;
      await applicant.act('', {
        'action': 'join',
        'fragment': invitation.fragment,
      });
      await applicant.sync(id);
      await owner.sync(id);
      final code = requestCode(applicant.find(id)!.requestId!);

      await pumpSharedPage(tester, applicant, location: sharedMapLocation(id));
      await applicant.updateProfile(const MapProfile('Willow', '🍃'));
      await tester.pumpAndSettle();
      for (final label in [submitted.name, submitted.emoji, code]) {
        expect(find.text(label), findsOneWidget);
      }
      expect(find.text(unverified), findsNothing);

      await pumpSharedPage(
        tester,
        owner,
        location: '${sharedMapLocation(id)}/people',
      );
      expect(find.text(unverified), findsNothing);
      await tap(tester, find.text('Review'));
      for (final label in [submitted.name, submitted.emoji, code, unverified]) {
        expect(
          find.descendant(
            of: find.byType(SimpleDialog),
            matching: find.text(label),
          ),
          findsOneWidget,
        );
      }
      await tap(tester, find.text('Approve as Viewer'));
      await owner.sync(id);
      await applicant.sync(id);
      await owner.sync(id);
      await tester.pumpAndSettle();
      expect(applicant.find(id)!.role, MapRole.viewer);
      expect(find.text('Willow'), findsOneWidget);
      expect(find.text(submitted.name), findsNothing);
      expect(owner.showNameWarning, isFalse);
      expect(applicant.showNameWarning, isTrue);
    },
    skip: address == null,
  );

  testWidgets(
    'a pasted invitation needs consent before sharing a saved POI',
    (tester) async {
      final purchases = FakePurchases();
      final a = await _device(offline: true, store: purchases);
      final b = await _device(offline: true);

      const townHall = Place(
        id: 'poi:9223372036854775811',
        kind: 'poi',
        name: 'Town hall',
        center: LngLat(-122.2, 47.5),
      );
      final store = Store(CardinalDatabase(NativeDatabase.memory()));
      addTearDown(store.close);
      await store.places.put(townHall);
      await store.saved.savePlace(townHall.id);

      Future<void> open(SharedMaps app) =>
          pumpSharedPage(tester, app, store: store);

      // Local actions complete on a native thread, independently of frames.
      Future<void> until(bool Function() ready) async {
        const interval = Duration(milliseconds: 15);
        final watch = Stopwatch()..start();
        while (!ready() && watch.elapsed < const Duration(seconds: 10)) {
          await tester.pump(interval);
        }
        expect(ready(), isTrue);
        await tester.pumpAndSettle();
      }

      Future<void> sync(SharedMaps app) async {
        await app.offline.set(false);
        await app.sync();
        await app.offline.set(true);
        await tester.pumpAndSettle();
        expect(app.hasError(app.maps.single.id), isFalse);
      }

      await open(a);
      await tap(tester, find.text('New map'));
      await tester.enterText(find.byType(TextField).first, 'Saturday');
      await tap(tester, find.text('Create'));
      await until(() => find.text('I agree').evaluate().isNotEmpty);
      expect(a.maps, isEmpty);
      await tap(tester, find.text('I agree'));
      await until(() => a.maps.isNotEmpty);
      final id = a.maps.single.id;
      await sync(a);
      final platform = SharePlatform.instance;
      final share = FakeShare();
      SharePlatform.instance = share;
      addTearDown(() => SharePlatform.instance = platform);
      await tap(tester, find.byTooltip('Share map'));
      await until(() => a.maps.single.link?.pending == true);
      expect(share.calls, isEmpty);
      await sync(a);
      expect(share.calls, isEmpty);
      await tap(tester, find.byTooltip('Share map'));
      await until(() => share.calls.isNotEmpty);
      final caption = share.calls.single.text!;
      expect(caption, startsWith('Saturday · Cardinal Maps'));
      final link = SharedMapLink.fromPaste(caption)!;
      expect(link.map, id);

      await open(b);
      await tap(tester, find.text('Join with link'));
      await tester.enterText(find.byType(TextField), caption);
      await tap(tester, find.text('Review'));
      await until(() => find.text('Request access').evaluate().isNotEmpty);
      expect(b.identity, isNull);
      expect(b.maps, isEmpty);
      expect(find.text(b.profile.name), findsOneWidget);
      await tap(tester, find.text('Request access'));
      await until(() => find.text('I agree').evaluate().isNotEmpty);
      expect(b.identity, isNull);
      expect(b.maps, isEmpty);
      await tap(tester, find.text('I agree'));
      await until(() => b.maps.isNotEmpty);
      await sync(b);
      expect(b.maps.single.status, MapStatus.joining);
      await sync(a);
      await open(a);
      await tap(tester, find.text('Saturday'));
      await tap(tester, find.text('People and sharing'));
      await tap(tester, find.text('Review'));
      await tap(tester, find.text('Approve as Editor'));
      await until(() => find.text('Upgrade').evaluate().isNotEmpty);
      expect(
        find.textContaining('Editor access requires Cardinal Premium'),
        findsOneWidget,
      );
      expect(find.textContaining('Start a free trial'), findsOneWidget);
      await tap(tester, find.text('Cancel'));
      expect(a.showNameWarning, isTrue);
      expect(a.maps.single.requests, hasLength(1));
      expect(a.maps.single.pending, 0);
      expect(purchases.offers, 0);
      await tap(tester, find.text('Review'));
      await tap(tester, find.text('Approve as Editor'));
      await until(() => find.text('Upgrade').evaluate().isNotEmpty);
      await tap(tester, find.text('Upgrade'));
      await tester.tap(find.text('Restore purchases'));
      await tester.pump();
      purchases.restoreFinds(const PremiumInfo(active: true));
      await until(() => a.maps.single.pending == 1);
      expect(a.showNameWarning, isFalse);
      expect(a.maps.single.requests, isEmpty);
      await sync(a);
      await sync(b);
      await open(b);
      await tap(tester, find.text('Saturday'));
      expect(find.text('Saturday'), findsOneWidget);
      expect(find.text('Add pin'), findsNothing);
      await tap(tester, find.byTooltip('Add to map'));
      await tap(tester, find.text('Add saved place'));
      await until(() => find.text('Town hall').evaluate().isNotEmpty);
      await tap(tester, find.text('Town hall'));
      expect(find.byType(TextField), findsNWidgets(2));
      expect(find.textContaining('47.500000'), findsNothing);
      await tester.enterText(find.byType(TextField).last, 'Meet here');
      await tap(tester, find.text('Add'));
      await until(() => b.maps.single.places.isNotEmpty);
      await sync(b);
      await sync(a);
      await open(a);
      await tap(tester, find.text('Saturday'));
      await tester.scrollUntilVisible(
        find.text('Town hall'),
        100,
        scrollable: find.byType(Scrollable).first,
      );
      expect(find.text('Meet here'), findsOneWidget);
      expect(find.byTooltip('Shared place options'), findsOneWidget);
      expect(a.maps.single.places.single.author, b.identity);
      expect(a.maps.single.places.single.id, townHall.id);
      expect(
        a.maps.single.member(b.identity!)?.profile.encoded,
        b.profile.encoded,
      );
      await tap(tester, find.byTooltip('Shared place options'));
      await tap(tester, find.text('Report'));
      await tap(tester, find.text('Shared without permission'));
      await tester.enterText(
        find.byType(TextField),
        'Submitted by the reporter.',
      );
      await tap(tester, find.text('Send report'));
      await until(() => a.maps.single.pending == 1);
      await sync(a);
      expect(a.maps.single.pending, 0);
      expect(a.maps.single.discarded, isFalse);

      // While the confirmation is open, replace the same POI at the
      // same location. Confirming removal must not delete the new note.
      final previous = a.maps.single.places.single.op;
      await tap(tester, find.byTooltip('Shared place options'));
      await tap(tester, find.text('Remove place'));
      await b.act(id, {'action': 'delete', 'id': townHall.id});
      await b.act(id, {
        'action': 'add',
        'place': {
          'id': townHall.id,
          'name': 'Town hall',
          'lat': 47.5,
          'lon': -122.2,
          'note': 'New plans',
          'emoji': '',
        },
      });
      await sync(b);
      await sync(a);
      final replacement = a.maps.single.places.single.op;
      expect(replacement, isNot(previous));
      await tap(tester, find.widgetWithText(FilledButton, 'Remove'));
      await sync(a);
      await sync(b);
      for (final device in [a, b]) {
        expect(device.maps.single.pending, 0);
        expect(device.maps.single.places.single.op, replacement);
        expect(device.maps.single.places.single.note, 'New plans');
      }
    },
    timeout: const Timeout(Duration(minutes: 1)),
    skip: address == null,
  );
}
