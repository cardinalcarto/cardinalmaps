/// Settings' navigation voice page, in each state and transition: see
/// `NavigationVoicePage`.
library;

import 'dart:async';

import 'package:cardinal/directions/connections.dart';
import 'package:cardinal/directions/route_source.dart' show TravelMode;
import 'package:cardinal/directions/transit_plan.dart' show TransitAccess;
import 'package:cardinal/go/go_controller.dart';
import 'package:cardinal/go/go_directions.dart';
import 'package:cardinal/go/go_scope.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_scope.dart';
import 'package:cardinal/navigation/shared_fixes.dart';
import 'package:cardinal/navigation/speech.dart';
import 'package:cardinal/offline/downloads/database.dart';
import 'package:cardinal/offline/downloads/engine.dart';
import 'package:cardinal/offline/downloads/plan.dart';
import 'package:cardinal/offline/format.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/offline/offline_scope.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/paywall.dart';
import 'package:cardinal/premium/premium_badge.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/speech/clone_voice_page.dart' show maxVoiceNameLength;
import 'package:cardinal/speech/enhanced_voices.dart';
import 'package:cardinal/speech/navigation_voice.dart';
import 'package:cardinal/speech/navigation_voice_page.dart';
import 'package:cardinal/speech/navigation_voice_samples.dart';
import 'package:cardinal/speech/pocket_speaker.dart';
import 'package:cardinal/speech/speech_download.dart';
import 'package:cardinal/speech/shared_voice_page.dart';
import 'package:cardinal/speech/speech_engine.dart';
import 'package:cardinal/speech/voice_share.dart';
import 'package:cardinal/speech/user_voices.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/adaptive.dart' show AppSwitch;
import 'package:cardinal/ui/theme.dart';
import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoActionSheet,
        CupertinoActionSheetAction,
        CupertinoAlertDialog,
        CupertinoButton,
        CupertinoColors,
        CupertinoDialogAction,
        CupertinoIcons,
        CupertinoListTile,
        CupertinoNavigationBar,
        CupertinoSlider,
        CupertinoTextField;
import 'package:flutter/rendering.dart' show RenderParagraph, SemanticsAction;
import 'package:flutter/services.dart' show LogicalKeyboardKey, MethodChannel;
import 'package:flutter_slidable/flutter_slidable.dart'
    show CustomSlidableAction;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_downloads.dart';
import '../fakes/fake_navigation.dart';
import '../fakes/fake_place_store.dart';
import '../fakes/fake_purchases.dart';
import '../fakes/fake_routes.dart';
import '../fakes/fake_saved_store.dart';
import '../fakes/fake_speech_audio.dart';
import '../fakes/fake_speech_engine.dart';
import '../fakes/fake_transit.dart';
import '../fakes/fake_user_voices.dart';
import '../go/go_fakes.dart';
import '../go/go_journey.dart';
import '../fakes/voice_settings.dart';

/// A [FakeSpeechEngine] writing into a log shared with the platform's voice.
class _Engine extends FakeSpeechEngine {
  _Engine(this._log);

  final List<String> _log;

  @override
  List<String> get log => _log;
}

const _speechId = 200;

class _Link implements VoiceLink {
  @override
  String? get creator => null;
  @override
  Map<String, Object?> localRecord() => {};

  @override
  bool downloaded = false;

  int downloads = 0;
  Completer<void>? pending;
  Object? failure;
  Completer<void>? loading;
  FakeSpeechVoice? loaded;

  @override
  Future<void> prepare({VoiceSharing? sharing}) async {
    if (!downloaded) downloads++;
    await pending?.future;
    if (failure case final error?) throw error;
    downloaded = true;
  }

  @override
  Future<T> withFile<T>(
    Future<T> Function(String path) load, {
    VoiceSharing? sharing,
  }) async {
    await prepare();
    final voice = await load('/tmp/shared.safetensors');
    if (voice is FakeSpeechVoice) loaded = voice;
    await loading?.future;
    return voice;
  }
}

class _Downloads extends FakeOfflineDownloads {
  bool failRead = false;
  bool missingFiles = false;

  @override
  Future<SpeechFiles?> speechFiles() async {
    if (failRead) throw Exception('read failed');
    if (missingFiles) return null;
    return super.speechFiles();
  }
}

/// The page over fakes, with navigation's speaker over fakes saying its samples.
class _Page {
  _Page({
    required this.entitlements,
    Map<String, String> voices = const {},
    List<String> builtins = const ['alba', 'bill_boerst', 'peter_yearsley'],
  }) : voices = FakeUserVoices(voices) {
    downloads.readySpeechFiles = fakeSpeechFiles(voices: builtins);
  }

  final Entitlements entitlements;
  final FakeUserVoices voices;
  final settings = VoiceSettings();
  final downloads = _Downloads();

  /// What synthesis and the platform's voice did, in order: see [said].
  final log = <String>[];
  late final engine = _Engine(log);
  final player = FakePcmPlayer();
  final focus = FakeFocus();
  late final shared = SharedSpeechFocus(focus);
  late final platform = FakePlatformSpeaker(log, shared.share());
  late final speaker = PocketSpeaker(
    platform: platform,
    downloads: Future.value(downloads),
    settings: settings,
    userVoicePath: voices.path,
    canUseUserVoices: () => entitlements.allows(PremiumFeature.userVoices),
    userVoicesAllowance: entitlements,
    player: player,
    open: engine.open,
    focus: shared.share(),
  );

  /// How many times Clone a voice's flow was opened.
  int adds = 0;

  /// Speech's data, ready.
  void ready() => downloads.emit([
    fakeRegion(_speechId, kind: RegionKind.speech, state: RegionState.ready),
  ]);

  void region(
    RegionState state, {
    int bytesDone = 0,
    int bytesTotal = 62 * 1000 * 1000,
  }) => downloads.emit([
    fakeRegion(
      _speechId,
      kind: RegionKind.speech,
      state: state,
      bytesDone: bytesDone,
      bytesTotal: bytesTotal,
    ),
  ]);

  Future<String?> get choice => settings.get(navigationVoice);

  /// What was said, in order: `pocket <voice>: <text>` as synthesis started each, and
  /// `platform: <text>` as the platform's voice was told each. Synthesis's at other than
  /// the app's default speed and pitch have them after the text ([spokenAtAppDefaults]).
  List<String> get said => [
    for (final e in log)
      if (e.startsWith('speak '))
        _spoken(e)
      else if (e.startsWith('platform: '))
        e,
  ];

  static String _spoken(String e) {
    final rest = e.substring('speak '.length);
    final space = rest.indexOf(' ');
    final path = rest.substring(0, space);
    final file = path.substring(path.lastIndexOf('/') + 1);
    return 'pocket ${file.replaceAll('.safetensors', '')}: '
        '${spokenAtAppDefaults(rest.substring(space + 1))}';
  }

  Future<void> pump(
    WidgetTester tester, {
    TargetPlatform? platform,
    OfflineMode? offline,
    NavigationController? navigation,
    GoController? go,
    Future<OfflineDownloads?>? opening,
    bool settle = true,
    Widget? home,
  }) async {
    tester.view
      ..physicalSize = appScreen * 2
      ..devicePixelRatio = 2;
    addTearDown(tester.view.reset);
    Widget app = MaterialApp(
      theme: platform == null
          ? null
          : appTheme(Brightness.light, platform: platform),
      home:
          home ??
          NavigationVoicePage(openCloneVoice: (context) async => adds++),
    );
    if (navigation != null) {
      app = NavigationScope(
        controller: navigation,
        screen: NavigationScreen(),
        child: app,
      );
    }
    if (go != null) {
      final directions = GoDirections(
        go: go,
        navigation: fakeNavigationController(),
        routes: FakeRoutes(),
      );
      addTearDown(directions.dispose);
      app = GoScope(controller: go, directions: directions, child: app);
    }
    await tester.pumpWidget(
      PremiumScope(
        entitlements: entitlements,
        child: OfflineModeScope(
          mode: offline ?? OfflineMode.fixed(false),
          child: StoreScope(
            store: storeWith(settings),
            child: OfflineScope(
              downloads: opening ?? Future.value(downloads),
              freeBytes: () async => 64 * 1000 * 1000 * 1000,
              child: SpeechScope(
                voices: voices,
                samples: speaker,
                cloning: speaker,
                recorder: null,
                child: app,
              ),
            ),
          ),
        ),
      ),
    );
    if (settle) await tester.pumpAndSettle();
  }
}

/// A store of fakes keeping its settings in [settings].
Store storeWith(SettingsStore settings) {
  final places = FakePlaceStore();
  return Store.withoutDatabase(
    places: places,
    saved: FakeSavedStore(places),
    settings: settings,
  );
}

Finder _row(String label) => find.ancestor(
  of: find.text(label),
  matching: find.byWidgetPredicate(
    (w) => w is ListTile || w is CupertinoListTile,
  ),
);

/// Whether [label]'s row is ticked.
bool _ticked(String label) => find
    .descendant(
      of: _row(label),
      matching: find.byWidgetPredicate(
        (w) =>
            w is Icon &&
            (w.icon == Icons.check || w.icon == CupertinoIcons.checkmark),
      ),
    )
    .evaluate()
    .isNotEmpty;

/// The labels ticked, of [labels].
List<String> _tickedOf(List<String> labels) => [
  for (final label in labels)
    if (_ticked(label)) label,
];

const _all = [
  'System voice',
  'Alba',
  'Bill Boerst',
  'Peter Yearsley',
  'Mum',
  'Dad',
];

bool _tappable(WidgetTester tester, String label) =>
    tester.widget<ListTile>(_row(label)).onTap != null;

double _badgeOpacity(WidgetTester tester, String label) => tester
    .widget<AnimatedOpacity>(
      find.descendant(
        of: find.descendant(
          of: _row(label),
          matching: find.byType(PremiumBadge),
        ),
        matching: find.byType(AnimatedOpacity),
      ),
    )
    .opacity;

final _size = formatBytes(fakeSpeechPlan().bytes);

/// Match any preview line while checking the voice and delivery exactly.
Matcher _sample(String voice, {double? speed, double pitch = 0.0}) {
  final delivery = speed == null ? '' : ' (speed $speed, pitch $pitch)';
  return isIn(navigationVoiceSamples.map((text) => '$voice: $text$delivery'));
}

