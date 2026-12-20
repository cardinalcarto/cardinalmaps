import 'dart:async';
import 'dart:ui' show SemanticsAction;

import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/place/facts_page.dart';
import 'package:cardinal/place/link_opener.dart';
import 'package:cardinal/place/place_about.dart';
import 'package:cardinal/place/place_glance.dart';
import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/place/wiki_facts.dart';
import 'package:cardinal/place/wikimedia.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/adaptive.dart';
import 'package:cardinal/units.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import 'samples.dart' as samples;

/// Wikimedia as a test has it: each lookup waits for [answer], labels for [labels].
class _FakeWikimedia implements Wikimedia {
  /// What [cached] answers.
  WikiAbout? known;

  final answer = Completer<WikiAbout>();
  final labelAnswer = Completer<Map<String, String>>();

  final asked = <WikiQuery>[];
  final labelsAsked = <(Set<String>, List<String>)>[];

  @override
  WikiAbout? cached(WikiQuery query) => known;

  @override
  Future<WikiAbout> about(WikiQuery query) {
    asked.add(query);
    return answer.future;
  }

  @override
  Future<Map<String, String>> labels(Set<String> ids, List<String> languages) {
    labelsAsked.add((ids, languages));
    return labelAnswer.future;
  }
}

const _samText =
    'The Seattle Art Museum (SAM) is an art museum in downtown Seattle. It also '
    'runs the Seattle Asian Art Museum in Volunteer Park and the Olympic '
    'Sculpture Park on the waterfront.';

final _summary = WikiSummary(
  language: 'en',
  title: 'Seattle Art Museum',
  text: _samText,
  uri: Uri.parse('https://en.wikipedia.org/wiki/Seattle_Art_Museum'),
);

/// Enough facts for a page: three counted properties, items among them.
const _populated = WikiFacts('Q1816301', [
  WikiFact(WikiProperty.established, [WikiTime(1933, precision: 9)]),
  WikiFact(WikiProperty.architect, [
    WikiItem('Q7349386'),
    WikiItem('Q4733016'),
  ]),
  WikiFact(WikiProperty.height, [WikiQuantity(23, WikiUnit.metre)]),
]);

/// Too few: two counted properties and the website.
final _sparse = WikiFacts('Q1816301', [
  const WikiFact(WikiProperty.established, [WikiTime(1933, precision: 9)]),
  const WikiFact(WikiProperty.architect, [WikiItem('Q7349386')]),
  WikiFact(WikiProperty.website, [
    WikiUrl(Uri.parse('https://www.seattleartmuseum.org/')),
  ]),
]);

/// A place with [tags], as the geocoder sends it.
Place _place(Map<String, String> tags) => Place(
  id: 'poi:1',
  kind: 'poi',
  version: 3,
  name: tags['name'],
  center: const LngLat(-122.3381, 47.6073),
  tags: tags,
  osm: const OsmElement(OsmType.node, 1),
);

SheetController _sheet(WidgetTester tester) =>
    SheetScaffold.controllerOf(tester.element(find.byType(PlacePage).last));

/// Opens [place]'s card, online unless [offline], with [wikimedia]. The skeleton holds
/// still, as with reduced motion, so the test can wait for the card to settle.
Future<GoRouter> _open(
  WidgetTester tester,
  Place place,
  _FakeWikimedia wikimedia, {
  bool offline = false,
  Store? store,
  List<Locale> device = const [Locale('en', 'US')],
}) async {
  tester.platformDispatcher.accessibilityFeaturesTestValue =
      const FakeAccessibilityFeatures(disableAnimations: true);
  addTearDown(tester.platformDispatcher.clearAccessibilityFeaturesTestValue);
  tester.platformDispatcher.localesTestValue = device;
  addTearDown(tester.platformDispatcher.clearLocalesTestValue);
  final places = store ?? fakeStore();
  await places.places.put(place);
  return pumpFakeApp(
    tester,
    store: places,
    offlineMode: OfflineMode.fixed(offline),
    wikimedia: wikimedia,
    location: placeLocation(place.id),
  );
}

/// Brings the card's end into view.
Future<void> _toEnd(WidgetTester tester) async {
  _sheet(tester).animateTo(const SheetAnchor.full());
  await tester.pumpAndSettle();
  await tester.ensureVisible(find.text('Fix something'));
  await tester.pumpAndSettle();
}

final _skeleton = find.byKey(const ValueKey('wiki skeleton'));
final _facts = find.text('Facts about this place');

