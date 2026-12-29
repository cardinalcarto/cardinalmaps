import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/shared_maps/controller.dart';
import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/profile.dart';
import 'package:cardinal/shared_maps/sheet.dart';
import 'package:cardinal/sharing/installation.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:share_plus_platform_interface/share_plus_platform_interface.dart';

import '../fakes/fake_app.dart';

class FakeShare extends SharePlatform {
  final calls = <ShareParams>[];

  @override
  Future<ShareResult> share(ShareParams params) async {
    calls.add(params);
    return const ShareResult('', ShareResultStatus.dismissed);
  }
}

/// Open the requested page in the real sheet navigator. Some tests switch
/// between installations, each with its own app and router.
Future<void> pumpSharedPage(
  WidgetTester tester,
  SharedMaps maps, {
  String location = sharedMapsLocation,
  Store? store,
  Size size = appScreen,
}) async {
  await tester.pumpWidget(const SizedBox.shrink());
  await pumpFakeApp(
    tester,
    sharedMaps: maps,
    entitlements: maps.entitlements,
    store: store,
    location: location,
    size: size,
  );
  SheetScaffold.controllerOf(tester.element(find.byType(SharedSheet)))
      .animateTo(const SheetAnchor.full());
  await tester.pumpAndSettle();
}

Future<void> tap(WidgetTester tester, Finder target) async {
  // A sheet's viewport is laid out at full height even while peeking.
  // Expand it before scrolling an off-screen row clear of the pinned header.
  final row = target.first;
  if (row.hitTestable().evaluate().isEmpty) {
    final context = tester.element(row);
    if (context.findAncestorWidgetOfExactType<SharedSheet>() != null) {
      final sheet = SheetScaffold.controllerOf(context);
      if (!sheet.isAtMax) {
        sheet.animateTo(const SheetAnchor.full());
        await tester.pumpAndSettle();
      }
    }
    await Scrollable.ensureVisible(tester.element(row), alignment: .5);
    await tester.pumpAndSettle();
  }
  await tester.tap(row);
  await tester.pumpAndSettle();
}

final me = 'a' * 64;
final them = 'b' * 64;
final mapId = '4' * 32;
final mapOp = '1' * 32;
final itemOp = '2' * 32;
final profileOp = '3' * 32;

Fields demoList(
  String id,
  String name, {
  String? parent,
  bool hidden = false,
  bool? visible,
}) => {
  'visible': ?visible,
  'id': id,
  'parent': parent,
  'title': hidden ? null : {'value': name, 'author': them, 'op': id},
};

Fields demoPlace({
  String? list,
  String? op,
  String id = 'poi:42',
  String name = 'Redwoods',
  String note = 'Secret picnic spot',
  String? author,
  bool? visible,
}) => {
  'visible': ?visible,
  'list': list,
  'value': {
    'id': id,
    'lat': 41.17,
    'lon': -123.42,
    'name': name,
    'note': note,
    'emoji': '🌲',
  },
  'author': author ?? them,
  'op': op ?? itemOp,
};

SharedMap demoMap({
  String? id,
  String title = 'Forest walk',
  List<Fields> lists = const [],
  List<Fields>? places,
  String role = 'admin',
  String otherRole = 'admin',
  bool? visible = true,
  bool blocked = false,
  bool request = false,
  String? requestName = '🦊 Amber Fox',
  Fields? link,
  bool hasPlace = true,
}) => SharedMap({
  'id': id ?? mapId,
  'state': 'active',
  'visible': visible,
  'title': {'value': title, 'author': me, 'op': mapOp},
  'role': role,
  'canLeave': otherRole == 'admin',
  'canClose': role == 'admin',
  'members': [
    {
      'id': me,
      'op': mapOp,
      'name': '🦦 Misty Otter',
      'role': role,
      'blocked': false,
      'leaving': false,
    },
    {
      'id': them,
      'op': profileOp,
      'name': blocked ? '' : '🐢 Sunny Turtle',
      'role': otherRole,
      'blocked': blocked,
      'leaving': false,
    },
  ],
  'link': link ?? (request ? {'id': 'f' * 32, 'pending': false} : null),
  'requests': [
    if (request) {'id': 'd' * 64, 'request': 'e' * 32, 'name': requestName},
  ],
  'lists': [
    for (final list in lists) {'visible': visible, ...list},
  ],
  'places': [
    for (final p in places ?? [if (!blocked && hasPlace) demoPlace()])
      {'visible': visible == true, ...p},
  ],
});

class FakeMaps extends SharedMaps {
  FakeMaps(this.entries, {Entitlements? entitlements})
    : super(
        folder: () => throw StateError('not using disk'),
        installation: SharingInstallation(
          () => throw StateError('not using disk'),
        ),
        offline: OfflineMode.fixed(false),
        entitlements: entitlements ?? Entitlements(const NoPurchases()),
        server: 'https://test.invalid',
      );
  List<SharedMap> entries;
  bool rulesAccepted = true;
  bool failAcceptance = false;
  @override
  Future<bool> hasAcceptedRules() async => rulesAccepted;
  @override
  Future<void> acceptRules() async {
    if (failAcceptance) throw StateError('Rules could not be saved');
    rulesAccepted = true;
  }

  @override
  MapProfile profile = const MapProfile('Misty Otter', '🦦');
  @override
  bool showNameWarning = true;
  @override
  Future<void> updateProfile(MapProfile next) async {
    profile = next;
    notifyListeners();
  }

  final actions = <Fields>[];
  final blocks = <String>[];
  final localOnly = <String>{};
  @override
  bool needsConnection(String id) => localOnly.contains(id);
  @override
  Future<void> enableSync(String id) async {
    localOnly.remove(id);
    notifyListeners();
  }

  @override
  List<SharedMap> get maps => entries;
  @override
  SharedMap? find(String map) => entries.where((e) => e.id == map).firstOrNull;
  @override
  String get identity => me;
  @override
  Future<void> start() async {}
  @override
  Future<String> act(String map, Fields action) async {
    actions.add(action);
    if (action['action'] == 'approve' &&
        find(map)!.requests.single.profile.name.isNotEmpty) {
      showNameWarning = false;
      notifyListeners();
    }
    return mapId;
  }

  @override
  Future<void> block(String author) async {
    blocks.add(author);
    setMaps([demoMap(blocked: true)]);
  }

  @override
  Future<bool> blocked(String id) async => blocks.contains(id);

  void setMaps(List<SharedMap> list) {
    entries = list;
    notifyListeners();
  }

  @override
  void dispose() {
    super.dispose();
    entitlements.dispose();
    installation.dispose();
    offline.dispose();
  }
}