void main() {
  group('enhanced voices', () {
    final toggle = find.text('Enhanced voices');

    // Let the download stream and each of the three timed speech streams
    // finish cancelling their subscriptions outside the widget clock.
    Future<void> settleSetup(WidgetTester tester) async {
      for (var i = 0; i < 6; i++) {
        await tester.pump();
        await tester.runAsync(() => Future<void>.delayed(Duration.zero));
      }
      await tester.pumpAndSettle();
    }

    AppSwitch control(WidgetTester tester) =>
        tester.widget<AppSwitch>(find.byType(AppSwitch));

    testWidgets('downloads on request, checks silently, then enables', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      expect(page.downloads.startedEnhanced, isEmpty);
      expect(control(tester).value, isFalse);
      expect(find.textContaining('129 MB'), findsOneWidget);
      await tester.tap(toggle);
      await settleSetup(tester);
      expect(page.downloads.startedEnhanced, hasLength(1));
      expect(find.textContaining('Downloading enhanced'), findsOneWidget);
      expect(control(tester).onChanged, isNull);
      expect(await page.settings.get(enhancedVoiceCheck), isNull);

      page.engine.stalls = true;
      page.downloads.enhanced(RegionState.ready);
      await settleSetup(tester);
      expect(find.textContaining('Checking whether'), findsOneWidget);
      expect(control(tester).value, isFalse);
      expect(await page.settings.get(enhancedVoiceCheck), isNull);
      page.engine.stalls = false;
      page.engine.utterances.single
        ..say(page.engine.chunks.first)
        ..end();
      await settleSetup(tester);
      expect(page.engine.utterances, hasLength(3));
      expect(page.player.utterances, isEmpty);
      expect(control(tester).value, isTrue);
      expect(
        (await page.settings.get(enhancedVoiceCheck))!.result,
        VoiceCheck.enabled,
      );
      expect(await page.choice, isNull);
      await tester.tap(toggle);
      await settleSetup(tester);
      expect(control(tester).value, isFalse);
      await tester.tap(toggle);
      await settleSetup(tester);
      expect(control(tester).value, isTrue);
      expect(page.downloads.startedEnhanced, hasLength(1));
      expect(page.engine.utterances, hasLength(3));
    });

    testWidgets('a failed download keeps standard voices and offers a retry', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      await tester.tap(toggle);
      await settleSetup(tester);
      page.downloads.enhanced(RegionState.failed);
      await settleSetup(tester);
      expect(
        find.textContaining('Couldn’t download enhanced voices'),
        findsOneWidget,
      );
      expect(control(tester).value, isFalse);
      expect(control(tester).onChanged, isNotNull);
      expect(await page.settings.get(enhancedVoiceCheck), isNull);
      expect(page.engine.log, isEmpty);
    });

    testWidgets('offline mode blocks a new download', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester, offline: OfflineMode.fixed(true));
      expect(find.textContaining('Turn off offline mode'), findsOneWidget);
      expect(control(tester).onChanged, isNull);
      expect(page.downloads.startedEnhanced, isEmpty);
    });

    testWidgets('a slow phone keeps the reason and can retry offline', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      page.downloads.enhanced(RegionState.ready);
      await page.settings.set(enhancedVoiceCheck, (
        installation: '202',
        result: VoiceCheck.tooSlow,
      ));
      await page.pump(
        tester,
        offline: OfflineMode.fixed(true),
        platform: TargetPlatform.iOS,
      );
      expect(
        find.textContaining('Standard voices are still on'),
        findsOneWidget,
      );
      expect(control(tester).value, isFalse);
      await tester.tap(toggle);
      await settleSetup(tester);
      expect(control(tester).value, isTrue);
      expect(page.downloads.startedEnhanced, isEmpty);
    });
  });

  group('without the data', () {
    testWidgets('my voices first, the system voice ticked, and Download '
        'voices with its size', (tester) async {
      final page = _Page(entitlements: await activeEntitlements());
      await page.pump(tester);
      expect(
        tester.getTopLeft(find.text('My voices')).dy,
        lessThan(tester.getTopLeft(find.text('System voice')).dy),
      );
      expect(
        tester.getTopLeft(find.text('System voice')).dy,
        lessThan(tester.getTopLeft(find.text('Built-in voices')).dy),
      );
      expect(_tickedOf(_all), ['System voice']);
      expect(find.text('Clone a voice'), findsOneWidget);
      // Nothing to make a voice with yet.
      expect(_tappable(tester, 'Clone a voice'), isFalse);
      expect(find.text('Download voices'), findsOneWidget);
      expect(find.text(_size), findsOneWidget);
      expect(_tappable(tester, 'Download voices'), isTrue);
      expect(page.downloads.plannedSpeech, ['eng']);
      expect(find.text('Alba'), findsNothing);
    });

    testWidgets('while it is measured, the row is there with no number, and '
        'keeps its height as the size arrives', (tester) async {
      final page = _Page(entitlements: await activeEntitlements());
      final measured = Completer<SpeechPlan?>();
      page.downloads.onPlanSpeech = (_) => measured.future;
      await page.pump(tester);
      final rect = tester.getRect(_row('Download voices'));
      expect(_tappable(tester, 'Download voices'), isFalse);
      expect(find.textContaining('MB'), findsNothing);
      final above = tester.getRect(_row('System voice'));

      measured.complete(fakeSpeechPlan());
      await tester.pumpAndSettle();
      expect(find.text(_size), findsOneWidget);
      expect(tester.getRect(_row('Download voices')), rect);
      expect(tester.getRect(_row('System voice')), above);
      expect(_tappable(tester, 'Download voices'), isTrue);
    });

    testWidgets("when it can't be measured, it says it's unavailable", (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements());
      page.downloads.onPlanSpeech = (_) async =>
          throw Exception('no connection');
      await page.pump(tester);
      expect(find.text('Unavailable right now'), findsOneWidget);
      expect(_tappable(tester, 'Download voices'), isFalse);
    });

    testWidgets('in offline mode it asks nothing, and needs internet', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements());
      final mode = OfflineMode(SettingsStore.inMemory());
      await mode.set(true);
      await page.pump(tester, offline: mode);
      expect(find.text('Needs internet'), findsOneWidget);
      expect(_tappable(tester, 'Download voices'), isFalse);
      expect(page.downloads.plannedSpeech, isEmpty);

      // Offline mode off: it's measured then.
      await mode.set(false);
      await tester.pumpAndSettle();
      expect(page.downloads.plannedSpeech, ['eng']);
      expect(find.text(_size), findsOneWidget);
    });

    testWidgets('for a language the app has no model for, only the system '
        'voice is offered, and nothing is asked', (tester) async {
      tester.platformDispatcher.localeTestValue = const Locale('de');
      addTearDown(tester.platformDispatcher.clearLocaleTestValue);
      final page = _Page(entitlements: await activeEntitlements());
      await page.pump(tester);
      expect(
        find.text(
          'For English guidance only. Other languages use the system voice.',
        ),
        findsOneWidget,
      );
      expect(find.text('Built-in voices'), findsNothing);
      expect(find.text('Download voices'), findsNothing);
      expect(page.downloads.plannedSpeech, isEmpty);
      expect(_tickedOf(_all), ['System voice']);
    });

    testWidgets('a release with no model for the language has no row', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements());
      page.downloads.onPlanSpeech = (_) async => null;
      await page.pump(tester);
      expect(page.downloads.plannedSpeech, ['eng']);
      expect(find.text('Built-in voices'), findsNothing);
      expect(find.text('Download voices'), findsNothing);
    });

    testWidgets('nothing shows until the data, the setting and the voices '
        'are read', (tester) async {
      final page = _Page(entitlements: await activeEntitlements());
      final opening = Completer<OfflineDownloads?>();
      await page.pump(tester, opening: opening.future);
      expect(find.text('System voice'), findsNothing);
      expect(find.text('Navigation voice'), findsOneWidget);
      opening.complete(page.downloads);
      await tester.pumpAndSettle();
      expect(find.text('System voice'), findsOneWidget);
      expect(find.text(_size), findsOneWidget);
    });
  });

  group('downloading', () {
    testWidgets('Download starts it, its progress shows, and once ready the '
        'built-in voices take its place, with Alba ticked', (tester) async {
      final page = _Page(entitlements: await activeEntitlements());
      await page.pump(tester);
      // The system voice, ticked as the default, tapped: still the default.
      await tester.tap(find.text('System voice'));
      await tester.pumpAndSettle();
      expect(await page.choice, isNull);

      final rect = tester.getRect(_row('Download voices'));
      await tester.tap(find.text('Download voices'));
      await tester.pump();
      expect(page.downloads.startedSpeech.single.language, 'eng');
      expect(await page.settings.get(speechDownloadOffered), isTrue);
      // At once, before the region is there.
      expect(find.text('Downloading…'), findsOneWidget);
      expect(_tappable(tester, 'Download voices'), isFalse);

      page.region(RegionState.downloading, bytesDone: 12 * 1000 * 1000);
      await tester.pump();
      expect(
        find.text(
          'Downloading · ${formatBytes(12 * 1000 * 1000)} of '
          '${formatBytes(62 * 1000 * 1000)}',
        ),
        findsOneWidget,
      );
      expect(tester.getRect(_row('Download voices')), rect);

      page.region(RegionState.installing);
      await tester.pump();
      expect(find.text('Finishing…'), findsOneWidget);
      expect(tester.getRect(_row('Download voices')), rect);

      page.ready();
      await tester.pumpAndSettle();
      expect(find.text('Download voices'), findsNothing);
      expect(_tickedOf(_all), ['Alba']);
      expect(await page.choice, isNull);
      // Clone a voice can be used now.
      expect(_tappable(tester, 'Clone a voice'), isTrue);
    });

    testWidgets('Retry reads the installed voices again without downloading', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      page.downloads.failRead = true;
      await page.pump(tester);
      expect(find.text('Could not read voices'), findsOneWidget);
      page.downloads.failRead = false;
      await tester.tap(find.text('Retry'));
      await tester.pumpAndSettle();
      expect(page.downloads.retried, isEmpty);
      expect(_tickedOf(_all), ['Alba']);
    });

    testWidgets('another ready notification retries missing files', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      page.downloads.missingFiles = true;
      await page.pump(tester);
      expect(find.text('Finishing…'), findsNothing);
      page.downloads.missingFiles = false;
      page.ready();
      await tester.pumpAndSettle();
      expect(_tickedOf(_all), ['Alba']);
    });

    testWidgets('a failed download says so, and Retry retries it', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements());
      page.region(RegionState.downloading);
      await page.pump(tester);
      final rect = tester.getRect(_row('Download voices'));
      // A region already there isn't measured again.
      expect(page.downloads.plannedSpeech, isEmpty);

      page.region(RegionState.failed);
      await tester.pumpAndSettle();
      expect(find.text('Download failed'), findsOneWidget);
      expect(tester.getRect(_row('Download voices')), rect);
      await tester.tap(find.text('Retry'));
      await tester.pumpAndSettle();
      expect(page.downloads.retried, [_speechId]);

      page.region(RegionState.downloading);
      await tester.pumpAndSettle();
      expect(find.text('Retry'), findsNothing);
      expect(tester.getRect(_row('Download voices')), rect);
    });

    testWidgets('on iOS too, the row keeps its height from state to state', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements());
      await page.pump(tester, platform: TargetPlatform.iOS);
      final rect = tester.getRect(_row('Download voices'));
      for (final state in [
        RegionState.downloading,
        RegionState.failed,
        RegionState.installing,
      ]) {
        page.region(state);
        await tester.pump();
        await tester.pump();
        expect(tester.getRect(_row('Download voices')), rect, reason: '$state');
      }
    });
  });

  group('with the data', () {
    testWidgets("the built-in voices by name, Kyutai's capitalised, and "
        'Alba ticked with nothing chosen', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        builtins: ['peter_yearsley', 'alba', 'bill_boerst'],
      )..ready();
      await page.pump(tester);
      final tops = [
        for (final label in ['Alba', 'Bill Boerst', 'Peter Yearsley'])
          tester.getTopLeft(find.text(label)).dy,
      ];
      expect(tops, [...tops]..sort());
      expect(_tickedOf(_all), ['Alba']);
      expect(find.text('Download voices'), findsNothing);
      expect(page.downloads.plannedSpeech, isEmpty);
    });

    testWidgets('a built-in voice tapped is ticked and chosen at once, and '
        'says the sample', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      await tester.tap(find.text('Bill Boerst'));
      await tester.pump();
      expect(_tickedOf(_all), ['Bill Boerst']);
      expect(await page.choice, builtinVoice('bill_boerst'));
      await tester.pumpAndSettle();
      expect(page.said, [_sample('pocket bill_boerst')]);
      expect(page.player.log, contains('finish'));
      expect(page.focus.log, ['request', 'abandon']);
    });

    testWidgets('tapping the same voice again plays a different line', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      for (var i = 0; i < 2; i++) {
        await tester.tap(find.text('Alba'));
        await tester.pumpAndSettle();
      }
      expect(page.said, [_sample('pocket alba'), _sample('pocket alba')]);
      expect(page.said.last, isNot(page.said.first));
    });

    testWidgets('the system voice tapped is chosen, and the platform voice '
        'says the sample', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      await tester.tap(find.text('System voice'));
      await tester.pumpAndSettle();
      expect(_tickedOf(_all), ['System voice']);
      expect(await page.choice, systemVoice);
      expect(page.said, [_sample('platform')]);
      expect(page.engine.log, isNot(contains(startsWith('open '))));
    });

    testWidgets('a tap cuts off the sample still being said', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      page.engine.stalls = true;
      await tester.tap(find.text('Bill Boerst'));
      await tester.pumpAndSettle();
      final first = page.engine.utterances.single;
      expect(first.ended, isFalse);

      page.engine.stalls = false;
      await tester.tap(find.text('Peter Yearsley'));
      await tester.pumpAndSettle();
      expect(first.cancelled, isTrue);
      expect(page.engine.utterances.last.text, isNot(first.text));
      expect(page.player.log, contains('stop'));
      expect(page.said, [
        _sample('pocket bill_boerst'),
        _sample('pocket peter_yearsley'),
      ]);
      expect(_tickedOf(_all), ['Peter Yearsley']);
    });

    testWidgets('during turn-by-turn, a voice is chosen without a sample', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      final trip = fakeNavigationController()
        ..start(
          route: fakeRoute([
            [1.52, 42.50],
            [1.53, 42.51],
          ]),
          mode: TravelMode.driving,
          wheelchair: false,
        );
      expect(trip.state, isNot(NavigationState.idle));
      await page.pump(tester, navigation: trip);
      await tester.tap(find.text('Bill Boerst'));
      await tester.pumpAndSettle();
      expect(_tickedOf(_all), ['Bill Boerst']);
      expect(await page.choice, builtinVoice('bill_boerst'));
      await tester.tap(find.text('System voice'));
      await tester.pumpAndSettle();
      expect(page.said, isEmpty);
      expect(page.player.log, isEmpty);
      // Its fixes' fake may never say it's stopped them.
      unawaited(trip.end());
      await tester.pumpAndSettle();
    });

    testWidgets('while go mode follows a trip, a voice is chosen without a '
        'sample', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      final go = GoController(
        location: SharedFixes(FakeNavigationLocation()),
        planner: FakePlanner(),
        source: FakeTransit(),
        clock: () => at(0),
      );
      addTearDown(go.dispose);
      final trip = goTrip();
      go.start(
        ConnectionChain(trip.journey),
        destination: trip.destination,
        access: TransitAccess.walking,
      );
      await page.pump(tester, go: go);
      await tester.tap(find.text('Peter Yearsley'));
      await tester.pumpAndSettle();
      expect(await page.choice, builtinVoice('peter_yearsley'));
      expect(page.said, isEmpty);
      unawaited(go.end());
      await tester.pumpAndSettle();
    });

    testWidgets('on iOS, grouped lists under a navigation bar, ticks on the '
        'end', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester, platform: TargetPlatform.iOS);
      expect(find.byType(CupertinoNavigationBar), findsOneWidget);
      expect(find.byType(AppBar), findsNothing);
      expect(find.text('My voices'), findsOneWidget);
      expect(find.text('Built-in voices'), findsOneWidget);
      await tester.tap(find.text('Mum'));
      await tester.pumpAndSettle();
      expect(_tickedOf(_all), ['Mum']);
      expect(page.said, [_sample('pocket me')]);
    });
  });

  group('my voices with premium', () {
    testWidgets('no badge; a voice of mine tapped is chosen, and says the '
        'sample in it', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum', 'dad': 'Dad'},
      )..ready();
      await page.pump(tester);
      // By name, before Clone a voice.
      final tops = [
        for (final label in ['Dad', 'Mum', 'Clone a voice'])
          tester.getTopLeft(find.text(label)).dy,
      ];
      expect(tops, [...tops]..sort());
      expect(_badgeOpacity(tester, 'Mum'), 0);
      expect(_badgeOpacity(tester, 'Clone a voice'), 0);
      await tester.tap(find.text('Mum'));
      await tester.pump();
      expect(_tickedOf(_all), ['Mum']);
      expect(find.byType(PaywallSheet), findsNothing);
      await tester.pumpAndSettle();
      expect(await page.choice, userVoice('me'));
      expect(page.said, [_sample('pocket me')]);
    });

    testWidgets('Clone a voice opens the flow that makes one', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      await tester.tap(find.text('Clone a voice'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsNothing);
      expect(page.adds, 1);
    });

    testWidgets('without the data, Clone a voice does nothing', (tester) async {
      final page = _Page(entitlements: await fakeEntitlements());
      await page.pump(tester);
      await tester.tap(find.text('Clone a voice'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsNothing);
      expect(page.adds, 0);
    });

    testWidgets("during turn-by-turn, Clone a voice says it isn't available, "
        'and opens nothing', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      final trip = fakeNavigationController()
        ..start(
          route: fakeRoute([
            [1.52, 42.50],
            [1.53, 42.51],
          ]),
          mode: TravelMode.driving,
          wheelchair: false,
        );
      await page.pump(tester, navigation: trip);
      await tester.tap(find.text('Clone a voice'));
      await tester.pump();
      expect(
        find.text("Cloning a voice isn't available during a trip"),
        findsOneWidget,
      );
      expect(page.adds, 0);
      // The toast fades by itself.
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
      unawaited(trip.end());
      await tester.pumpAndSettle();
    });

    testWidgets("while go mode follows a trip, Clone a voice says it isn't "
        'available, and opens nothing', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      final go = GoController(
        location: SharedFixes(FakeNavigationLocation()),
        planner: FakePlanner(),
        source: FakeTransit(),
        clock: () => at(0),
      );
      addTearDown(go.dispose);
      final trip = goTrip();
      go.start(
        ConnectionChain(trip.journey),
        destination: trip.destination,
        access: TransitAccess.walking,
      );
      await page.pump(tester, go: go);
      await tester.tap(find.text('Clone a voice'));
      await tester.pump();
      expect(
        find.text("Cloning a voice isn't available during a trip"),
        findsOneWidget,
      );
      expect(page.adds, 0);
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
      unawaited(go.end());
      await tester.pumpAndSettle();
    });
  });

  group('my voices without premium', () {
    void expectLanguageBeforePurchase(WidgetTester tester, String action) {
      final pitch = find.descendant(
        of: find.byType(PaywallSheet),
        matching: find.textContaining(
          'personal and shared voices for English guidance only. '
          'Other languages use the system voice.',
        ),
      );
      expect(pitch, findsOneWidget);
      expect(
        tester.getBottomLeft(pitch).dy,
        lessThan(tester.getTopLeft(find.text(action)).dy),
      );
    }

    testWidgets('a badge on each, and a voice of mine chosen speaks as Alba, '
        'kept for when premium is back', (tester) async {
      final service = FakePurchases();
      final page = _Page(
        entitlements: await fakeEntitlements(service),
        voices: {'me': 'Mum'},
      )..ready();
      await page.settings.set(navigationVoice, userVoice('me'));
      await page.pump(tester);
      expect(_badgeOpacity(tester, 'Mum'), 1);
      expect(_badgeOpacity(tester, 'Clone a voice'), 1);
      expect(_tickedOf(_all), ['Alba']);

      // Premium back, from anywhere: the voice is ticked again.
      service.update(const PremiumInfo(active: true));
      await tester.pumpAndSettle();
      expect(_tickedOf(_all), ['Mum']);
      expect(_badgeOpacity(tester, 'Mum'), 0);
    });

    testWidgets('a voice of mine opens the paywall; closed, nothing is '
        'chosen', (tester) async {
      final page = _Page(
        entitlements: await fakeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      await tester.tap(find.text('Mum'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsOneWidget);
      expect(find.text(PremiumFeature.userVoices.pitch), findsOneWidget);
      await tester.tapAt(const Offset(10, 10));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsNothing);
      expect(await page.choice, isNull);
      expect(_tickedOf(_all), ['Alba']);
      expect(page.said, isEmpty);
    });

    testWidgets('a voice of mine, bought in the paywall, is chosen and says '
        'the sample', (tester) async {
      final service = FakePurchases();
      final page = _Page(
        entitlements: await fakeEntitlements(service),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      expect(find.text('For English guidance only.'), findsOneWidget);
      await tester.tap(find.text('Mum'));
      await tester.pumpAndSettle();
      expectLanguageBeforePurchase(tester, 'Start free trial');
      await tester.tap(find.text('Start free trial'));
      await tester.pump();
      service.purchaseSucceeds();
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsNothing);
      expect(await page.choice, userVoice('me'));
      expect(_tickedOf(_all), ['Mum']);
      expect(page.said, [_sample('pocket me')]);
    });

    testWidgets(
      'a shared English preview and purchase leave French guidance with '
      'the system voice',
      (tester) async {
        tester.platformDispatcher.localeTestValue = const Locale('fr', 'FR');
        addTearDown(tester.platformDispatcher.clearLocaleTestValue);
        final service = FakePurchases(
          store: PremiumStore.appStore,
          offering: const PremiumOffer(price: r'$4.99'),
        );
        final page = _Page(entitlements: await fakeEntitlements(service))
          ..ready();
        await page.pump(
          tester,
          platform: TargetPlatform.iOS,
          home: SharedVoicePage(link: _Link()),
        );
        expect(
          find.textContaining(
            'directions in English. Other languages use the system voice.',
          ),
          findsOneWidget,
        );
        expect(find.textContaining('every drive'), findsNothing);
        await tester.tap(find.text('Play preview'));
        await tester.pumpAndSettle();
        expect(page.said.single, startsWith('pocket shared: '));
        await tester.tap(find.text('Install voice'));
        await tester.pumpAndSettle();
        expectLanguageBeforePurchase(tester, 'Subscribe');
        expect(service.purchases, isEmpty);
        await tester.tap(find.text('Subscribe'));
        await tester.pump();
        service.purchaseSucceeds();
        await tester.pumpAndSettle();
        expect(find.text('Use for English guidance'), findsOneWidget);
        await tester.enterText(find.byType(EditableText), 'Alex');
        await tester.pumpAndSettle();
        await tester.tap(find.text('Install'));
        await tester.pumpAndSettle();
        final saved = (await page.voices.list()).single;
        expect(await page.choice, userVoice(saved.id));
        expect(
          find.textContaining('is selected for English guidance'),
          findsOneWidget,
        );

        await page.speaker.prepare('fr-FR');
        await page.speaker.speak('Tournez à gauche.');
        await tester.pumpAndSettle();
        expect(page.said.last, 'platform: Tournez à gauche.');
        await page.speaker.prepare('en-US');
        await page.speaker.speak('Turn left.');
        await tester.pumpAndSettle();
        expect(page.said.last, 'pocket ${saved.id}: Turn left.');
      },
    );

    testWidgets('Clone a voice opens the paywall, and the flow once bought', (
      tester,
    ) async {
      final service = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(service))
        ..ready();
      await page.pump(tester);
      await tester.tap(find.text('Clone a voice'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsOneWidget);
      expect(page.adds, 0);
      await tester.tap(find.text('Start free trial'));
      await tester.pump();
      service.purchaseSucceeds();
      await tester.pumpAndSettle();
      expect(page.adds, 1);
    });

    testWidgets('a trip started while the paywall was open: Clone a voice, '
        "bought, says it isn't available, and opens nothing", (tester) async {
      final service = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(service))
        ..ready();
      final trip = fakeNavigationController();
      await page.pump(tester, navigation: trip);
      await tester.tap(find.text('Clone a voice'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsOneWidget);
      trip.start(
        route: fakeRoute([
          [1.52, 42.50],
          [1.53, 42.51],
        ]),
        mode: TravelMode.driving,
        wheelchair: false,
      );
      await tester.tap(find.text('Start free trial'));
      await tester.pump();
      service.purchaseSucceeds();
      await tester.pumpAndSettle();
      expect(
        find.text("Cloning a voice isn't available during a trip"),
        findsOneWidget,
      );
      expect(page.adds, 0);
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
      unawaited(trip.end());
      await tester.pumpAndSettle();
    });

    testWidgets('Clone a voice, the paywall closed, opens nothing', (
      tester,
    ) async {
      final page = _Page(entitlements: await fakeEntitlements())..ready();
      await page.pump(tester);
      await tester.tap(find.text('Clone a voice'));
      await tester.pumpAndSettle();
      await tester.tapAt(const Offset(10, 10));
      await tester.pumpAndSettle();
      expect(page.adds, 0);
    });
  });

  group('deleting a voice of mine', () {
    Future<void> menuDelete(WidgetTester tester, String name) async {
      await tester.tap(
        find.descendant(
          of: _row(name),
          matching: find.byTooltip('More options'),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('Delete'));
      await tester.pumpAndSettle();
      expect(find.text('Delete “$name”?'), findsOneWidget);
    }

    testWidgets('from its menu, asked first; the one chosen goes back to the '
        'default', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum', 'dad': 'Dad'},
      )..ready();
      await page.settings.set(navigationVoice, userVoice('me'));
      await page.pump(tester);
      expect(_tickedOf(_all), ['Mum']);

      await menuDelete(tester, 'Mum');
      await tester.tap(find.text('Delete'));
      await tester.pumpAndSettle();
      expect(page.voices.deleted, ['me']);
      expect(find.text('Mum'), findsNothing);
      expect(await page.choice, isNull);
      expect(_tickedOf(_all), ['Alba']);
    });

    testWidgets('Cancel keeps it', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      await menuDelete(tester, 'Mum');
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(page.voices.deleted, isEmpty);
      expect(find.text('Mum'), findsOneWidget);
    });

    testWidgets('one not chosen leaves the setting alone', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum', 'dad': 'Dad'},
      )..ready();
      await page.settings.set(navigationVoice, userVoice('me'));
      await page.pump(tester);
      await menuDelete(tester, 'Dad');
      await tester.tap(find.text('Delete'));
      await tester.pumpAndSettle();
      expect(page.voices.deleted, ['dad']);
      expect(await page.choice, userVoice('me'));
    });

    testWidgets('without premium too: it is your data', (tester) async {
      final page = _Page(
        entitlements: await fakeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      await menuDelete(tester, 'Mum');
      expect(find.byType(PaywallSheet), findsNothing);
      await tester.tap(find.text('Delete'));
      await tester.pumpAndSettle();
      expect(page.voices.deleted, ['me']);
    });

    testWidgets("on iOS, swiped left to Delete, asked first", (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.settings.set(navigationVoice, userVoice('me'));
      await page.pump(tester, platform: TargetPlatform.iOS);
      expect(find.byIcon(CupertinoIcons.ellipsis_circle), findsOneWidget);
      await tester.drag(find.text('Mum'), const Offset(-120, 0));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Delete'));
      await tester.pumpAndSettle();
      expect(find.text('Delete “Mum”?'), findsOneWidget);
      await tester.tap(find.text('Delete').last);
      await tester.pumpAndSettle();
      expect(page.voices.deleted, ['me']);
      expect(find.text('Mum'), findsNothing);
      expect(await page.choice, isNull);
    });

    // Over several frames, as a finger does: the pane that deletes is built
    // once the row is past its actions.
    Future<void> swipeAway(WidgetTester tester) async {
      await tester.timedDrag(
        find.text('Mum'),
        const Offset(-400, 0),
        const Duration(milliseconds: 300),
      );
      await tester.pumpAndSettle();
    }

    for (final platform in [TargetPlatform.iOS, TargetPlatform.android]) {
      testWidgets(
        'on $platform, swiped all the way, asked first; Cancel puts it '
        'back',
        (tester) async {
          final page = _Page(
            entitlements: await activeEntitlements(),
            voices: {'me': 'Mum'},
          )..ready();
          await page.pump(tester, platform: platform);
          await swipeAway(tester);
          expect(find.text('Delete “Mum”?'), findsOneWidget);
          await tester.tap(find.text('Cancel'));
          await tester.pumpAndSettle();
          expect(page.voices.deleted, isEmpty);
          expect(find.text('Mum'), findsOneWidget);

          await swipeAway(tester);
          await tester.tap(find.text('Delete').last);
          await tester.pumpAndSettle();
          expect(page.voices.deleted, ['me']);
          expect(find.text('Mum'), findsNothing);
        },
      );
    }
  });

  group('shared voices', () {
    void expectNoOffer(WidgetTester tester, FakePurchases store) {
      expect(find.text('Play preview'), findsNothing);
      expect(find.text('Install voice'), findsNothing);
      expect(find.textContaining('Cardinal Maps Premium'), findsNothing);
      expect(find.byType(PaywallSheet), findsNothing);
      expect(find.byType(AppSwitch), findsNothing);
      for (final label in ['Report voice', 'Block creator']) {
        final button = find.widgetWithText(TextButton, label);
        expect(tester.widget<TextButton>(button).onPressed, isNotNull);
      }
      expect(store.offers, 0);
      expect(store.purchases, isEmpty);
    }

    testWidgets('opening waits for one voice download without playing', (
      tester,
    ) async {
      final store = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(store))..ready();
      final link = _Link()..pending = Completer<void>();
      await page.pump(tester, home: SharedVoicePage(link: link), settle: false);
      await tester.pump();
      expect(link.downloads, 1);
      expect(find.byType(LinearProgressIndicator), findsOneWidget);
      expectNoOffer(tester, store);
      page.region(RegionState.downloading);
      await tester.pump();
      page.ready();
      await tester.pump();
      link.pending!.complete();
      await tester.pumpAndSettle();
      expect(link.downloads, 1);
      expect(find.text('Install voice'), findsOneWidget);
      expect(page.log, isEmpty);
      expect(await page.voices.list(), isEmpty);
      expect(store.offers, 0);
    });

    for (final (failure, message) in [
      (
        const SharingError('This voice is unavailable.'),
        'This voice is unavailable.',
      ),
      (
        const SharingError('You blocked this creator.'),
        'You blocked this creator.',
      ),
      (const FormatException('private details'), 'Couldn’t open this voice'),
    ]) {
      testWidgets('no install or checkout after $message', (tester) async {
        final store = FakePurchases();
        final page = _Page(entitlements: await fakeEntitlements(store))
          ..ready();
        final link = _Link()..failure = failure;
        await page.pump(tester, home: SharedVoicePage(link: link));
        expectNoOffer(tester, store);
        expect(find.textContaining(message), findsOneWidget);
        expect(find.textContaining('private details'), findsNothing);
        expect(page.log, isEmpty);
        expect(await page.voices.list(), isEmpty);
      });
    }

    testWidgets('retry checks the voice before offering English speech', (
      tester,
    ) async {
      final store = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(store));
      final link = _Link()..failure = TimeoutException('network');
      await page.pump(tester, home: SharedVoicePage(link: link));
      expectNoOffer(tester, store);
      expect(find.text('Get English speech'), findsNothing);
      link.failure = null;
      await tester.tap(find.text('Try again'));
      await tester.pumpAndSettle();
      expect(link.downloads, 2);
      expect(find.text('Get English speech'), findsOneWidget);
      expect(page.downloads.plannedSpeech, isEmpty);
      expect(page.downloads.startedSpeech, isEmpty);
      expectNoOffer(tester, store);
    });

    testWidgets('native rejection prevents checkout without a preview', (
      tester,
    ) async {
      final store = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(store))..ready();
      page.engine.loadFailure = const SpeechError(
        kind: SpeechErrorKind.invalidVoice,
        message: 'private details',
      );
      await page.pump(tester, home: SharedVoicePage(link: _Link()));
      await tester.tap(find.text('Install voice'));
      await tester.pumpAndSettle();
      expectNoOffer(tester, store);
      expect(
        find.textContaining('can’t be used with English speech'),
        findsOneWidget,
      );
      expect(find.textContaining('private details'), findsNothing);
      expect(page.said, isEmpty);
      expect(await page.voices.list(), isEmpty);
    });

    testWidgets('a creator blocked after opening is checked before Premium', (
      tester,
    ) async {
      final store = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(store))..ready();
      final link = _Link();
      await page.pump(tester, home: SharedVoicePage(link: link));
      link.failure = const SharingError('You blocked this creator.');
      await tester.tap(find.text('Install voice'));
      await tester.pumpAndSettle();
      expectNoOffer(tester, store);
      expect(find.text('You blocked this creator.'), findsOneWidget);
      expect(page.log, isEmpty);
    });

    testWidgets('leaving during a native load discards it without checkout', (
      tester,
    ) async {
      final store = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(store))..ready();
      final link = _Link()..loading = Completer<void>();
      await page.pump(tester, home: SharedVoicePage(link: link));
      await tester.tap(find.text('Install voice'));
      await tester.pump();
      expect(link.loaded, isNotNull);
      await tester.pumpWidget(const SizedBox.shrink());
      link.loading!.complete();
      await tester.pumpAndSettle();
      expect(link.loaded!.disposed, isTrue);
      expect(store.offers, 0);
      expect(await page.voices.list(), isEmpty);
    });

    testWidgets('removing English speech during checkout stops installation', (
      tester,
    ) async {
      final store = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(store))..ready();
      final link = _Link();
      await page.pump(tester, home: SharedVoicePage(link: link));
      await tester.tap(find.text('Install voice'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsOneWidget);
      page.region(RegionState.deleting);
      store.update(const PremiumInfo(active: true));
      await tester.pumpAndSettle();
      expect(find.byType(AppSwitch), findsNothing);
      expect(find.text('Removing speech data…'), findsOneWidget);
      expect(link.loaded!.disposed, isTrue);
      expect(await page.voices.list(), isEmpty);
    });

    testWidgets(
      'a trip starting during the last block check stops installation',
      (tester) async {
        final trip = fakeNavigationController();
        final page = _Page(entitlements: await activeEntitlements())..ready();
        final link = _Link();
        await page.pump(
          tester,
          navigation: trip,
          home: SharedVoicePage(link: link),
        );
        await tester.tap(find.text('Install voice'));
        await tester.pumpAndSettle();
        await tester.enterText(find.byType(EditableText), 'Alex');
        await tester.pumpAndSettle();
        link.pending = Completer<void>();
        await tester.tap(find.text('Install'));
        await tester.pump();
        trip.start(
          route: fakeRoute([
            [1.52, 42.50],
            [1.53, 42.51],
          ]),
          mode: TravelMode.driving,
          wheelchair: false,
        );
        link.pending!.complete();
        await tester.pumpAndSettle();
        expect(find.text('Try this voice after your trip.'), findsOneWidget);
        expect(await page.voices.list(), isEmpty);
        expect(await page.choice, isNull);
        expect(link.loaded!.disposed, isTrue);
        unawaited(trip.end());
        await tester.pumpAndSettle();
      },
    );

    testWidgets(
      'reporting is available before purchase or downloading speech',
      (tester) async {
        final page = _Page(entitlements: await fakeEntitlements());
        await page.pump(tester, home: SharedVoicePage(link: _Link()));
        await tester.ensureVisible(find.text('Report voice'));
        await tester.tap(find.text('Report voice'));
        await tester.pumpAndSettle();
        expect(find.textContaining('moderators can hear it'), findsOneWidget);
        expect(find.text('Send report and key'), findsOneWidget);
        await tester.enterText(find.byType(TextField), 'This is my voice.');
        String? opened;
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          const MethodChannel('plugins.flutter.io/url_launcher'),
          (call) async {
            opened = call.arguments['url'] as String;
            return true;
          },
        );
        final policy = find.text('How we handle reports');
        await tester.ensureVisible(policy);
        await tester.tap(policy);
        await tester.pumpAndSettle();
        expect(opened, 'https://cardinalcarto.com/privacy.html#voice-reports');
        expect(find.text('This is my voice.'), findsOneWidget);
        await tester.ensureVisible(find.text('Cancel'));
        await tester.tap(find.text('Cancel'));
        await tester.pumpAndSettle();
        expect(find.text('Report voice'), findsOneWidget);
        expect(page.said, isEmpty);
      },
    );

    testWidgets(
      'playing a sample leaves no entry until installation is confirmed',
      (tester) async {
        final page = _Page(entitlements: await activeEntitlements())..ready();
        final link = _Link();
        await page.pump(tester, home: SharedVoicePage(link: link));
        expect(link.downloaded, isTrue);
        expect(find.textContaining('Ride with \u2068a friend'), findsOneWidget);
        expect(find.textContaining('Cardinal Maps Premium'), findsNothing);
        await tester.tap(find.text('Play preview'));
        await tester.pumpAndSettle();
        expect(page.said.single, startsWith('pocket shared: '));
        final first = page.said.single;
        expect(
          find.text('“${first.substring('pocket shared: '.length)}”'),
          findsOneWidget,
        );
        await tester.tap(find.text('Play another'));
        await tester.pumpAndSettle();
        expect(page.said.last, isNot(first));
        expect(await page.voices.list(), isEmpty);
        await tester.tap(find.text('Install voice'));
        await tester.pumpAndSettle();
        expect(
          tester.widget<TextField>(find.byType(TextField)).controller!.text,
          '',
        );
        expect(tester.widget<AppSwitch>(find.byType(AppSwitch)).value, isTrue);
        await tester.enterText(find.byType(EditableText), 'Alex');
        await tester.pumpAndSettle();
        await tester.tap(find.text('Install'));
        await tester.pumpAndSettle();
        final saved = (await page.voices.list()).single;
        expect(saved.name, 'Alex');
        expect(
          find.textContaining('is selected for English guidance'),
          findsOneWidget,
        );
        expect(await page.choice, userVoice(saved.id));
        expect(link.downloads, 1);
        expect(link.loaded!.disposed, isTrue);
      },
    );

    for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
      testWidgets('install without changing navigation on $platform', (
        tester,
      ) async {
        final page = _Page(entitlements: await activeEntitlements())..ready();
        await page.settings.set(navigationVoice, systemVoice);
        await page.pump(
          tester,
          platform: platform,
          home: SharedVoicePage(link: _Link()),
        );
        await tester.tap(find.text('Install voice'));
        await tester.pumpAndSettle();
        expect(find.text('Use for English guidance'), findsOneWidget);
        await tester.tap(find.byType(AppSwitch));
        await tester.pumpAndSettle();
        expect(tester.widget<AppSwitch>(find.byType(AppSwitch)).value, isFalse);
        await tester.enterText(find.byType(EditableText), 'Alex');
        await tester.pumpAndSettle();
        await tester.tap(find.text('Install'));
        await tester.pumpAndSettle();
        expect((await page.voices.list()).single.name, 'Alex');
        expect(find.textContaining('is in My voices'), findsOneWidget);
        expect(await page.choice, systemVoice);
      });

      testWidgets('buy and install without previewing on $platform', (
        tester,
      ) async {
        final store = FakePurchases(
          store: platform == TargetPlatform.iOS
              ? PremiumStore.appStore
              : PremiumStore.googlePlay,
        );
        final page = _Page(entitlements: await fakeEntitlements(store))
          ..ready();
        final link = _Link();
        await page.pump(
          tester,
          platform: platform,
          home: SharedVoicePage(link: link),
        );
        await tester.tap(find.text('Install voice'));
        await tester.pumpAndSettle();
        expect(link.loaded!.disposed, isFalse);
        expect(store.purchases, isEmpty);
        expect(find.byType(AppSwitch), findsNothing);
        await tester.tap(find.text('Start free trial'));
        await tester.pump();
        store.purchaseSucceeds();
        await tester.pumpAndSettle();
        expect(await page.voices.list(), isEmpty);
        expect(tester.widget<AppSwitch>(find.byType(AppSwitch)).value, isTrue);
        await tester.enterText(find.byType(EditableText), 'Alex');
        await tester.pumpAndSettle();
        await tester.tap(find.text('Install'));
        await tester.pumpAndSettle();
        final saved = (await page.voices.list()).single;
        expect(saved.name, 'Alex');
        expect(await page.choice, userVoice(saved.id));
        expect(link.downloads, 1);
        expect(link.loaded!.disposed, isTrue);
        expect(page.said, isEmpty);
        expect(store.purchases, [fakeOffer]);
      });
    }

    testWidgets('a selection failure leaves one installed copy', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester, home: SharedVoicePage(link: _Link()));
      page.settings.beforeWrite = (key) {
        if (key == navigationVoice.key) throw StateError('write failed');
        return null;
      };
      await tester.tap(find.text('Install voice'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(EditableText), 'Alex');
      await tester.pumpAndSettle();
      await tester.tap(find.text('Install'));
      await tester.pumpAndSettle();
      expect((await page.voices.list()).single.name, 'Alex');
      expect(find.textContaining('Couldn’t switch voices'), findsOneWidget);
      expect(find.text('Install voice'), findsNothing);
      expect(await page.choice, isNull);
    });

    testWidgets('free preview precedes the Premium install gate', (
      tester,
    ) async {
      final page = _Page(entitlements: await fakeEntitlements())..ready();
      final link = _Link();
      await page.pump(tester, home: SharedVoicePage(link: link));
      expect(find.textContaining('Cardinal Maps Premium'), findsOneWidget);
      await tester.tap(find.text('Play preview'));
      await tester.pumpAndSettle();
      expect(page.said.single, startsWith('pocket shared: '));
      await tester.tap(find.text('Install voice'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsOneWidget);
      await tester.tapAt(const Offset(10, 10));
      await tester.pumpAndSettle();
      expect(link.loaded!.disposed, isTrue);
      expect(link.downloads, 1);
      expect(await page.voices.list(), isEmpty);
      expect(await page.choice, isNull);
    });

    testWidgets('offline mode waits for online access, then reuses the voice', (
      tester,
    ) async {
      final store = FakePurchases();
      final page = _Page(entitlements: await fakeEntitlements(store))..ready();
      final link = _Link();
      final mode = OfflineMode.fixed(true);
      await page.pump(
        tester,
        home: SharedVoicePage(link: link),
        offline: mode,
      );
      expect(find.textContaining('Turn off offline mode'), findsOneWidget);
      expect(link.downloads, 0);
      expectNoOffer(tester, store);
      await mode.set(false);
      await tester.pumpAndSettle();
      expect(link.downloads, 1);
      await mode.set(true);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Play preview'));
      await tester.pumpAndSettle();
      expect(page.said.single, startsWith('pocket shared: '));
      expect(link.downloads, 1);
    });

    testWidgets('a received voice follows speech availability and retries', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements());
      final link = _Link();
      await page.pump(tester, home: SharedVoicePage(link: link));
      expect(link.downloads, 1);
      expect(find.text('Get English speech'), findsOneWidget);
      page.region(RegionState.downloading, bytesDone: 1024);
      await tester.pump();
      await tester.pump();
      expect(find.textContaining('Downloading speech'), findsOneWidget);
      page.region(RegionState.failed);
      await tester.pumpAndSettle();
      expect(find.text('Retry download'), findsOneWidget);
      page.ready();
      await tester.pumpAndSettle();
      expect(find.text('Play preview'), findsOneWidget);
      expect(find.text('Install voice'), findsOneWidget);
      expect(link.downloads, 1);
    });
  });

  group('sharing and renaming a voice of mine', () {
    Finder shareButton(String name) =>
        find.descendant(of: _row(name), matching: find.byTooltip('Share'));

    Future<void> openMenu(WidgetTester tester, String name) async {
      await tester.tap(
        find.descendant(
          of: _row(name),
          matching: find.byTooltip('More options'),
        ),
      );
      await tester.pumpAndSettle();
    }

    Future<void> menuRename(WidgetTester tester, String name) async {
      await openMenu(tester, name);
      await tester.tap(find.text('Rename'));
      await tester.pumpAndSettle();
      expect(find.byType(AlertDialog), findsOneWidget);
      expect(find.text('Rename voice'), findsOneWidget);
    }

    TextEditingController field(WidgetTester tester) =>
        tester.widget<TextField>(find.byType(TextField)).controller!;

    bool canSave(WidgetTester tester) =>
        tester
            .widget<TextButton>(find.widgetWithText(TextButton, 'Save'))
            .onPressed !=
        null;

    /// Where the voices' rows and what's below them are.
    List<Rect> places(WidgetTester tester, List<String> voices) => [
      for (final label in voices) tester.getRect(_row(label)),
      tester.getRect(_row('Clone a voice')),
      tester.getRect(find.text('Speed')),
      tester.getRect(_row('System voice')),
    ];

    for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
      testWidgets(
        'a narrow $platform row keeps room for the voice name at large text sizes',
        (tester) async {
          const name = 'A voice with a long name';
          final page = _Page(
            entitlements: await fakeEntitlements(),
            voices: {'me': name},
          )..ready();
          await page.pump(tester, platform: platform);
          tester.view.physicalSize = const Size(320, 640) * 2;
          tester.platformDispatcher.textScaleFactorTestValue = 2;
          addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
          await tester.pumpAndSettle();
          expect(tester.getSize(find.text(name)).width, greaterThan(60));
          expect(
            find.descendant(of: _row(name), matching: find.text('Premium')),
            findsNothing,
          );
          expect(find.bySemanticsLabel(RegExp('Premium')), findsWidgets);
        },
      );
    }

    testWidgets('Share sits beside More at the end of each Android row', (
      tester,
    ) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum', 'dad': 'Dad'},
      )..ready();
      await page.settings.set(navigationVoice, userVoice('me'));
      await page.pump(tester, platform: TargetPlatform.android);
      for (final name in ['Mum', 'Dad']) {
        final row = _row(name);
        Rect button(IconData icon) => tester.getRect(
          find.descendant(
            of: row,
            matching: find.widgetWithIcon(IconButton, icon),
          ),
        );
        final share = button(Icons.share);
        final more = button(Icons.more_vert);
        expect(share.right, more.left);
        expect(more.right, tester.getRect(row).right);
        expect(share.width, greaterThanOrEqualTo(48));
        expect(more.width, greaterThanOrEqualTo(48));
      }
      await tester.tap(shareButton('Dad'));
      await tester.pumpAndSettle();
      expect(find.textContaining('“\u2068Dad\u2069”'), findsOneWidget);
      expect(_tickedOf(_all), ['Mum']);
      expect(page.said, isEmpty);
    });

    testWidgets('iOS Share and More are visible without swiping', (
      tester,
    ) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester, platform: TargetPlatform.iOS);
      final row = _row('Mum');
      Finder button(IconData icon) => find.descendant(
        of: row,
        matching: find.widgetWithIcon(CupertinoButton, icon),
      );
      final share = button(CupertinoIcons.share);
      final more = button(CupertinoIcons.ellipsis_circle);
      expect(tester.getRect(share).right, tester.getRect(more).left);
      expect(tester.getRect(more).right, tester.getRect(row).right);
      expect(tester.getSize(share).width, greaterThanOrEqualTo(44));
      expect(tester.getSize(more).width, greaterThanOrEqualTo(44));
      await tester.tap(share);
      await tester.pumpAndSettle();
      expect(find.text('Share this voice?'), findsOneWidget);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();

      for (final label in ['Cancel', 'Rename', 'Delete']) {
        await tester.tap(more);
        await tester.pumpAndSettle();
        expect(find.byType(CupertinoActionSheet), findsOneWidget);
        expect(find.text('Share'), findsNothing);
        expect(
          tester
              .widget<CupertinoActionSheetAction>(
                find.widgetWithText(CupertinoActionSheetAction, 'Delete'),
              )
              .isDestructiveAction,
          isTrue,
        );
        await tester.tap(find.text(label));
        await tester.pumpAndSettle();
        expect(find.byType(CupertinoActionSheet), findsNothing);
        if (label == 'Cancel') continue;
        expect(
          find.text(label == 'Rename' ? 'Rename Voice' : 'Delete “Mum”?'),
          findsOneWidget,
        );
        await tester.tap(find.text('Cancel'));
        await tester.pumpAndSettle();
      }
      expect(page.voices.deleted, isEmpty);
      expect(page.said, isEmpty);
    });

    testWidgets(
      'on Android, swipe for Rename and Delete without selecting the voice',
      (tester) async {
        final page = _Page(
          entitlements: await activeEntitlements(),
          voices: {'me': 'Mum'},
        )..ready();
        await page.pump(tester, platform: TargetPlatform.android);
        for (final label in ['Rename', 'Delete']) {
          await tester.drag(find.text('Mum'), const Offset(-120, 0));
          await tester.pumpAndSettle();
          expect(find.text('Rename'), findsOneWidget);
          expect(find.text('Delete'), findsOneWidget);
          await tester.tap(find.text(label));
          await tester.pumpAndSettle();
          expect(
            find.text(label == 'Rename' ? 'Rename voice' : 'Delete “Mum”?'),
            findsOneWidget,
          );
          await tester.tap(find.text('Cancel'));
          await tester.pumpAndSettle();
        }
        expect(page.voices.deleted, isEmpty);
        expect(page.said, isEmpty);
      },
    );

    testWidgets('sharing explains encryption and access before upload', (
      tester,
    ) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      await tester.tap(shareButton('Mum'));
      await tester.pumpAndSettle();
      expect(find.textContaining('speaker’s permission'), findsOneWidget);
      expect(find.textContaining('I agree not to impersonate'), findsOneWidget);
      expect(
        find.textContaining('uploads it, even if you cancel'),
        findsOneWidget,
      );
      expect(find.textContaining('other software'), findsOneWidget);
      expect(find.textContaining('hear what the speaker said'), findsOneWidget);
      expect(find.textContaining('Saved copies still work'), findsOneWidget);
      expect(
        find.textContaining('Reporting sends Cardinal the key'),
        findsOneWidget,
      );
      expect(
        find.textContaining('moderators can hear the voice'),
        findsOneWidget,
      );
      expect(find.textContaining('key is in the link'), findsOneWidget);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(find.text('Create link'), findsNothing);
    });

    for (final (platform, size, scale) in [
      (TargetPlatform.android, const Size(667, 375), 1.0),
      (TargetPlatform.android, const Size(320, 568), 2.0),
      (TargetPlatform.iOS, const Size(568, 320), 53 / 17),
      (TargetPlatform.iOS, const Size(320, 568), 53 / 17),
    ]) {
      testWidgets('share notice scrolls at $platform $size and scale $scale', (
        tester,
      ) async {
        final name = 'W' * maxVoiceNameLength;
        final page = _Page(
          entitlements: await activeEntitlements(),
          voices: {'me': name},
        )..ready();
        await page.pump(tester, platform: platform);
        tester.view.physicalSize = size * 2;
        tester.platformDispatcher.textScaleFactorTestValue = scale;
        addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
        await tester.pumpAndSettle();
        final share = platform == TargetPlatform.iOS
            ? find.widgetWithIcon(CupertinoButton, CupertinoIcons.share)
            : shareButton(name);
        await tester.ensureVisible(share);
        await tester.tap(share);
        await tester.pumpAndSettle();

        final message = find.textContaining('other software');
        final text = tester.renderObject<RenderParagraph>(message);
        expect(text.text.toPlainText(), contains(name));
        expect(text.didExceedMaxLines, isFalse);
        final scroll = Scrollable.of(tester.element(message));
        final viewport = tester.getRect(find.byWidget(scroll.widget));
        expect(viewport.height, greaterThan(0));
        expect(scroll.position.pixels, 0);
        await tester.dragFrom(viewport.center, const Offset(0, -120));
        await tester.pumpAndSettle();
        expect(scroll.position.pixels, greaterThan(0));
        scroll.position.jumpTo(scroll.position.maxScrollExtent);
        await tester.pumpAndSettle();
        expect(
          tester.getBottomRight(message).dy,
          lessThanOrEqualTo(viewport.bottom + .1),
        );
        for (final action in ['Create link', 'Cancel']) {
          final button = find.text(action);
          await tester.ensureVisible(button);
          await tester.pumpAndSettle();
          expect(button.hitTestable(), findsOneWidget);
        }
        await tester.tap(find.text('Cancel'));
        await tester.pumpAndSettle();
        expect(find.text('Create link'), findsNothing);
      });
    }

    testWidgets('sharing explains when the voice name will be omitted', (
      tester,
    ) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Official Support'},
      )..ready();
      await page.pump(tester);
      await tester.tap(shareButton('Official Support'));
      await tester.pumpAndSettle();
      expect(
        find.textContaining('leaves out this voice’s name'),
        findsOneWidget,
      );
      expect(
        find.textContaining('Anyone with the link can listen'),
        findsOneWidget,
      );
      expect(find.textContaining('expires after 7 days'), findsOneWidget);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
    });

    testWidgets('its menu has Rename above Delete', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      await openMenu(tester, 'Mum');
      expect(find.text('Share'), findsNothing);
      expect(
        tester.getTopLeft(find.text('Rename')).dy,
        lessThan(tester.getTopLeft(find.text('Delete')).dy),
      );
    });

    testWidgets('Rename asks with the name selected; Save renames it at once '
        'in its row, which keeps its place, still ticked, and nothing is '
        'said', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum', 'dad': 'Dad'},
      )..ready();
      await page.settings.set(navigationVoice, userVoice('me'));
      await page.pump(tester);
      expect(_tickedOf(_all), ['Mum']);
      final before = places(tester, ['Dad', 'Mum']);

      await menuRename(tester, 'Mum');
      expect(field(tester).text, 'Mum');
      expect(
        field(tester).selection,
        const TextSelection(baseOffset: 0, extentOffset: 3),
      );
      expect(canSave(tester), isFalse);
      // Trimmed, and a name that would sort before Dad's.
      await tester.enterText(find.byType(TextField), '  Aunt  ');
      await tester.pump();
      expect(canSave(tester), isTrue);
      await tester.tap(find.text('Save'));
      await tester.pump();
      expect(find.text('Mum'), findsNothing);
      expect(places(tester, ['Dad', 'Aunt']), before);
      await tester.pumpAndSettle();
      expect(find.byType(AlertDialog), findsNothing);
      expect(places(tester, ['Dad', 'Aunt']), before);
      expect(await page.voices.list(), [
        const UserVoice(id: 'me', name: 'Aunt'),
        const UserVoice(id: 'dad', name: 'Dad'),
      ]);
      expect(await page.choice, userVoice('me'));
      expect(_tickedOf([..._all, 'Aunt']), ['Aunt']);
      expect(page.said, isEmpty);
      expect(page.player.log, isEmpty);
    });

    testWidgets('Save is disabled while the name, trimmed, is blank or '
        "unchanged; it's cut at $maxVoiceNameLength characters; another "
        "voice's name is allowed", (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum', 'dad': 'Dad'},
      )..ready();
      await page.pump(tester);
      await menuRename(tester, 'Mum');
      for (final blank in ['', '   ', '  Mum ']) {
        await tester.enterText(find.byType(TextField), blank);
        await tester.pump();
        expect(canSave(tester), isFalse, reason: '"$blank"');
      }
      await tester.enterText(find.byType(TextField), 'x' * 50);
      await tester.pump();
      expect(field(tester).text, 'x' * maxVoiceNameLength);
      expect(canSave(tester), isTrue);
      await tester.enterText(find.byType(TextField), 'Dad');
      await tester.pump();
      expect(canSave(tester), isTrue);
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(await page.voices.list(), [
        const UserVoice(id: 'dad', name: 'Dad'),
        const UserVoice(id: 'me', name: 'Dad'),
      ]);
    });

    Future<void> renameMum(
      WidgetTester tester,
      _Page page,
      Completer<void> save,
    ) async {
      await page.pump(tester);
      page.voices.beforeRename = save.future;
      await menuRename(tester, 'Mum');
      await tester.enterText(find.byType(TextField), 'Aunt');
      await tester.pump();
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(find.text('Aunt'), findsOneWidget);
      expect((await page.voices.list()).single.name, 'Mum');
    }

    testWidgets('a failed rename restores the saved name and warns', (
      tester,
    ) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      final first = Completer<void>();
      await renameMum(tester, page, first);
      first.completeError(StateError('full'));
      await tester.pumpAndSettle();
      expect(find.text('Mum'), findsOneWidget);
      expect(find.text('Aunt'), findsNothing);
      expect(find.text("Couldn't rename voice"), findsOneWidget);
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
    });

    testWidgets('a newer rename survives an earlier failure', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      final first = Completer<void>();
      await renameMum(tester, page, first);
      page.voices.beforeRename = null;
      await menuRename(tester, 'Aunt');
      await tester.enterText(find.byType(TextField), 'Nan');
      await tester.pump();
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(find.text('Nan'), findsOneWidget);
      expect((await page.voices.list()).single.name, 'Mum');
      first.completeError(StateError('full'));
      await tester.pumpAndSettle();
      expect(find.text('Nan'), findsOneWidget);
      expect((await page.voices.list()).single.name, 'Nan');
      expect(find.text("Couldn't rename voice"), findsNothing);
    });

    testWidgets('Cancel renames nothing', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      await menuRename(tester, 'Mum');
      await tester.enterText(find.byType(TextField), 'Aunt');
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(find.text('Mum'), findsOneWidget);
      expect(await page.voices.list(), [
        const UserVoice(id: 'me', name: 'Mum'),
      ]);
    });

    testWidgets('without premium too: it is your data', (tester) async {
      final page = _Page(
        entitlements: await fakeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      await menuRename(tester, 'Mum');
      expect(find.byType(PaywallSheet), findsNothing);
      await tester.enterText(find.byType(TextField), 'Aunt');
      await tester.pump();
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(find.byType(PaywallSheet), findsNothing);
      expect(find.text('Aunt'), findsOneWidget);
      expect(await page.voices.list(), [
        const UserVoice(id: 'me', name: 'Aunt'),
      ]);
    });

    testWidgets("on iOS, swiped left, Rename in grey beside Delete; iOS's "
        'dialog, the name selected; Save renames it in its place', (
      tester,
    ) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum', 'dad': 'Dad'},
      )..ready();
      await page.pump(tester, platform: TargetPlatform.iOS);
      final before = places(tester, ['Dad', 'Mum']);
      await tester.drag(find.text('Mum'), const Offset(-120, 0));
      await tester.pumpAndSettle();
      expect(
        tester.getCenter(find.text('Rename')).dx,
        lessThan(tester.getCenter(find.text('Delete')).dx),
      );
      CustomSlidableAction action(String label) =>
          tester.widget<CustomSlidableAction>(
            find.ancestor(
              of: find.text(label),
              matching: find.byType(CustomSlidableAction),
            ),
          );
      expect(action('Share').backgroundColor, CupertinoColors.systemBlue);
      expect(action('Rename').backgroundColor, CupertinoColors.systemGrey);
      expect(action('Delete').backgroundColor, CupertinoColors.systemRed);

      await tester.tap(find.text('Rename'));
      await tester.pumpAndSettle();
      expect(find.byType(CupertinoAlertDialog), findsOneWidget);
      expect(find.text('Rename Voice'), findsOneWidget);
      final controller = tester
          .widget<CupertinoTextField>(find.byType(CupertinoTextField))
          .controller!;
      expect(controller.text, 'Mum');
      expect(
        controller.selection,
        const TextSelection(baseOffset: 0, extentOffset: 3),
      );
      bool canSave() =>
          tester
              .widget<CupertinoDialogAction>(
                find.widgetWithText(CupertinoDialogAction, 'Save'),
              )
              .onPressed !=
          null;
      expect(canSave(), isFalse);
      await tester.enterText(find.byType(CupertinoTextField), 'Aunt');
      await tester.pump();
      expect(canSave(), isTrue);
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(find.byType(CupertinoAlertDialog), findsNothing);
      expect(places(tester, ['Dad', 'Aunt']), before);
      expect(await page.voices.list(), [
        const UserVoice(id: 'me', name: 'Aunt'),
        const UserVoice(id: 'dad', name: 'Dad'),
      ]);
      expect(page.said, isEmpty);
    });
  });

  group('speed and pitch', () {
    final speed = find.byType(Slider).first;
    final pitch = find.byType(Slider).last;

    /// [speed] as the page writes it.
    String x(double speed) => '${speed.toStringAsFixed(1)}×';

    /// The stop of the Speed slider at [value]: from [minVoiceSpeed], in tenths.
    int speedStop(double value) => ((value - minVoiceSpeed) * 10).round();

    /// The stop of the Pitch slider at [value]: from [minVoicePitch], in semitones.
    int pitchStop(double value) => (value - minVoicePitch).round();

    /// The speed [tenths] tenths from [value], as the slider's stops are written.
    double tenthsFrom(double value, int tenths) =>
        ((value * 10).round() + tenths) / 10;

    /// [text] where it's shown, not where room is kept for it beside a slider.
    Finder shown(String text) => find.byElementPredicate(
      (e) =>
          e.widget is Text &&
          (e.widget as Text).data == text &&
          e.findAncestorWidgetOfExactType<Visibility>()?.visible != false,
    );

    testWidgets(
      'switching to System voice during a drag discards the unfinished change',
      (tester) async {
        final page = _Page(entitlements: await activeEntitlements())..ready();
        await page.settings.set(navigationVoiceSpeed, 1.3);
        await page.pump(tester);
        final gesture = await tester.startGesture(tester.getCenter(speed));
        await gesture.moveBy(const Offset(1000, 0));
        await tester.pump();
        expect(shown(x(maxVoiceSpeed)), findsOneWidget);
        await tester.tap(find.text('System voice'));
        await tester.pumpAndSettle();
        expect(shown(x(1.3)), findsOneWidget);
        await gesture.up();
        await tester.tap(find.text('Alba'));
        await tester.pumpAndSettle();
        expect(shown(x(1.3)), findsOneWidget);
        expect(await page.settings.get(navigationVoiceSpeed), 1.3);
        expect(page.said.last, _sample('pocket alba', speed: 1.3));
      },
    );

    testWidgets('a failed save restores the last saved speed and warns', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.settings.set(navigationVoiceSpeed, 1.5);
      await page.pump(tester);
      page.settings.beforeWrite = (key) => key == navigationVoiceSpeed.key
          ? Future.error(StateError('full'))
          : null;
      await tester.drag(speed, const Offset(-1000, 0));
      await tester.pumpAndSettle();
      expect(shown('1.5×'), findsOneWidget);
      expect(find.text("Couldn't save voice speed"), findsOneWidget);
      expect(page.said, isEmpty);
      await tester.pump(const Duration(seconds: 4));
      await tester.pumpAndSettle();
      await tester.drag(pitch, const Offset(1000, 0));
      await tester.pumpAndSettle();
      expect(page.said, [_sample('pocket alba', speed: 1.5, pitch: 6.0)]);
    });

    testWidgets('an older failed save leaves a newer pitch alone', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      final first = Completer<void>();
      page.settings.beforeWrite = (key) =>
          key == navigationVoicePitch.key ? first.future : null;
      await tester.drag(pitch, const Offset(-1000, 0));
      await tester.pumpAndSettle();
      page.settings.beforeWrite = null;
      await tester.drag(pitch, const Offset(1000, 0));
      await tester.pumpAndSettle();
      first.completeError(StateError('full'));
      await tester.pumpAndSettle();
      expect(shown('+6'), findsOneWidget);
      expect(await page.settings.get(navigationVoicePitch), 6.0);
      expect(find.text("Couldn't save voice pitch"), findsNothing);
    });

    Future<double> stored(_Page page, Setting<double> setting) =>
        page.settings.get(setting);

    /// Whether each slider can be moved: Speed's, then Pitch's.
    List<bool> enabled(WidgetTester tester) => [
      for (final slider in [speed, pitch])
        tester.widget<Slider>(slider).onChanged != null,
    ];

    /// Where the sliders, their titles and the rows [labels] are.
    List<Rect> places(WidgetTester tester, List<String> labels) => [
      tester.getRect(find.text('Speed')),
      tester.getRect(speed),
      tester.getRect(find.text('Pitch')),
      tester.getRect(pitch),
      for (final label in labels) tester.getRect(_row(label)),
    ];

    testWidgets('always there, between my voices and the system voice, and '
        'disabled at their settings while the system voice speaks: without '
        'the data, downloading, or chosen; enabled in place, nothing moving, '
        'once one of speech synthesis\'s speaks', (tester) async {
      final page = _Page(entitlements: await activeEntitlements());
      await page.pump(tester);
      expect(_tickedOf(_all), ['System voice']);
      expect(find.byType(Slider), findsNWidgets(2));
      final speedTop = tester.getTopLeft(find.text('Speed')).dy;
      expect(
        tester.getBottomLeft(_row('Clone a voice')).dy,
        lessThan(speedTop),
      );
      expect(speedTop, lessThan(tester.getTopLeft(find.text('Pitch')).dy));
      expect(
        tester.getBottomLeft(pitch).dy,
        lessThan(tester.getTopLeft(_row('System voice')).dy),
      );
      expect(enabled(tester), [false, false]);
      expect(shown(x(defaultVoiceSpeed)), findsOneWidget);
      expect(shown('0'), findsOneWidget);
      final before = places(tester, ['System voice', 'Download voices']);

      page.region(RegionState.downloading, bytesDone: 12 * 1000 * 1000);
      await tester.pump();
      expect(enabled(tester), [false, false]);
      expect(places(tester, ['System voice', 'Download voices']), before);

      page.ready();
      await tester.pumpAndSettle();
      expect(_tickedOf(_all), ['Alba']);
      expect(enabled(tester), [true, true]);
      expect(places(tester, ['System voice']), before.sublist(0, 5));
      final ready = places(tester, [
        'System voice',
        'Alba',
        'Bill Boerst',
        'Peter Yearsley',
      ]);

      await tester.tap(find.text('System voice'));
      await tester.pump();
      expect(enabled(tester), [false, false]);
      expect(
        places(tester, [
          'System voice',
          'Alba',
          'Bill Boerst',
          'Peter Yearsley',
        ]),
        ready,
      );
      await tester.pumpAndSettle();
      expect(await page.choice, systemVoice);
      expect(enabled(tester), [false, false]);
    });

    testWidgets('there and disabled for a language the app has no model for', (
      tester,
    ) async {
      tester.platformDispatcher.localeTestValue = const Locale('de');
      addTearDown(tester.platformDispatcher.clearLocaleTestValue);
      final page = _Page(entitlements: await activeEntitlements());
      await page.pump(tester);
      expect(find.text('Built-in voices'), findsNothing);
      expect(find.byType(Slider), findsNWidgets(2));
      expect(enabled(tester), [false, false]);
      expect(
        tester.getBottomLeft(pitch).dy,
        lessThan(tester.getTopLeft(_row('System voice')).dy),
      );
    });

    testWidgets('with a built-in voice speaking, enabled at the default speed '
        'and pitch unset, with a stop for each tenth and semitone', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      expect(_tickedOf(_all), ['Alba']);
      expect(enabled(tester), [true, true]);
      expect(shown(x(defaultVoiceSpeed)), findsOneWidget);
      expect(shown('0'), findsOneWidget);
      expect(tester.widget<Slider>(speed).divisions, speedStop(maxVoiceSpeed));
      expect(tester.widget<Slider>(speed).value, speedStop(defaultVoiceSpeed));
      expect(tester.widget<Slider>(pitch).divisions, pitchStop(maxVoicePitch));
      expect(tester.widget<Slider>(pitch).value, pitchStop(defaultVoicePitch));
    });

    testWidgets('with a voice of mine speaking, at the speed and pitch '
        'stored', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.settings.set(navigationVoice, userVoice('me'));
      await page.settings.set(navigationVoiceSpeed, 1.5);
      await page.settings.set(navigationVoicePitch, -3.0);
      await page.pump(tester);
      expect(_tickedOf(_all), ['Mum']);
      expect(shown('1.5×'), findsOneWidget);
      expect(shown('−3'), findsOneWidget);
      expect(tester.widget<Slider>(speed).value, speedStop(1.5));
      expect(tester.widget<Slider>(pitch).value, pitchStop(-3));
    });

    testWidgets('a speed of 2.0, stored by an earlier build whose top it '
        'was, reads as the top', (tester) async {
      expect(maxVoiceSpeed, lessThan(2.0));
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.settings.set(navigationVoiceSpeed, 2.0);
      expect(await stored(page, navigationVoiceSpeed), maxVoiceSpeed);
      await page.pump(tester);
      expect(shown(x(maxVoiceSpeed)), findsOneWidget);
      expect(tester.widget<Slider>(speed).value, speedStop(maxVoiceSpeed));
      await tester.tap(find.text('Bill Boerst'));
      await tester.pumpAndSettle();
      expect(page.said, [_sample('pocket bill_boerst', speed: maxVoiceSpeed)]);
    });

    testWidgets('dragged, the value shows as it moves and nothing is stored '
        'or said; let go, it is stored, and the voice speaking says the '
        'sample once at it', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      final gesture = await tester.startGesture(tester.getCenter(speed));
      await gesture.moveBy(const Offset(-1000, 0));
      await tester.pump();
      expect(shown(x(minVoiceSpeed)), findsOneWidget);
      await gesture.moveBy(const Offset(2000, 0));
      await tester.pump();
      expect(shown(x(maxVoiceSpeed)), findsOneWidget);
      expect(shown(x(defaultVoiceSpeed)), findsNothing);
      await tester.pump(const Duration(seconds: 1));
      expect(await stored(page, navigationVoiceSpeed), defaultVoiceSpeed);
      expect(page.said, isEmpty);

      await gesture.up();
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoiceSpeed), maxVoiceSpeed);
      expect(shown(x(maxVoiceSpeed)), findsOneWidget);
      expect(page.said, [_sample('pocket alba', speed: maxVoiceSpeed)]);
      // The choice of voice is left as it was.
      expect(await page.choice, isNull);

      await tester.drag(pitch, const Offset(-1000, 0));
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoicePitch), minVoicePitch);
      expect(shown('−6'), findsOneWidget);
      expect(page.said, [
        _sample('pocket alba', speed: maxVoiceSpeed),
        _sample('pocket alba', speed: maxVoiceSpeed, pitch: minVoicePitch),
      ]);
    });

    testWidgets('a tap on the track is stored and says the sample, in the '
        'voice chosen', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.settings.set(navigationVoice, builtinVoice('bill_boerst'));
      await page.pump(tester);
      await tester.tapAt(tester.getCenter(pitch));
      await tester.pumpAndSettle();
      // The middle of the pitch's track is its own.
      expect(await stored(page, navigationVoicePitch), 0.0);
      await tester.tapAt(
        tester.getRect(pitch).centerRight - const Offset(1, 0),
      );
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoicePitch), 6.0);
      expect(shown('+6'), findsOneWidget);
      expect(page.said, [
        _sample('pocket bill_boerst'),
        _sample('pocket bill_boerst', speed: defaultVoiceSpeed, pitch: 6.0),
      ]);
    });

    testWidgets('a second let go cuts off the sample still being said', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      page.engine.stalls = true;
      await tester.drag(speed, const Offset(1000, 0));
      await tester.pumpAndSettle();
      final first = page.engine.utterances.single;
      expect(first.ended, isFalse);

      page.engine.stalls = false;
      await tester.drag(speed, const Offset(-1000, 0));
      await tester.pumpAndSettle();
      expect(first.cancelled, isTrue);
      expect(page.engine.utterances.last.text, isNot(first.text));
      expect(page.player.log, contains('stop'));
      expect(page.said, [
        _sample('pocket alba', speed: maxVoiceSpeed),
        _sample('pocket alba', speed: minVoiceSpeed),
      ]);
    });

    testWidgets('during a trip, let go, the value is stored and nothing is '
        'said', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      final trip = fakeNavigationController()
        ..start(
          route: fakeRoute([
            [1.52, 42.50],
            [1.53, 42.51],
          ]),
          mode: TravelMode.driving,
          wheelchair: false,
        );
      await page.pump(tester, navigation: trip);
      await tester.drag(speed, const Offset(1000, 0));
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoiceSpeed), maxVoiceSpeed);
      expect(page.said, isEmpty);
      expect(page.player.log, isEmpty);
      unawaited(trip.end());
      await tester.pumpAndSettle();
    });

    testWidgets('enabled and disabled in place as voices are tapped: nothing '
        'on the page moves', (tester) async {
      final page = _Page(
        entitlements: await activeEntitlements(),
        voices: {'me': 'Mum'},
      )..ready();
      await page.pump(tester);
      const rows = [
        'Mum',
        'Clone a voice',
        'System voice',
        'Alba',
        'Bill Boerst',
        'Peter Yearsley',
      ];
      expect(enabled(tester), [true, true]);
      final before = places(tester, rows);

      for (final (voice, on) in [
        ('System voice', false),
        ('Mum', true),
        ('System voice', false),
        ('Bill Boerst', true),
      ]) {
        await tester.tap(find.text(voice));
        await tester.pump();
        expect(enabled(tester), [on, on], reason: voice);
        expect(places(tester, rows), before, reason: voice);
        await tester.pumpAndSettle();
        expect(places(tester, rows), before, reason: voice);
      }
    });

    testWidgets('disabled, they ignore drags, taps and a screen reader\'s '
        'steps: nothing is stored or said', (tester) async {
      final handle = tester.ensureSemantics();
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.settings.set(navigationVoice, systemVoice);
      await page.pump(tester);
      expect(enabled(tester), [false, false]);
      final before = places(tester, ['System voice', 'Alba']);

      for (final slider in [speed, pitch]) {
        await tester.drag(slider, const Offset(1000, 0));
        await tester.pumpAndSettle();
        await tester.drag(slider, const Offset(-1000, 0));
        await tester.pumpAndSettle();
        final track = tester.getRect(slider);
        await tester.tapAt(track.centerRight - const Offset(1, 0));
        await tester.pumpAndSettle();
        await tester.tapAt(track.centerLeft + const Offset(1, 0));
        await tester.pumpAndSettle();
      }
      for (final (label, value) in [
        ('Speed', x(defaultVoiceSpeed)),
        ('Pitch', '0'),
      ]) {
        final finder = find.bySemanticsLabel(label);
        expect(
          tester.getSemantics(finder),
          isSemantics(
            label: label,
            isSlider: true,
            hasEnabledState: true,
            isEnabled: false,
            value: value,
            hasIncreaseAction: false,
            hasDecreaseAction: false,
          ),
        );
        // Asked to step anyway, they don't.
        for (final action in [
          SemanticsAction.increase,
          SemanticsAction.decrease,
        ]) {
          final node = tester.getSemantics(finder);
          node.owner!.performAction(node.id, action);
          await tester.pumpAndSettle();
        }
      }

      expect(shown(x(defaultVoiceSpeed)), findsOneWidget);
      expect(shown('0'), findsOneWidget);
      expect(await stored(page, navigationVoiceSpeed), defaultVoiceSpeed);
      expect(await stored(page, navigationVoicePitch), defaultVoicePitch);
      expect(page.said, isEmpty);
      expect(page.player.log, isEmpty);
      expect(places(tester, ['System voice', 'Alba']), before);
      handle.dispose();
    });

    testWidgets('dragging moves nothing but the thumb and the value', (
      tester,
    ) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      final sliders = [tester.getRect(speed), tester.getRect(pitch)];
      final titles = [
        tester.getRect(find.text('Speed')),
        tester.getRect(find.text('Pitch')),
      ];
      final gesture = await tester.startGesture(tester.getCenter(pitch));
      for (final dx in [-1000.0, 30.0, 30.0, 30.0, 2000.0]) {
        await gesture.moveBy(Offset(dx, 0));
        await tester.pump();
        expect([tester.getRect(speed), tester.getRect(pitch)], sliders);
        expect([
          tester.getRect(find.text('Speed')),
          tester.getRect(find.text('Pitch')),
        ], titles);
      }
      await gesture.up();
      await tester.pumpAndSettle();
      expect([tester.getRect(speed), tester.getRect(pitch)], sliders);
    });

    testWidgets('to a screen reader, each is a slider that steps from stop to '
        'stop, stored and said at each', (tester) async {
      final handle = tester.ensureSemantics();
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.settings.set(navigationVoiceSpeed, maxVoiceSpeed);
      await page.pump(tester);
      final speedNode = find.bySemanticsLabel('Speed');
      final pitchNode = find.bySemanticsLabel('Pitch');
      final belowTop = tenthsFrom(maxVoiceSpeed, -1);
      expect(
        tester.getSemantics(speedNode),
        isSemantics(
          label: 'Speed',
          isSlider: true,
          hasEnabledState: true,
          isEnabled: true,
          value: x(maxVoiceSpeed),
          decreasedValue: x(belowTop),
          hasIncreaseAction: false,
          hasDecreaseAction: true,
        ),
      );
      expect(
        tester.getSemantics(pitchNode),
        isSemantics(
          label: 'Pitch',
          isSlider: true,
          hasEnabledState: true,
          isEnabled: true,
          value: '0',
          increasedValue: '+1',
          decreasedValue: '−1',
          hasIncreaseAction: true,
          hasDecreaseAction: true,
        ),
      );

      void act(Finder finder, SemanticsAction action) {
        final node = tester.getSemantics(finder);
        node.owner!.performAction(node.id, action);
      }

      act(speedNode, SemanticsAction.decrease);
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoiceSpeed), belowTop);
      expect(tester.getSemantics(speedNode).value, x(belowTop));
      act(pitchNode, SemanticsAction.decrease);
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoicePitch), -1.0);
      act(pitchNode, SemanticsAction.increase);
      await tester.pumpAndSettle();
      act(pitchNode, SemanticsAction.increase);
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoicePitch), 1.0);
      expect(tester.getSemantics(pitchNode).value, '+1');
      expect(page.said, [
        _sample('pocket alba', speed: belowTop),
        _sample('pocket alba', speed: belowTop, pitch: -1.0),
        _sample('pocket alba', speed: belowTop),
        _sample('pocket alba', speed: belowTop, pitch: 1.0),
      ]);
      handle.dispose();
    });

    testWidgets('from the keyboard, an arrow steps it, stored and said at '
        'each', (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester);
      // The slider's own focus, as Tab would give it.
      tester
          .widget<Focus>(
            find.descendant(
              of: speed,
              matching: find.byWidgetPredicate(
                (w) => w is Focus && w.focusNode != null,
              ),
            ),
          )
          .focusNode!
          .requestFocus();
      await tester.pump();
      final faster = tenthsFrom(defaultVoiceSpeed, 1);
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoiceSpeed), faster);
      expect(shown(x(faster)), findsOneWidget);
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoiceSpeed), defaultVoiceSpeed);
      expect(page.said, [
        _sample('pocket alba', speed: faster),
        _sample('pocket alba'),
      ]);
    });

    testWidgets('on iOS, Cupertino sliders, disabled without the data and '
        'enabled in place once it is there', (tester) async {
      final page = _Page(entitlements: await activeEntitlements());
      await page.pump(tester, platform: TargetPlatform.iOS);
      final sliders = find.byType(CupertinoSlider);
      expect(sliders, findsNWidgets(2));
      List<bool> on() => [
        for (final slider in tester.widgetList<CupertinoSlider>(sliders))
          slider.onChanged != null,
      ];
      expect(on(), [false, false]);
      List<Rect> rects() => [
        tester.getRect(sliders.first),
        tester.getRect(sliders.last),
        tester.getRect(_row('System voice')),
      ];
      final before = rects();

      page.ready();
      await tester.pumpAndSettle();
      expect(on(), [true, true]);
      expect(rects(), before);
    });

    testWidgets(
      'on iOS, losing speech data mid-drag discards the pitch preview',
      (tester) async {
        final page = _Page(entitlements: await activeEntitlements())..ready();
        await page.pump(tester, platform: TargetPlatform.iOS);
        final slider = find.byType(CupertinoSlider).last;
        final gesture = await tester.startGesture(tester.getCenter(slider));
        await gesture.moveBy(const Offset(20, 0));
        await tester.pump();
        await gesture.moveBy(const Offset(1000, 0));
        await tester.pump();
        expect(shown('+6'), findsOneWidget);
        page.region(RegionState.downloading);
        await tester.pump();
        expect(tester.widget<CupertinoSlider>(slider).onChanged, isNull);
        expect(shown('0'), findsOneWidget);
        page.ready();
        await tester.pumpAndSettle();
        await gesture.up();
        await tester.pumpAndSettle();
        expect(tester.widget<CupertinoSlider>(slider).onChanged, isNotNull);
        expect(shown('0'), findsOneWidget);
        expect(await stored(page, navigationVoicePitch), defaultVoicePitch);
        expect(page.said, isEmpty);
      },
    );

    testWidgets('on iOS, Cupertino sliders: the thumb dragged is stored as '
        "it's let go, and says the sample", (tester) async {
      final page = _Page(entitlements: await activeEntitlements())..ready();
      await page.pump(tester, platform: TargetPlatform.iOS);
      expect(find.byType(Slider), findsNothing);
      final sliders = find.byType(CupertinoSlider);
      expect(sliders, findsNWidgets(2));
      final at = speedStop(defaultVoiceSpeed);
      expect(tester.widget<CupertinoSlider>(sliders.first).value, at);
      // The thumb is 14 in radius, 8 in from each end of the slider, and at the
      // default speed's stop of them.
      final rect = tester.getRect(sliders.first);
      final thumb = Offset(
        rect.left + 22 + (rect.width - 44) * at / speedStop(maxVoiceSpeed),
        rect.center.dy,
      );
      final gesture = await tester.startGesture(thumb);
      // Past the slop first: the drag starts there, and moves from then on.
      await gesture.moveBy(const Offset(20, 0));
      await tester.pump();
      await gesture.moveBy(const Offset(1000, 0));
      await tester.pump();
      expect(shown(x(maxVoiceSpeed)), findsOneWidget);
      expect(await stored(page, navigationVoiceSpeed), defaultVoiceSpeed);
      await gesture.up();
      await tester.pumpAndSettle();
      expect(await stored(page, navigationVoiceSpeed), maxVoiceSpeed);
      expect(page.said, [_sample('pocket alba', speed: maxVoiceSpeed)]);
    });
  });
}
