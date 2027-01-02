import 'dart:convert';

import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/shared_maps/common.dart';
import 'package:cardinal/shared_maps/map_page.dart';
import 'package:cardinal/shared_maps/maps_page.dart';
import 'package:cardinal/shared_maps/model.dart';
import 'package:cardinal/shared_maps/place_editor.dart';
import 'package:cardinal/shared_maps/profile_ui.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:drift/native.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import 'fake_maps.dart';

Future<void> enter(
  WidgetTester tester,
  FakeMaps maps, {
  Store? store,
  TargetPlatform? platform,
}) async {
  await pumpFakeApp(
    tester,
    sharedMaps: maps,
    store: store,
    platform: platform,
    location: '/saved',
  );
  await tap(tester, find.text('Shared maps'));
  expect(find.byType(SharedMapsPage), findsOneWidget);
  expect(find.text(unverified), findsNothing);
}

void main() {
  late FakeMaps maps;
  setUp(() => maps = FakeMaps([demoMap()]));
  tearDown(() => maps.dispose());

  testWidgets('100 members show three avatars on the card and two inline', (
    tester,
  ) async {
    maps.setMaps([
      SharedMap({
        'id': mapId,
        'state': 'active',
        'title': {'value': 'Forest walk', 'author': me, 'op': mapOp},
        'role': 'viewer',
        'members': [
          for (var i = 0; i < 100; i++)
            {
              'id': 'member$i',
              'op': 'op$i',
              'name': '🐢 Member $i',
              'role': 'viewer',
              'blocked': false,
              'leaving': false,
            },
        ],
      }),
    ]);
    await enter(tester, maps, platform: TargetPlatform.iOS);
    final faces = find.descendant(
      of: find.byType(MemberAvatars),
      matching: find.byType(MapAvatar),
    );
    expect(find.text('100 members'), findsOneWidget);
    expect(faces, findsNWidgets(3));
    await tap(tester, find.text('Forest walk'));
    expect(faces, findsNWidgets(2));
    expect(find.bySemanticsLabel(RegExp('100 members')), findsOneWidget);
  });

  testWidgets('a map needs affirmative agreement before the first write', (
    tester,
  ) async {
    maps.rulesAccepted = false;
    await enter(tester, maps);
    Future<void> create() async {
      await tap(tester, find.text('New map'));
      await tester.enterText(find.byType(TextField), 'Saturday');
      await tap(tester, find.text('Create'));
      expect(find.text('Shared map rules'), findsOneWidget);
      expect(maps.actions, isEmpty);
    }

    await create();
    await tap(tester, find.text('Cancel'));
    expect(maps.rulesAccepted, isFalse);
    maps.failAcceptance = true;
    await create();
    await tap(tester, find.text('I agree'));
    expect(maps.rulesAccepted, isFalse);
    expect(maps.actions, isEmpty);
    maps.failAcceptance = false;
    await create();
    await tap(tester, find.text('I agree'));
    expect(maps.rulesAccepted, isTrue);
    expect(maps.actions.single, {'action': 'create', 'title': 'Saturday'});
    expect(maps.showNameWarning, isTrue);
  });

  testWidgets('reporting a map does not require accepting the rules', (
    tester,
  ) async {
    maps.rulesAccepted = false;
    await enter(tester, maps);
    await tap(tester, find.text('Forest walk'));
    await tap(tester, find.byTooltip('Map options'));
    await tap(tester, find.text('Report map'));
    await tap(tester, find.text('Shared without permission'));
    await tap(tester, find.text('Send report'));
    expect(maps.actions.single['action'], 'report_map');
    expect(maps.rulesAccepted, isFalse);
  });

  testWidgets(
    'a single profile edits both name and avatar before creating a map',
    (tester) async {
      maps.rulesAccepted = false;
      await enter(tester, maps);
      expect(find.text('Moderation notices'), findsNothing);
      expect(find.textContaining(me.substring(0, 12)), findsNothing);
      expect(find.text('Misty Otter'), findsOneWidget);
      expect(find.text('🦦'), findsNWidgets(2)); // Profile and group portrait.
      await tap(tester, find.byTooltip('Edit profile'));
      expect(find.text(unverified), findsNothing);
      expect(
        tester.widget<TextField>(find.byType(TextField)).autocorrect,
        isTrue,
      );
      await tap(tester, find.text('Try another name and emoji'));
      await tester.enterText(find.byType(TextField), 'Marin');
      await tap(tester, find.text('🐼').last);
      await tap(tester, find.text('Save'));
      expect(maps.profile.name, 'Misty Otter');
      await tap(tester, find.text('Cancel'));
      await tap(tester, find.text('Save'));
      await tap(tester, find.text('I agree'));
      expect(maps.profile.encoded, '🐼 Marin');
      expect(find.text('Marin'), findsOneWidget);
      expect(find.text('🐼'), findsOneWidget);
      await tap(tester, find.text('New map'));
      expect(find.byType(TextField), findsOneWidget);
      expect(find.text(unverified), findsNothing);
      expect(
        tester.widget<TextField>(find.byType(TextField)).autocorrect,
        isTrue,
      );
      await tester.enterText(find.byType(TextField), 'Saturday');
      await tap(tester, find.text('Create'));
      expect(maps.actions.single, {'action': 'create', 'title': 'Saturday'});
      expect(find.text('Add pin'), findsNothing);
      expect(find.byIcon(Icons.flag_outlined), findsNothing);
      await tap(tester, find.byTooltip('Map options'));
      await tap(tester, find.text('Report map'));
      expect(find.text('Report map'), findsOneWidget);
      expect(find.textContaining('installation ID'), findsNothing);
    },
  );

  testWidgets('declining keeps the warning until the first accepted request', (
    tester,
  ) async {
    maps.setMaps([demoMap(request: true)]);
    await enter(tester, maps);
    await tap(tester, find.text('Forest walk'));
    await tap(tester, find.text('People and sharing'));
    expect(find.textContaining(them.substring(0, 12)), findsNothing);
    expect(find.text(unverified), findsNothing);
    expect(find.text('Amber Fox'), findsOneWidget);
    expect(find.text('🦊'), findsOneWidget);
    expect(find.text('EEEE EEEE'), findsOneWidget);
    await tap(tester, find.text('Review'));
    for (final label in ['Amber Fox', '🦊', 'EEEE EEEE']) {
      expect(
        find.descendant(
          of: find.byType(SimpleDialog),
          matching: find.text(label),
        ),
        findsOneWidget,
      );
    }
    expect(find.text(unverified), findsOneWidget);
    await tap(tester, find.text('Decline'));
    await tap(tester, find.text('Review'));
    expect(find.text(unverified), findsOneWidget);
    await tap(tester, find.text('Approve as Viewer'));
    await tap(tester, find.text('Review'));
    expect(find.text(unverified), findsNothing);
  });

  testWidgets(
    'legacy requests still have a code and stale requests cannot be approved',
    (tester) async {
      maps.setMaps([demoMap(request: true, requestName: null)]);
      await enter(tester, maps);
      await tap(tester, find.text('Forest walk'));
      await tap(tester, find.text('People and sharing'));
      expect(find.text('Name unavailable'), findsOneWidget);
      await tap(tester, find.text('Review'));
      expect(find.text('EEEE EEEE'), findsWidgets);
      expect(find.text(unverified), findsNothing);
      maps.setMaps([demoMap(request: true)]);
      await tester.pumpAndSettle();
      expect(find.text('Approve as Viewer'), findsNothing);
      await tap(tester, find.text('Close'));
      await tap(tester, find.text('Review'));
      expect(find.text(unverified), findsOneWidget);
      maps.setMaps([demoMap()]);
      await tester.pumpAndSettle();
      expect(find.text('Request no longer available'), findsOneWidget);
      expect(find.text('Approve as Editor'), findsNothing);
      expect(maps.actions, isEmpty);
    },
  );

  testWidgets('pasted links stay out of keyboard suggestions', (tester) async {
    await enter(tester, maps);
    await tap(tester, find.text('Join with link'));
    final field = tester.widget<TextField>(find.byType(TextField));
    expect(field.autocorrect, isFalse);
    expect(field.enableSuggestions, isFalse);
    expect(field.obscureText, isTrue);
    expect(find.text(unverified), findsNothing);
  });

  testWidgets('deleting a shared map is separate from leaving it', (
    tester,
  ) async {
    await enter(tester, maps);
    await tap(tester, find.text('Forest walk'));
    await tap(tester, find.byTooltip('Map options'));
    await tap(tester, find.text('Delete map'));
    expect(find.text('Delete map for everyone?'), findsOneWidget);
    expect(
      find.text(
        'Forest walk and all its lists, places and notes will be permanently deleted.',
      ),
      findsOneWidget,
    );
    await tap(tester, find.text('Cancel'));
    expect(maps.actions, isEmpty);
    await tap(tester, find.text('People and sharing'));
    await tap(tester, find.text('Leave map'));
    expect(find.text('Leave this map?'), findsOneWidget);
    await tap(tester, find.widgetWithText(FilledButton, 'Leave map'));
    expect(maps.actions.single, {'action': 'leave'});
    await tap(tester, find.byTooltip('Map options'));
    await tap(tester, find.text('Delete map'));
    await tap(tester, find.widgetWithText(FilledButton, 'Delete map'));
    expect(maps.actions.last, {'action': 'close'});
    expect(find.byType(SharedMapsPage), findsOneWidget);
  });

  testWidgets('the last editor can delete without a promotion prompt', (
    tester,
  ) async {
    maps.setMaps([demoMap(otherRole: 'viewer')]);
    await enter(tester, maps);
    await tap(tester, find.text('Forest walk'));
    await tap(tester, find.text('People and sharing'));
    expect(find.text('Leave map'), findsNothing);
    expect(
      find.text('Make another member an editor before leaving.'),
      findsNothing,
    );
    await tester.pageBack();
    await tester.pumpAndSettle();
    await tap(tester, find.byTooltip('Map options'));
    await tap(tester, find.text('Delete map'));
    // A peer can change our role while this confirmation is open.
    maps.setMaps([demoMap(role: 'viewer')]);
    await tester.pumpAndSettle();
    await tap(tester, find.widgetWithText(FilledButton, 'Delete map'));
    expect(maps.actions, isEmpty);
    expect(find.text('You can no longer delete this map.'), findsOneWidget);
  });

  testWidgets('a local draft can be discarded from People and sharing', (
    tester,
  ) async {
    maps.setMaps([
      SharedMap({
        'id': mapId,
        'state': 'creating',
        'unpublished': true,
        'canClose': true,
        'role': 'admin',
      }),
    ]);
    maps.localOnly.add(mapId);
    await enter(tester, maps);
    await tap(tester, find.text('Shared map'));
    await tap(tester, find.byTooltip('Map options'));
    expect(find.text('Delete map'), findsNothing);
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    await tap(tester, find.text('People and sharing'));
    expect(find.text('Delete map'), findsNothing);
    await tap(tester, find.text('Discard draft'));
    await tap(tester, find.text('Cancel'));
    expect(maps.actions, isEmpty);
    await tap(tester, find.text('Discard draft'));
    await tap(tester, find.widgetWithText(FilledButton, 'Discard draft'));
    expect(maps.actions.single, {'action': 'discard_draft'});
  });

  testWidgets(
    'removal leaves copyable drafts and report outcomes until confirmed',
    (tester) async {
      final removed = SharedMap({
        'id': mapId,
        'state': 'removed',
        'discarded': true,
        'needsDismissal': true,
        'draftTitle': 'Local plans',
        'draftLists': ['Sunset spots', 'Tea'],
        'draftPlaces': [
          {
            'emoji': '',
            'name': 'Beach',
            'note': 'At sunset',
            'lat': 1.0,
            'lon': 2.0,
          },
        ],
        'reports': 3,
        'pending': 1,
        'failedReports': 1,
      });
      maps.setMaps([removed]);
      expect(removed.syncs, isTrue);
      expect(removed.places, isEmpty);
      await enter(tester, maps);
      await tap(tester, find.textContaining('Review pending work'));
      expect(find.byTooltip('Sync now'), findsOneWidget);
      expect(
        find.text('1 sent · 1 pending · 1 couldn’t be sent'),
        findsOneWidget,
      );
      expect(find.text('Local plans'), findsOneWidget);
      expect(find.text('Sunset spots\nTea'), findsOneWidget);
      expect(find.text('Beach\nAt sunset\n1.0, 2.0'), findsOneWidget);
      expect(find.text('People and sharing'), findsNothing);
      await tap(tester, find.text('Dismiss'));
      await tap(tester, find.text('Cancel'));
      expect(maps.actions, isEmpty);
      await tap(tester, find.text('Dismiss'));
      await tap(tester, find.text('Delete and dismiss'));
      expect(maps.actions.single, {'action': 'forget'});
    },
  );

  testWidgets('a join conflict does not look like a rejection', (tester) async {
    final conflict = SharedMap({'id': mapId, 'state': 'conflict'});
    maps.setMaps([conflict]);
    expect(conflict.openBeforeJoining, isFalse);
    await enter(tester, maps);
    expect(find.text('Request declined'), findsNothing);
    await tap(tester, find.text('Couldn’t request access'));
    expect(
      find.text('Try opening the invitation again later.'),
      findsOneWidget,
    );
    expect(find.text('Cancel request'), findsNothing);
    await tap(tester, find.text('Dismiss'));
    expect(maps.actions.single, {'action': 'forget'});
  });

  for (final state in ['left', 'closed']) {
    testWidgets('a failed report remains visible when the map is $state', (
      tester,
    ) async {
      maps.setMaps([
        SharedMap({
          'id': mapId,
          'state': state,
          'needsDismissal': true,
          'reports': 1,
          'failedReports': 1,
        }),
      ]);
      await enter(tester, maps);
      const warning = 'Your report couldn’t be sent.';
      await tap(tester, find.textContaining(warning));
      expect(find.text(warning), findsOneWidget);
      expect(find.text('People and sharing'), findsNothing);
      await tap(tester, find.text('Dismiss'));
      expect(maps.actions.single, {'action': 'forget'});
    });
  }

  testWidgets('an expired request can be dismissed or replaced', (
    tester,
  ) async {
    final expired = SharedMap({'id': mapId, 'state': 'expired'});
    maps.setMaps([expired]);
    expect(expired.openBeforeJoining, isFalse);
    await enter(tester, maps);
    await tap(tester, find.text('Request expired'));
    expect(
      find.text('Open the invitation to request access again.'),
      findsOneWidget,
    );
    expect(find.byTooltip('Sync now'), findsNothing);
    expect(find.text('Cancel request'), findsNothing);
    await tap(tester, find.text('Dismiss'));
    expect(maps.actions.single, {'action': 'forget'});
  });

  testWidgets('an invitation cannot silently replace drafts after removal', (
    tester,
  ) async {
    maps.setMaps([
      SharedMap({
        'id': mapId,
        'state': 'removed',
        'needsDismissal': true,
        'draftTitle': 'Local plans',
      }),
    ]);
    await pumpFakeApp(tester, sharedMaps: maps);
    final fragment = base64Url
        .encode([1, 0, ...List.filled(16, 0x44), ...List.filled(112, 3)])
        .replaceAll('=', '');
    await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
      'flutter/navigation',
      SystemChannels.navigation.codec.encodeMethodCall(
        MethodCall('pushRouteInformation', {
          'location': 'https://cardinal.place/map/join#$fragment',
        }),
      ),
      (_) {},
    );
    await tester.pumpAndSettle();
    expect(find.text('Request access'), findsNothing);
    await tap(tester, find.text('Review pending work'));
    expect(find.text('Local plans'), findsOneWidget);
    expect(find.byTooltip('Sync now'), findsNothing);
    expect(maps.actions, isEmpty);
  });

  testWidgets('a local map waits for explicit sync consent', (tester) async {
    maps.localOnly.add(mapId);
    await enter(tester, maps);
    expect(find.textContaining('Sync is off'), findsOneWidget);
    await tap(tester, find.text('Forest walk'));
    final sync = find.widgetWithIcon(IconButton, Icons.sync);
    expect(tester.widget<IconButton>(sync).onPressed, isNull);
    await tap(tester, find.text('Enable sync'));
    expect(find.textContaining('https://test.invalid'), findsOneWidget);
    await tap(tester, find.text('Cancel'));
    expect(maps.needsConnection(mapId), isTrue);
    await tap(tester, find.text('Enable sync'));
    await tap(tester, find.widgetWithText(FilledButton, 'Enable sync'));
    expect(maps.needsConnection(mapId), isFalse);
    expect(find.text('Enable sync'), findsNothing);
  });

  testWidgets(
    'A place leads to one map report with only the reporter’s explanation',
    (tester) async {
      await enter(tester, maps);
      expect(find.byTooltip('Report map'), findsNothing);
      await tap(tester, find.text('Forest walk'));
      expect(find.byType(SharedMapPage), findsOneWidget);
      expect(find.byTooltip('Share map'), findsOneWidget);
      expect(find.text(unverified), findsNothing);
      expect(find.byTooltip('Report map'), findsNothing);
      expect(find.byTooltip('Shared place options'), findsOneWidget);
      await tap(tester, find.text('Redwoods'));
      final sheet = SheetScaffold.controllerOf(
        tester.element(find.byType(PlacePage)),
      );
      expect(sheet.extent, sheet.anchors.last.extent);
      expect(sheet.isAtMax, isFalse);
      sheet.animateTo(PlacePage.endAnchor);
      await tester.pumpAndSettle();
      expect(find.text('Social'), findsOneWidget);
      expect(find.text(unverified), findsNothing);
      expect(find.textContaining(them.substring(0, 12)), findsNothing);
      expect(find.text('Sunny Turtle'), findsOneWidget);
      expect(find.text('Secret picnic spot'), findsOneWidget);
      await tap(tester, find.byTooltip('Shared place options'));
      expect(find.textContaining('Report'), findsOneWidget);
      await tap(tester, find.text('Report'));
      expect(find.text('Report map'), findsOneWidget);
      expect(find.text('Forest walk'), findsOneWidget);
      expect(find.text('Redwoods'), findsNothing);
      expect(find.text('Secret picnic spot'), findsNothing);
      expect(find.text('Sunny Turtle'), findsNothing);
      expect(find.textContaining('moderators can read'), findsOneWidget);
      expect(
        tester.widget<TextField>(find.byType(TextField)).controller!.text,
        isEmpty,
      );
      expect(
        tester
            .widget<FilledButton>(
              find.widgetWithText(FilledButton, 'Send report'),
            )
            .onPressed,
        isNull,
      );
      await tap(tester, find.text('Impersonation'));
      expect(maps.actions, isEmpty);
      await tester.enterText(
        find.byType(TextField),
        '  My explanation.\nMore detail.  ',
      );
      await tap(tester, find.text('Send report'));
      expect(maps.actions.single, {
        'action': 'report_map',
        'reason': 'impersonation',
        'details': 'My explanation.\nMore detail.',
      });
    },
  );

  testWidgets(
    'the explanation stays editable on validation errors and private on cancel',
    (tester) async {
      await enter(tester, maps);
      await tap(tester, find.text('Forest walk'));
      await tap(tester, find.byTooltip('Map options'));
      await tap(tester, find.text('Report map'));
      await tap(tester, find.text('Other'));
      await tester.enterText(find.byType(TextField), '🐢' * 1025);
      // Let the growing field lay out before scrolling to its actions.
      await tester.pumpAndSettle();
      await tap(tester, find.text('Send report'));
      expect(find.text('Please shorten this text'), findsOneWidget);
      expect(maps.actions, isEmpty);
      await tester.enterText(find.byType(TextField), 'A private draft');
      await tester.pumpAndSettle();
      await tap(tester, find.text('Cancel'));
      expect(maps.actions, isEmpty);
      await tap(tester, find.byTooltip('Shared place options'));
      await tap(tester, find.text('Report'));
      expect(
        tester.widget<TextField>(find.byType(TextField)).controller!.text,
        isEmpty,
      );
      maps.setMaps([]);
      await tester.pumpAndSettle();
      expect(find.text('Send report'), findsNothing);
      expect(maps.actions, isEmpty);
    },
  );

  testWidgets(
    'reporting a pending request stays separate from admitting them',
    (tester) async {
      maps.setMaps([demoMap(request: true)]);
      await enter(tester, maps);
      await tap(tester, find.text('Forest walk'));
      await tap(tester, find.text('People and sharing'));
      await tap(tester, find.text('Review'));
      await tap(tester, find.text('Report request'));
      expect(find.byType(TextField), findsNothing);
      await tap(tester, find.text('Impersonation'));
      expect(maps.actions.single, {
        'action': 'report',
        'op': 'e' * 32,
        'reason': 'impersonation',
      });
      expect(maps.showNameWarning, isTrue);
    },
  );

  testWidgets(
    'member reporting points at the profile. Block keeps membership separate',
    (tester) async {
      await enter(tester, maps, platform: TargetPlatform.iOS);
      await tap(tester, find.text('Forest walk'));
      await tap(tester, find.text('People and sharing'));
      expect(find.text(unverified), findsNothing);
      await tap(tester, find.text('Misty Otter (you)'));
      expect(find.text('Edit profile'), findsOneWidget);
      expect(find.text('Report'), findsNothing);
      await tap(tester, find.text('Misty Otter (you)'));
      await tap(tester, find.text('Sunny Turtle'));
      expect(find.text('Remove member'), findsOneWidget);
      await tap(tester, find.text('Report'));
      await tap(tester, find.text('Other'));
      expect(maps.actions.single, {
        'action': 'report',
        'op': profileOp,
        'reason': 'other',
      });
      await tap(tester, find.text('Block'));
      expect(find.textContaining('still read shared maps'), findsOneWidget);
      await tap(tester, find.widgetWithText(FilledButton, 'Block'));
      expect(maps.blocks, [them]);
      expect(maps.actions, hasLength(1));
      expect(find.text('Sunny Turtle'), findsNothing);
      expect(find.text('🐢'), findsNothing);
      expect(find.text('Blocked member'), findsOneWidget);
      await tap(tester, find.text('Make viewer'));
      await tap(tester, find.text('Change role'));
      expect(maps.actions.last, {
        'action': 'set_role',
        'target': them,
        'expected_op': profileOp,
        'role': 'viewer',
      });
      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();
      expect(find.text('Redwoods'), findsNothing);
    },
  );

  testWidgets('promoting a member explains who an editor can remove', (
    tester,
  ) async {
    maps.setMaps([demoMap(otherRole: 'viewer')]);
    await enter(tester, maps);
    await tap(tester, find.text('Forest walk'));
    await tap(tester, find.text('People and sharing'));
    await tap(tester, find.text('Sunny Turtle'));
    await tap(tester, find.text('Make editor'));
    expect(find.text('Change this member to Editor?'), findsOneWidget);
    expect(find.textContaining('edit or delete the map'), findsOneWidget);
    expect(
      find.textContaining('change roles, and remove members (including you).'),
      findsOneWidget,
    );
    expect(maps.actions, isEmpty);
    await tap(tester, find.text('Change role'));
    expect(maps.actions.single, {
      'action': 'set_role',
      'target': them,
      'expected_op': profileOp,
      'role': 'admin',
    });
  });

  testWidgets(
    'viewers can report and leave but have no edit or admission controls',
    (tester) async {
      maps.setMaps([demoMap(role: 'viewer')]);
      await enter(tester, maps);
      await tap(tester, find.text('Forest walk'));
      expect(find.text('Add pin'), findsNothing);
      expect(find.byTooltip('Add to map'), findsNothing);
      expect(find.byTooltip('Share map'), findsNothing);
      await tap(tester, find.byTooltip('Map options'));
      expect(find.text('Rename map'), findsNothing);
      expect(find.text('Delete map'), findsNothing);
      await tap(tester, find.text('Report map'));
      await tap(tester, find.text('Other'));
      await tap(tester, find.text('Send report'));
      expect(maps.actions.single, {'action': 'report_map', 'reason': 'other'});
      await tap(tester, find.text('People and sharing'));
      expect(find.byTooltip('Share map'), findsNothing);
      expect(find.text('Reset link'), findsNothing);
      expect(find.text('Leave map'), findsOneWidget);
      await tap(tester, find.text('Sunny Turtle'));
      expect(find.text('Report'), findsOneWidget);
      expect(find.text('Remove member'), findsNothing);
      expect(find.text('Make viewer'), findsNothing);
    },
  );

  testWidgets('editors can grant access. The UI never calls them admins', (
    tester,
  ) async {
    maps.setMaps([demoMap(request: true)]);
    await enter(tester, maps);
    await tap(tester, find.text('Forest walk'));
    await tap(tester, find.text('People and sharing'));
    await tap(tester, find.text('Review'));
    expect(find.textContaining('admin'), findsNothing);
    expect(find.text(unverified), findsOneWidget);
    expect(find.text('EEEE EEEE'), findsWidgets);
    expect(find.textContaining('d' * 12), findsNothing);
    await tap(tester, find.text('Approve as Editor'));
    expect(maps.actions.single, {
      'action': 'approve',
      'request': 'e' * 32,
      'role': 'admin',
    });
  });

  const poi = Place(
    id: 'poi:279',
    kind: 'poi',
    name: 'Cafe',
    center: LngLat(4.5, 51.0),
  );
  testWidgets(
    'adding a private saved place starts with the public name and an empty note',
    (tester) async {
      final store = fakeStore();
      await store.places.put(poi);
      await store.saved.savePlace(poi.id);
      final copy = (await store.saved.watch().first).allPlaces.single;
      await store.saved.edit(copy, name: 'My alias', note: 'Private details');
      await enter(tester, maps, store: store);
      await tap(tester, find.text('Forest walk'));
      await tap(tester, find.byTooltip('Add to map'));
      await tap(tester, find.text('Add saved place'));
      await tap(tester, find.text('My alias'));
      expect(find.text('Private details'), findsNothing);
      expect(find.textContaining('51.000000'), findsNothing);
      expect(find.byType(TextField), findsNWidgets(2));
      expect(
        tester.widget<TextField>(find.byType(TextField).last).autocorrect,
        isTrue,
      );
      await tap(tester, find.widgetWithText(FilledButton, 'Add'));
      expect(maps.actions.single, {
        'action': 'add',
        'place': {
          'id': 'poi:279',
          'lat': 51.0,
          'lon': 4.5,
          'name': 'Cafe',
          'note': '',
          'emoji': '',
        },
      });
    },
  );

  testWidgets(
    'a concurrent deletion cannot select another saved POI for sharing',
    (tester) async {
      await enter(tester, maps);
      final context = tester.element(find.byType(SharedMapsPage));
      final review = openScreen<void>(
        context,
        ReviewSavedList(
          mapId: mapId,
          places: const [
            poi,
            Place(
              id: 'poi:42',
              name: 'Redwoods',
              kind: 'poi',
              center: LngLat(-123.42, 41.17),
            ),
          ],
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Redwoods'), findsNothing);
      expect(find.text('Add 1 place'), findsOneWidget);
      maps.setMaps([demoMap(hasPlace: false)]);
      await tester.pumpAndSettle();
      expect(find.text('Redwoods'), findsOneWidget);
      expect(find.text('Add 1 place'), findsOneWidget);
      await tap(tester, find.text('Redwoods'));
      expect(find.text('Add 2 places'), findsOneWidget);
      // A new copy arrives and disappears again. Restore no old consent.
      maps.setMaps([demoMap()]);
      await tester.pumpAndSettle();
      maps.setMaps([demoMap(hasPlace: false)]);
      await tester.pumpAndSettle();
      await tap(tester, find.text('Add 1 place'));
      await review;
      final shared = maps.actions.single['places'] as List;
      expect(shared.single['id'], poi.id);
    },
  );

  testWidgets(
    'list copies share only reviewed public fields in one operation',
    (tester) async {
      final store = Store(CardinalDatabase(NativeDatabase.memory()));
      addTearDown(store.close);
      await tester.runAsync(() async {
        final parent = await store.saved.createList('Lunch plans');
        final child = await store.saved.createList(
          'Private stops',
          parent: parent,
        );
        Future<void> save(Place place, int list) async {
          await store.places.put(place);
          await store.saved.savePlace(place.id);
          final copy = (await store.saved.watch().first)
              .copiesOf(place.id)
              .single;
          await store.saved.edit(
            copy,
            name: 'My alias',
            note: 'Private details',
            emoji: '🌲',
          );
          await store.saved.move([copy], list);
        }

        await save(poi, parent);
        await save(
          const Place(
            id: 'poi:281',
            kind: 'poi',
            name: 'Farm',
            center: LngLat(2.5, 3.5),
          ),
          parent,
        );
        await save(
          const Place(
            id: 'poi:282',
            kind: 'poi',
            name: 'House',
            center: LngLat(2.4, 3.4),
          ),
          child,
        );
      });
      await enter(tester, maps, store: store);
      await tap(tester, find.text('Forest walk'));
      await tap(tester, find.byTooltip('Add to map'));
      await tap(tester, find.text('Add saved list'));
      await tap(tester, find.text('Lunch plans'));
      expect(find.text(unverified), findsNothing);
      expect(find.byTooltip('Report map'), findsNothing);
      expect(find.text('Add 2 places'), findsOneWidget);
      expect(find.text('House'), findsNothing);
      expect(find.text('My alias'), findsNothing);
      expect(find.text('Private details'), findsNothing);
      expect(find.text('51.0, 4.5'), findsNothing);
      await tap(tester, find.text('Farm'));
      expect(maps.actions, isEmpty);
      await tap(tester, find.text('Add 1 place'));
      expect(maps.actions.single, {
        'action': 'add_many',
        'places': [
          {
            'id': 'poi:279',
            'lat': 51.0,
            'lon': 4.5,
            'name': 'Cafe',
            'note': '',
            'emoji': '',
          },
        ],
      });
      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump(Duration.zero);
      await tester.runAsync(() async {
        final tree = await store.saved.watch().first;
        expect(tree.allPlaces, hasLength(3));
        expect(tree.copiesOf(poi.id).single.note, 'Private details');
        expect(tree.copiesOf(poi.id).single.customName, 'My alias');
      });
    },
  );

  testWidgets('copy from place card requires review before adding', (
    tester,
  ) async {
    final store = fakeStore();
    await store.places.put(poi);
    await pumpFakeApp(
      tester,
      sharedMaps: maps,
      store: store,
      location: placeLocation(poi.id),
    );
    await tester.drag(find.text('Cafe').first, const Offset(0, -500));
    await tester.pumpAndSettle();
    await tap(tester, find.text('Add to shared map'));
    expect(find.byTooltip('Report map'), findsNothing);
    await tap(tester, find.text('Forest walk'));
    expect(maps.actions, isEmpty);
    await tap(tester, find.text('Cancel'));
    expect(maps.actions, isEmpty);
  });

  testWidgets(
    'review invitation before joining. Link never enters the router',
    (tester) async {
      maps.setMaps([]);
      final router = await pumpFakeApp(tester, sharedMaps: maps);
      final fragment = base64Url
          .encode([1, 0, ...List.filled(128, 3)])
          .replaceAll('=', '');
      await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
        'flutter/navigation',
        SystemChannels.navigation.codec.encodeMethodCall(
          MethodCall('pushRouteInformation', {
            'location': 'https://cardinal.place/map/join#$fragment',
          }),
        ),
        (_) {},
      );
      await tester.pumpAndSettle();
      expect(find.text('Shared map invitation'), findsOneWidget);
      expect(find.text(unverified), findsNothing);
      expect(find.text('Viewer'), findsNothing);
      expect(find.textContaining('membership'), findsNothing);
      expect(find.textContaining('shared voices'), findsNothing);
      expect(maps.actions, isEmpty);
      expect(router.state.uri.toString(), isNot(contains(fragment)));
      expect(find.byType(TextField), findsNothing);
      expect(find.text(maps.profile.name), findsOneWidget);
      await tap(tester, find.text('Request access'));
      expect(maps.actions.single, {'action': 'join', 'fragment': fragment});
      expect(maps.showNameWarning, isTrue);
      expect(router.state.uri.toString(), isNot(contains(fragment)));
    },
  );
}
