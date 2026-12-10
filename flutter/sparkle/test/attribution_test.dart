import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sparkle/sparkle.dart';

/// A controller without a map, its style's credits set by the test.
class _Credits extends SparkleMapController {
  _Credits(List<String> credits) : attributions = ValueNotifier(credits);

  @override
  final ValueNotifier<List<String>> attributions;
}

const _style =
    '<a href="https://openmaptiles.org/">&copy; OpenMapTiles</a> '
    '<a href="https://www.openstreetmap.org/copyright">&copy; OpenStreetMap '
    'contributors</a>';
final _odot = AttributionSpan(
  'Traffic data courtesy of ODOT',
  link: Uri.parse('https://tripcheck.com/'),
);

void main() {
  test('plain text, with entities', () {
    expect(parseAttribution('  © OpenStreetMap &amp; friends &copy; &#169; '), [
      const AttributionSpan('© OpenStreetMap & friends © ©'),
    ]);
  });

  test("a TileJSON's plain credit is kept as given, separators and all", () {
    const imagery = '© Stadia Maps © CNES, Distribution Airbus DS';
    expect(parseAttribution(imagery), [const AttributionSpan(imagery)]);
  });

  test("Stadia Maps' imagery credit: its link, then the rest as text", () {
    // As Stadia's imagery TileJSON gives it.
    const imagery =
        '<a href="https://stadiamaps.com/attribution/" target="_blank">&copy; Stadia '
        'Maps</a> &copy; CNES, Distribution Airbus DS, &copy; Airbus DS, &copy; '
        'PlanetObserver (Contains Copernicus Data)';
    expect(parseAttribution(imagery), [
      AttributionSpan(
        '© Stadia Maps',
        link: Uri.parse('https://stadiamaps.com/attribution/'),
      ),
      const AttributionSpan(
        ' © CNES, Distribution Airbus DS, © Airbus DS, © PlanetObserver '
        '(Contains Copernicus Data)',
      ),
    ]);
  });

  test('links among text', () {
    expect(
      parseAttribution(
        '<a href="https://openmaptiles.org/">&copy; OpenMapTiles</a> '
        "<A HREF='https://www.openstreetmap.org/copyright' target=_blank>"
        '&copy; OpenStreetMap contributors</A>',
      ),
      [
        AttributionSpan(
          '© OpenMapTiles',
          link: Uri.parse('https://openmaptiles.org/'),
        ),
        const AttributionSpan(' '),
        AttributionSpan(
          '© OpenStreetMap contributors',
          link: Uri.parse('https://www.openstreetmap.org/copyright'),
        ),
      ],
    );
  });

  test('other tags dropped, whitespace collapsed', () {
    expect(parseAttribution('<b>Map</b>\n  data <span>here</span>'), [
      const AttributionSpan('Map data here'),
    ]);
  });

  test('a link without a URL is plain text', () {
    expect(parseAttribution('a <a href="nowhere">b</a> <a>c</a>'), [
      const AttributionSpan('a b c'),
    ]);
  });

  test('unknown entities are left alone', () {
    expect(parseAttribution('x &bogus; &#xZZ;'), [
      const AttributionSpan('x &bogus; &#xZZ;'),
    ]);
  });

  group('SparkleAttribution', () {
    Future<List<Uri>> pump(
      WidgetTester tester,
      SparkleMapController controller, {
      List<AttributionSpan> credits = const [],
    }) async {
      final tapped = <Uri>[];
      await tester.pumpWidget(
        Directionality(
          textDirection: TextDirection.ltr,
          child: Align(
            alignment: Alignment.bottomLeft,
            child: SizedBox(
              width: 300,
              child: Align(
                alignment: Alignment.bottomLeft,
                child: SparkleAttribution(
                  controller: controller,
                  credits: credits,
                  onLink: tapped.add,
                ),
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      return tapped;
    }

    String shown(WidgetTester tester) =>
        tester.widget<RichText>(find.byType(RichText)).text.toPlainText();

    testWidgets("the app's credits follow the style's, like them", (
      tester,
    ) async {
      final tapped = await pump(tester, _Credits([_style]), credits: [_odot]);
      expect(
        shown(tester),
        '© OpenMapTiles © OpenStreetMap contributors · '
        'Traffic data courtesy of ODOT',
      );
      final text = tester.widget<RichText>(find.byType(RichText)).text;
      final spans = <TextSpan>[];
      text.visitChildren((s) {
        if (s is TextSpan && s.text != null) spans.add(s);
        return true;
      });
      final odot = spans.singleWhere((s) => s.text == _odot.text);
      final osm = spans.singleWhere(
        (s) => s.text == '© OpenStreetMap contributors',
      );
      // Styled as the style's links are.
      expect(odot.style, osm.style);
      (odot.recognizer! as TapGestureRecognizer).onTap!();
      expect(tapped, [_odot.link]);
    });

    testWidgets("a credit without a link is plain, as the style's are", (
      tester,
    ) async {
      await pump(
        tester,
        _Credits([_style]),
        credits: [const AttributionSpan('Plain')],
      );
      final text = tester.widget<RichText>(find.byType(RichText)).text;
      TextSpan? plain;
      text.visitChildren((s) {
        if (s is TextSpan && s.text == 'Plain') plain = s;
        return true;
      });
      expect(plain!.recognizer, isNull);
      expect(plain!.style, isNull);
    });

    testWidgets('nothing while the style has no credits', (tester) async {
      await pump(tester, _Credits(const []), credits: [_odot]);
      expect(find.byType(RichText), findsNothing);
    });

    testWidgets('the collapsed ⓘ is the same with them', (tester) async {
      final controller = _Credits([_style]);
      await pump(tester, controller);
      await tester.tap(find.byType(GestureDetector));
      await tester.pumpAndSettle();
      final without = tester.getRect(find.byType(SparkleAttribution));
      await pump(tester, controller, credits: [_odot]);
      expect(tester.getRect(find.byType(SparkleAttribution)), without);
      expect(find.byType(RichText), findsNothing);
    });

    testWidgets('a change to them updates the text without opening it', (
      tester,
    ) async {
      final controller = _Credits([_style]);
      await pump(tester, controller, credits: [_odot]);
      await pump(
        tester,
        controller,
        credits: [const AttributionSpan('Changed')],
      );
      expect(shown(tester), endsWith(' · Changed'));
      await tester.tap(find.byType(GestureDetector));
      await tester.pumpAndSettle();
      await pump(tester, controller, credits: [_odot]);
      expect(find.byType(RichText), findsNothing);
    });

    testWidgets("new style credits open them, the app's still last", (
      tester,
    ) async {
      final controller = _Credits([_style]);
      await pump(tester, controller, credits: [_odot]);
      await tester.tap(find.byType(GestureDetector));
      await tester.pumpAndSettle();
      controller.attributions.value = ['&copy; Imagery'];
      await tester.pumpAndSettle();
      expect(shown(tester), '© Imagery · Traffic data courtesy of ODOT');
    });
  });
}