void main() {
  testWidgets('About: a skeleton while the summary comes, then the summary '
      'with its link, after Details', (tester) async {
    final opened = <Uri>[];
    final before = placeLinkOpener;
    placeLinkOpener = (uri) async => opened.add(uri);
    addTearDown(() => placeLinkOpener = before);
    final wikimedia = _FakeWikimedia();
    // With a height, for a Details section.
    await _open(
      tester,
      _place({...samples.seattleArtMuseum, 'height': '23'}),
      wikimedia,
    );
    expect(wikimedia.asked, hasLength(1));
    expect(wikimedia.asked.single.wikidata, 'Q1816301');
    expect(wikimedia.asked.single.article?.title, 'Seattle Art Museum');
    expect(wikimedia.asked.single.languages, ['en']);
    await _toEnd(tester);
    expect(find.text('About'), findsOneWidget);
    expect(_skeleton, findsOneWidget);
    expect(find.textContaining('oading'), findsNothing);
    expect(find.byType(WikiSkeleton), findsOneWidget);
    // Low on the card: after Details, before the footer.
    expect(
      tester.getRect(find.text('About')).top,
      greaterThan(tester.getRect(find.text('Details')).top),
    );
    expect(
      tester.getRect(_skeleton).bottom,
      lessThan(tester.getRect(find.text('Fix something')).top),
    );

    wikimedia.answer.complete(WikiAbout(summary: _summary, facts: _sparse));
    await tester.pumpAndSettle();
    expect(_skeleton, findsNothing);
    expect(find.text(_samText), findsOneWidget);
    // Too few facts for a page.
    expect(_facts, findsNothing);
    await tester.ensureVisible(find.text('Wikipedia'));
    await tester.pumpAndSettle();
    final article = tester.getSemantics(find.bySemanticsLabel('Wikipedia'));
    expect(article.flagsCollection.isLink, isTrue);
    expect(article.getSemanticsData().hasAction(SemanticsAction.tap), isTrue);
    await tester.tap(find.text('Wikipedia'));
    expect(opened, [_summary.uri]);
  });

  testWidgets('the skeleton is about as tall as a four-line summary', (
    tester,
  ) async {
    final wikimedia = _FakeWikimedia();
    await _open(tester, _place(samples.seattleArtMuseum), wikimedia);
    await _toEnd(tester);
    final skeleton = tester.getSize(_skeleton);
    // Four lines: a word a line, each as wide as fits. The test font's letters are
    // as wide as they're high.
    final perLine = skeleton.width ~/ 14;
    wikimedia.answer.complete(
      WikiAbout(
        summary: WikiSummary(
          language: 'en',
          title: 'X',
          text: List.filled(4, 'w' * (perLine - 1)).join(' '),
          uri: Uri.parse('https://en.wikipedia.org/wiki/X'),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final summary = tester
        .getRect(find.byKey(const ValueKey('wikipedia summary')))
        .height;
    final link = tester.getSize(find.text('Wikipedia')).height;
    expect(summary + 6 + link, moreOrLessEquals(skeleton.height, epsilon: 4));
  });

  testWidgets("read in the device's languages, then the tag's, then English", (
    tester,
  ) async {
    final wikimedia = _FakeWikimedia();
    await _open(
      tester,
      _place(samples.seattleArtMuseum),
      wikimedia,
      device: const [Locale('de', 'DE'), Locale('fr', 'FR')],
    );
    expect(wikimedia.asked.single.languages, ['de', 'fr', 'en']);
    wikimedia.answer.complete(const WikiAbout());
    await tester.pumpAndSettle();
  });

  testWidgets('a lookup that fails takes the section away', (tester) async {
    final wikimedia = _FakeWikimedia();
    await _open(tester, _place(samples.seattleArtMuseum), wikimedia);
    expect(_skeleton, findsOneWidget);
    wikimedia.answer.completeError(Exception('offline after all'));
    await tester.pumpAndSettle();
    await _toEnd(tester);
    expect(_skeleton, findsNothing);
    expect(find.text('About'), findsNothing);
    expect(_facts, findsNothing);
  });

  testWidgets('a lookup that finds nothing takes the section away', (
    tester,
  ) async {
    final wikimedia = _FakeWikimedia();
    await _open(tester, _place(samples.seattleArtMuseum), wikimedia);
    wikimedia.answer.complete(const WikiAbout());
    await tester.pumpAndSettle();
    await _toEnd(tester);
    expect(find.text('About'), findsNothing);
  });

  testWidgets('offline: nothing asked, nothing shown', (tester) async {
    final wikimedia = _FakeWikimedia()
      ..known = WikiAbout(summary: _summary, facts: _populated);
    await _open(
      tester,
      _place(samples.seattleArtMuseum),
      wikimedia,
      offline: true,
    );
    await _toEnd(tester);
    expect(wikimedia.asked, isEmpty);
    expect(_skeleton, findsNothing);
    expect(find.text('About'), findsNothing);
    expect(_facts, findsNothing);
  });

  testWidgets('a place with neither tag asks nothing', (tester) async {
    final wikimedia = _FakeWikimedia();
    await _open(tester, _place(samples.wayward), wikimedia);
    await _toEnd(tester);
    expect(wikimedia.asked, isEmpty);
    expect(find.text('About'), findsNothing);
  });

  testWidgets('a place looked up already shows at once, without a skeleton', (
    tester,
  ) async {
    final wikimedia = _FakeWikimedia()..known = WikiAbout(summary: _summary);
    await _open(tester, _place(samples.seattleArtMuseum), wikimedia);
    await _toEnd(tester);
    expect(wikimedia.asked, isEmpty);
    expect(_skeleton, findsNothing);
    expect(find.text(_samText), findsOneWidget);
  });

  testWidgets("the glance doesn't move as the summary arrives", (tester) async {
    final wikimedia = _FakeWikimedia();
    await _open(tester, _place(samples.seattleArtMuseum), wikimedia);
    final glance = [
      find.text('Seattle Art Museum'),
      find.byType(PlaceActionRow),
      find.widgetWithText(AppActionButton, 'Directions'),
    ];
    final sheet = _sheet(tester);
    final before = [for (final f in glance) tester.getRect(f)];
    final extent = sheet.extent;
    wikimedia.answer.complete(WikiAbout(summary: _summary, facts: _populated));
    await tester.pumpAndSettle();
    expect([for (final f in glance) tester.getRect(f)], before);
    expect(sheet.extent, extent);
  });

  testWidgets('Facts: an entry when the entity is populated, opening a page '
      "with the items' labels and the reader's units", (tester) async {
    final store = fakeStore();
    await store.settings.set(unitSystem, UnitSystem.imperial);
    final wikimedia = _FakeWikimedia();
    final router = await _open(
      tester,
      _place(samples.seattleArtMuseum),
      wikimedia,
      store: store,
    );
    await _toEnd(tester);
    // Not while the lookup is under way.
    expect(_facts, findsNothing);
    wikimedia.answer.complete(WikiAbout(summary: _summary, facts: _populated));
    await tester.pumpAndSettle();
    await tester.ensureVisible(_facts);
    await tester.pumpAndSettle();
    // After About.
    expect(
      tester.getRect(_facts).top,
      greaterThan(tester.getRect(find.text(_samText)).bottom),
    );
    expect(wikimedia.labelsAsked, isEmpty);

    await tester.tap(_facts);
    await tester.pumpAndSettle();
    expect(router.state.uri.path, placeFactsLocation('poi:1'));
    expect(find.byType(PlaceFactsPage), findsOneWidget);
    expect(find.text('Seattle Art Museum · From Wikidata'), findsOneWidget);
    // Labels asked for only now, in the reader's languages.
    expect(wikimedia.labelsAsked, hasLength(1));
    expect(wikimedia.labelsAsked.single.$1, {'Q7349386', 'Q4733016'});
    expect(wikimedia.labelsAsked.single.$2, ['en']);
    expect(find.text('Established'), findsOneWidget);
    expect(find.text('1933'), findsOneWidget);
    expect(find.text('Height'), findsOneWidget);
    expect(find.text('75 ft'), findsOneWidget);
    expect(find.text('Architect'), findsOneWidget);
    expect(find.byKey(const ValueKey('fact skeleton')), findsOneWidget);

    wikimedia.labelAnswer.complete({
      'Q7349386': 'Robert Venturi',
      'Q4733016': 'Allied Works',
    });
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('fact skeleton')), findsNothing);
    expect(find.text('Robert Venturi, Allied Works'), findsOneWidget);
    expect(find.text('Open on wikidata.org'), findsOneWidget);

    // Back to the card.
    await tester.tap(find.byTooltip('Back'));
    await tester.pumpAndSettle();
    expect(router.state.uri.path, placeLocation('poi:1'));
  });

  testWidgets('Facts: labels that fail leave the rows that need none', (
    tester,
  ) async {
    final wikimedia = _FakeWikimedia()
      ..known = WikiAbout(summary: _summary, facts: _populated);
    await _open(tester, _place(samples.seattleArtMuseum), wikimedia);
    await _toEnd(tester);
    await tester.ensureVisible(_facts);
    await tester.pumpAndSettle();
    await tester.tap(_facts);
    await tester.pumpAndSettle();
    wikimedia.labelAnswer.completeError(Exception('down'));
    await tester.pumpAndSettle();
    expect(find.text('Architect'), findsNothing);
    expect(find.text('1933'), findsOneWidget);
    expect(find.text('75 ft'), findsOneWidget);
  });

  testWidgets('Facts: a page opened offline asks nothing', (tester) async {
    final wikimedia = _FakeWikimedia()
      ..known = WikiAbout(summary: _summary, facts: _populated);
    final store = fakeStore();
    await store.places.put(_place(samples.seattleArtMuseum));
    tester.platformDispatcher.accessibilityFeaturesTestValue =
        const FakeAccessibilityFeatures(disableAnimations: true);
    addTearDown(tester.platformDispatcher.clearAccessibilityFeaturesTestValue);
    tester.platformDispatcher.localesTestValue = const [Locale('en', 'US')];
    addTearDown(tester.platformDispatcher.clearLocalesTestValue);
    await pumpFakeApp(
      tester,
      store: store,
      offlineMode: OfflineMode.fixed(true),
      wikimedia: wikimedia,
      location: placeFactsLocation('poi:1'),
    );
    expect(wikimedia.asked, isEmpty);
    expect(wikimedia.labelsAsked, isEmpty);
    // What's kept still shows, without the labels it would need.
    expect(find.text('1933'), findsOneWidget);
    expect(find.text('Architect'), findsNothing);
  });
}
