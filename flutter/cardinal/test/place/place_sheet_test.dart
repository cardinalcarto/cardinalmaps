import 'dart:async';
import 'dart:ui' show SemanticsAction, Tristate;

import 'package:cardinal/place/kinds.dart';
import 'package:cardinal/place/link_opener.dart';
import 'package:cardinal/place/place_glance.dart';
import 'package:cardinal/place/place_page.dart';
import 'package:cardinal/place/place_sections.dart';
import 'package:cardinal/place/place_hours.dart';
import 'package:cardinal/place/all_tags_page.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/ui/adaptive.dart';
import 'package:cardinal/units.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../fakes/fake_app.dart';
import '../fakes/fake_geocoder.dart';
import 'samples.dart' as samples;

/// The mocks' clock: Thursday 3 December 2026, 2:10 PM.
DateTime _clock() => DateTime(2026, 12, 3, 14, 10);

const _element = OsmElement(OsmType.node, 1695212221);

/// A place with [tags], as the geocoder sends it: its OSM element known.
Place _full(Map<String, String> tags, {String id = 'poi:1'}) => Place(
  id: id,
  kind: 'poi',
  version: 7,
  name: tags['name'],
  center: const LngLat(-122.3157, 47.6758),
  admins: const [AdminRef(id: 'wof:1', placetype: 'locality', name: 'Seattle')],
  tags: tags,
  osm: _element,
);

/// The Wayward Cafe as its map pin has it: only what tiles carry, no OSM element.
/// Its phone is in `contact:phone`, which tiles leave out.
final _pin = Place(
  id: 'poi:1',
  kind: 'poi',
  version: 7,
  name: 'The Wayward Cafe',
  center: const LngLat(-122.3157, 47.6758),
  tags: {
    for (final key in const [
      'name',
      'amenity',
      'cuisine',
      'opening_hours',
      'addr:housenumber',
      'addr:street',
      'website',
      'wheelchair',
      'diet:vegan',
    ])
      key: samples.wayward[key]!,
  },
);

/// A geocoder whose answer waits for [answer].
class _LaterGeocoder extends FakeGeocoder {
  _LaterGeocoder(this.answers);

  final Place answers;
  final answer = Completer<void>();

  /// The IDs asked for.
  final looked = <String>[];

  @override
  Future<Place?> place(String id, {String? lang, Future<void>? abort}) async {
    looked.add(id);
    await answer.future;
    return id == answers.id ? answers : null;
  }
}

SheetController _sheet(WidgetTester tester) =>
    SheetScaffold.controllerOf(tester.element(find.byType(PlacePage).last));

/// The links the sheet opens, in order, instead of opening them.
List<Uri> _opened() {
  final opened = <Uri>[];
  final before = placeLinkOpener;
  placeLinkOpener = (uri) async => opened.add(uri);
  addTearDown(() => placeLinkOpener = before);
  return opened;
}

Future<Store> _storeWith(Place place) async {
  final store = fakeStore();
  await store.places.put(place);
  return store;
}

Future<GoRouter> _open(
  WidgetTester tester,
  Place place, {
  TargetPlatform? platform,
  Brightness brightness = Brightness.light,
  Store? store,
  FakeGeocoder? offline,
  DateTime Function() clock = _clock,
}) async => pumpFakeApp(
  tester,
  store: store ?? await _storeWith(place),
  platform: platform,
  brightness: brightness,
  clock: clock,
  offline: offline,
  location: placeLocation(place.id),
);

/// Brings [finder] into view with the card expanded, and taps it.
Future<void> _tapBelow(WidgetTester tester, Finder finder) async {
  _sheet(tester).animateTo(PlacePage.endAnchor);
  await tester.pumpAndSettle();
  await tester.ensureVisible(finder);
  await tester.pumpAndSettle();
  await tester.tap(finder);
  await tester.pumpAndSettle();
}

Finder _action(String label) => find.widgetWithText(AppActionButton, label);

void main() {
  group('the glance', () {
    testWidgets(
      "doesn't move when the geocoder's fuller copy of a pin arrives",
      (tester) async {
        final geocoder = _LaterGeocoder(_full(samples.wayward));
        await _open(tester, _pin, offline: geocoder);
        expect(geocoder.looked, ['poi:1']);
        expect(find.text('More details are on their way'), findsOneWidget);
        final sheet = _sheet(tester);
        final glance = [
          find.text('The Wayward Cafe'),
          find.text('Restaurant · American, burgers, sandwiches'),
          find.byType(PlaceActionRow),
          _action('Directions'),
          _action('Save'),
          _action('Website'),
        ];
        final before = [for (final f in glance) tester.getRect(f)];
        final extent = sheet.extent;
        // The tile has no phone: no Call.
        expect(_action('Call'), findsNothing);

        geocoder.answer.complete();
        await tester.pumpAndSettle();

        expect([for (final f in glance) tester.getRect(f)], before);
        expect(sheet.extent, extent);
        expect(sheet.anchors.last.extent, extent);
        // Still no Call in the glance, though the fuller copy has a phone...
        expect(_action('Call'), findsNothing);
        // ...which fills in below it.
        expect(find.text('More details are on their way'), findsNothing);
        expect(find.text('Contact'), findsOneWidget);
        expect(find.text('(206) 524-0204'), findsOneWidget);
        expect(find.text('Cards only'), findsOneWidget);
      },
    );

    testWidgets("a place the geocoder sent isn't asked for again", (
      tester,
    ) async {
      final geocoder = _LaterGeocoder(_full(samples.wayward));
      await _open(tester, _full(samples.wayward), offline: geocoder);
      expect(geocoder.looked, isEmpty);
      expect(find.text('More details are on their way'), findsNothing);
      // Its phone is known from the start, so it's in the glance.
      expect(_action('Call'), findsOneWidget);
    });

    testWidgets('says whether it is open now, from the hours', (tester) async {
      await _open(tester, _full(samples.wayward));
      expect(
        find.text('Closes soon · 2:30 PM, reopens 4 PM', findRichText: true),
        findsOneWidget,
      );
    });

    for (final platform in [TargetPlatform.iOS, TargetPlatform.android]) {
      testWidgets(
        '${platform.name}: hours expand below the actions and collapse back',
        (tester) async {
          await _open(tester, _full(samples.wayward), platform: platform);
          final sheet = _sheet(tester);
          final initial = sheet.extent;
          final status = find.text(
            'Closes soon · 2:30 PM, reopens 4 PM',
            findRichText: true,
          );
          expect(status.hitTestable(), findsOneWidget);
          final actions = find.byType(PlaceActionRow);
          final row = find.byType(HoursDisclosure);
          expect(row, findsOneWidget);
          expect(
            tester.getRect(row).top,
            greaterThan(tester.getRect(actions).bottom),
          );
          expect(
            tester.getRect(row).bottom,
            lessThanOrEqualTo(appScreen.height - appNavigationBar),
          );
          expect(
            tester.getRect(find.byKey(const ValueKey('heads-up'))).top,
            tester.getRect(row).bottom,
          );
          final button = find.bySemanticsLabel(RegExp('Opening hours'));
          final node = tester.getSemantics(button);
          expect(node.flagsCollection.isExpanded, Tristate.isFalse);
          expect(node.label, contains('reopens 4 PM'));
          expect(
            node.getSemanticsData().hasAction(SemanticsAction.tap),
            isTrue,
          );
          expect(find.byType(HoursWeek), findsNothing);
          expect(find.text('Checked Oct 2026'), findsNothing);
          node.owner!.performAction(node.id, SemanticsAction.tap);
          await tester.pumpAndSettle();
          expect(sheet.extent, greaterThan(initial));
          expect(
            tester.getSemantics(button).flagsCollection.isExpanded,
            Tristate.isTrue,
          );
          expect(find.text('Checked Oct 2026'), findsOneWidget);
          expect(find.text('Hours'), findsNothing);
          expect(
            tester.getRect(status).top,
            greaterThan(tester.getRect(actions).bottom),
          );
          expect(
            tester.getRect(find.byType(HoursWeek)).top,
            greaterThan(tester.getRect(status).bottom),
          );
          expect(find.text('Mon').hitTestable(), findsOneWidget);
          expect(find.text('Sun').hitTestable(), findsOneWidget);
          expect(_action('Directions').hitTestable(), findsOneWidget);
          await tester.tap(status);
          await tester.pumpAndSettle();
          expect(find.byType(HoursWeek), findsNothing);
          expect(sheet.extent, closeTo(initial, 1));
        },
      );
    }

    testWidgets('hours update through a break while the card stays open', (
      tester,
    ) async {
      var now = DateTime(2026, 12, 3, 13, 59);
      await _open(
        tester,
        _full(samples.wayward),
        platform: TargetPlatform.iOS,
        clock: () => now,
      );
      expect(
        find.text('Open · until 2:30 PM, reopens 4 PM', findRichText: true),
        findsOneWidget,
      );
      now = DateTime(2026, 12, 3, 14);
      await tester.pump(const Duration(minutes: 1));
      expect(
        find.text('Closes soon · 2:30 PM, reopens 4 PM', findRichText: true),
        findsOneWidget,
      );
      now = DateTime(2026, 12, 3, 14, 30);
      await tester.pump(const Duration(minutes: 1));
      expect(
        find.text('Closed · opens 4 PM', findRichText: true),
        findsOneWidget,
      );
      now = DateTime(2026, 12, 3, 16);
      await tester.pump(const Duration(minutes: 1));
      expect(
        find.text('Open · until 8 PM', findRichText: true),
        findsOneWidget,
      );
    });

    testWidgets('an always-open place needs no disclosure', (tester) async {
      await _open(tester, _full({...samples.wayward, 'opening_hours': '24/7'}));
      expect(find.text('Open 24 hours', findRichText: true), findsOneWidget);
      expect(find.byType(HoursWeek), findsNothing);
      expect(find.bySemanticsLabel(RegExp('Opening hours')), findsNothing);
    });

    testWidgets('an unnamed place is titled by its kind', (tester) async {
      await _open(tester, _full(samples.viewpoint));
      expect(find.text('Viewpoint'), findsOneWidget);
      expect(find.text('Looks west-southwest'), findsWidgets);
    });
  });

  testWidgets("saving doesn't move the actions beside Save", (tester) async {
    await _open(
      tester,
      _full(samples.wayward),
      platform: TargetPlatform.android,
    );
    final save = tester.getRect(_action('Save'));
    final call = tester.getRect(_action('Call'));
    await tester.tap(_action('Save'));
    await tester.pumpAndSettle();
    expect(tester.getRect(_action('Manage')), save);
    expect(tester.getRect(_action('Call')), call);
  });

  group('heights', () {
    testWidgets('rest at the glance, and anywhere from there up to full', (
      tester,
    ) async {
      await _open(tester, _full(samples.wayward));
      final sheet = _sheet(tester);
      // Collapsed, then the glance.
      expect(sheet.anchors.map((a) => a.anchor), [
        const SheetAnchor.collapsed(),
        const SheetAnchor.section(#placeHeader),
      ]);
      final glance = sheet.anchors.last.extent;
      expect(sheet.extent, glance);
      // The glance includes the opening status below the actions.
      final top = appScreen.height - glance;
      expect(
        tester.getRect(find.byType(HoursDisclosure)).bottom,
        lessThanOrEqualTo(appScreen.height - appNavigationBar),
      );
      expect(
        tester.getRect(find.text('The Wayward Cafe')).top,
        greaterThan(top),
      );
      // A little way up, it stays where it was let go.
      await tester.timedDrag(
        find.text('The Wayward Cafe'),
        const Offset(0, -150),
        const Duration(seconds: 2),
      );
      final released = sheet.extent;
      await tester.pumpAndSettle();
      expect(sheet.extent, greaterThan(glance));
      expect(sheet.extent, lessThan(appScreen.height));
      expect(sheet.extent, moreOrLessEquals(released, epsilon: 5));
      expect(sheet.restingIn, isNotNull);
      // All the way up is full.
      await tester.drag(find.text('The Wayward Cafe'), const Offset(0, -700));
      await tester.pumpAndSettle();
      expect(sheet.extent, appScreen.height);
    });

    for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
      testWidgets(
        '${platform.name}: pulling past a short card keeps its header and details together',
        (tester) async {
          await _open(tester, _full(samples.elSombrero), platform: platform);
          final sheet = _sheet(tester)..animateTo(PlacePage.endAnchor);
          await tester.pumpAndSettle();
          final top = sheet.extent;
          final details = find.byType(PlaceSections);
          final scroll = Scrollable.of(tester.element(details)).position;
          final title = find.text('El Sombrero');
          final header = tester.getRect(title);
          final body = tester.getRect(details);
          final drag = await tester.startGesture(tester.getCenter(details));
          for (var i = 0; i < 8; i++) {
            await drag.moveBy(const Offset(0, -16));
            await tester.pump(const Duration(milliseconds: 16));
          }

          final lift = sheet.extent - top;
          expect(lift, inExclusiveRange(0, 128));
          expect(scroll.pixels, 0);
          expect(
            tester.getRect(title),
            rectMoreOrLessEquals(header.translate(0, -lift)),
          );
          expect(
            tester.getRect(details),
            rectMoreOrLessEquals(body.translate(0, -lift)),
          );

          await drag.up();
          await tester.pumpAndSettle();
          expect(sheet.extent, top);
          expect(scroll.pixels, 0);
          expect(tester.getRect(title), header);
        },
        variant: TargetPlatformVariant.only(platform),
      );

      testWidgets(
        '${platform.name}: a fling stops at the end of a short card',
        (tester) async {
          await _open(tester, _full(samples.elSombrero), platform: platform);
          final sheet = _sheet(tester);
          final glance = sheet.extent;
          final sections = find.byType(PlaceSections);
          final scroll = Scrollable.of(tester.element(sections)).position;
          // Catch a handoff into a content bounce even if the offset is
          // back to zero once the sheet has settled.
          final offsets = <double>[];
          scroll.addListener(() => offsets.add(scroll.pixels));
          await tester.fling(
            _action('Directions'),
            const Offset(0, -170),
            3200,
          );
          await tester.pumpAndSettle();

          expect(sheet.isAtMax, isTrue);
          expect(sheet.extent, greaterThan(glance));
          expect(sheet.extent, lessThan(appScreen.height));
          expect(
            tester.getRect(sections).bottom,
            closeTo(appScreen.height - appNavigationBar, 1),
          );
          expect(scroll.maxScrollExtent, closeTo(0, 1));
          expect(offsets, everyElement(closeTo(0, 0.5)));
        },
        variant: TargetPlatformVariant.only(platform),
      );

      testWidgets('${platform.name}: a fling carries on through a long card', (
        tester,
      ) async {
        await _open(tester, _full(samples.wayward), platform: platform);
        await tester.fling(_action('Directions'), const Offset(0, -170), 3200);
        await tester.pumpAndSettle();
        expect(_sheet(tester).extent, appScreen.height);
        final scroll = Scrollable.of(tester.element(find.byType(PlaceSections)))
            .position;
        expect(scroll.pixels, greaterThan(0));
      });
    }

    testWidgets(
      'the top of a short card follows the hours in both directions',
      (tester) async {
        await _open(
          tester,
          _full(const {'name': 'Market', 'opening_hours': '08:00-18:00'}),
          platform: TargetPlatform.iOS,
        );
        final sheet = _sheet(tester);
        sheet.animateTo(PlacePage.endAnchor);
        await tester.pumpAndSettle();
        final short = sheet.extent;
        expect(short, lessThan(appScreen.height));
        final summary = find.bySemanticsLabel(RegExp('Opening hours'));
        await tester.tap(summary);
        await tester.pumpAndSettle();
        expect(sheet.isAtMax, isTrue);
        expect(sheet.extent, greaterThan(short));
        await tester.tap(summary);
        await tester.pumpAndSettle();
        expect(sheet.isAtMax, isTrue);
        expect(sheet.extent, closeTo(short, 1));
      },
    );

    testWidgets('a card with no sections ends at the glance', (tester) async {
      await _open(tester, _full(const {}), platform: TargetPlatform.iOS);
      expect(_sheet(tester).isAtMax, isTrue);
    });

    testWidgets('the expanded card follows the end when more details arrive', (
      tester,
    ) async {
      final geocoder = _LaterGeocoder(_full(samples.wayward));
      final pin = Place(
        id: _pin.id,
        kind: _pin.kind,
        name: _pin.name,
        center: _pin.center,
      );
      await _open(tester, pin, offline: geocoder, platform: TargetPlatform.iOS);
      final sheet = _sheet(tester);
      sheet.animateTo(PlacePage.endAnchor);
      await tester.pumpAndSettle();
      expect(sheet.extent, lessThan(appScreen.height));
      expect(sheet.isAtMax, isTrue);
      geocoder.answer.complete();
      await tester.pumpAndSettle();
      expect(find.text('Contact'), findsOneWidget);
      expect(sheet.extent, appScreen.height);
      final row = find.byType(HoursDisclosure);
      expect(row, findsOneWidget);
      expect(
        tester.getRect(row).top,
        greaterThanOrEqualTo(
          tester.getRect(find.byType(PlaceActionRow)).bottom,
        ),
      );
      expect(
        tester.getRect(row).bottom,
        lessThan(tester.getRect(find.text('Cards only')).top),
      );
      expect(find.byType(HoursWeek), findsNothing);
      await _tapBelow(tester, find.byType(HoursDisclosure));
      expect(find.byType(HoursWeek), findsOneWidget);
    });

    testWidgets('pulled down out of sight, the card leaves for home', (
      tester,
    ) async {
      final router = await _open(tester, _full(samples.wayward));
      _sheet(tester).animateTo(const SheetAnchor.collapsed());
      await tester.pumpAndSettle();
      expect(router.state.uri.path, '/');
    });
  });

  group('sections', () {
    testWidgets('come from the tags, in order', (tester) async {
      await _open(tester, _full(samples.wayward));
      _sheet(tester).animateTo(PlacePage.endAnchor);
      await tester.pumpAndSettle();
      final order = [
        'Cards only',
        'Menu',
        'Serves',
        'Good to know',
        'No high chairs',
        'Pay with',
        'Contact',
      ];
      for (final text in order) {
        await tester.ensureVisible(find.text(text));
        expect(find.text(text), findsOneWidget, reason: text);
      }
      // Not a viewpoint, a charger or a gas station.
      expect(find.text('The view'), findsNothing);
      expect(find.text('Connectors'), findsNothing);
      expect(find.text('Fuel'), findsNothing);
      // Well mapped: no ask.
      expect(find.text('Not much is mapped here yet'), findsNothing);
    });

    testWidgets("a charger's connectors, a gas station's fuels", (
      tester,
    ) async {
      await _open(tester, _full(samples.supercharger));
      expect(find.text('Connectors'), findsOneWidget);
      expect(find.text('NACS'), findsOneWidget);
      expect(find.text('up to 250 kW'), findsOneWidget);
    });

    testWidgets('a gas station has its fuels', (tester) async {
      await _open(tester, _full(samples.chevron));
      expect(find.text('Fuel'), findsOneWidget);
      expect(find.text('Diesel'), findsOneWidget);
    });

    testWidgets("a viewpoint's view, without a word on sunsets", (
      tester,
    ) async {
      await _open(tester, _full(samples.viewpoint));
      expect(find.text('The view'), findsOneWidget);
      expect(find.byKey(const ValueKey('compass')), findsOneWidget);
      expect(find.text('250°'), findsOneWidget);
      expect(find.textContaining('sunset'), findsNothing);
    });

    testWidgets('unreadable hours show as written, with no open-now', (
      tester,
    ) async {
      const hours = 'Mo-Fr 09:00-17:00; Dec 25 off';
      await _open(tester, _full({...samples.wayward, 'opening_hours': hours}));
      _sheet(tester).animateTo(PlacePage.endAnchor);
      await tester.pumpAndSettle();
      expect(find.text(hours), findsOneWidget);
      expect(find.byKey(const ValueKey('hours day 0')), findsNothing);
      expect(find.textContaining('Closes soon'), findsNothing);
      expect(find.textContaining('Open ·'), findsNothing);
    });

    testWidgets('heights are in the reader\'s units', (tester) async {
      final store = await _storeWith(_full(samples.waterTower));
      await store.settings.set(unitSystem, UnitSystem.metric);
      await _open(tester, _full(samples.waterTower), store: store);
      _sheet(tester).animateTo(PlacePage.endAnchor);
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Height'));
      expect(find.text('23 m'), findsOneWidget);

      await store.settings.set(unitSystem, UnitSystem.imperial);
      await tester.pumpAndSettle();
      expect(find.text('75 ft'), findsOneWidget);
    });

    testWidgets('a sparse place gets a short card that asks for help', (
      tester,
    ) async {
      final opened = _opened();
      await _open(tester, _full(samples.elSombrero));
      expect(find.text('Hours'), findsNothing);
      expect(find.text('Good to know'), findsNothing);
      expect(find.text('Not much is mapped here yet'), findsOneWidget);
      await _tapBelow(tester, find.text('Not much is mapped here yet'));
      expect(opened, [_element.editUri]);
    });
  });

  group('Fix something', () {
    testWidgets('opens the OSM element on openstreetmap.org', (tester) async {
      final opened = _opened();
      await _open(tester, _full(samples.wayward));
      await _tapBelow(tester, find.text('Fix something'));
      expect(opened, [
        Uri.parse('https://www.openstreetmap.org/node/1695212221'),
      ]);
    });

    testWidgets("leaves a note while the element isn't known", (tester) async {
      final opened = _opened();
      // A pin the geocoder doesn't know.
      await _open(tester, _pin, offline: FakeGeocoder());
      expect(find.text('More details are on their way'), findsNothing);
      await _tapBelow(tester, find.text('Fix something'));
      expect(opened, [
        Uri.parse(
          'https://www.openstreetmap.org/note/new#map=19/47.675800/-122.315700',
        ),
      ]);
    });
  });

  group('All tags', () {
    testWidgets('lists every tag, and opens the element', (tester) async {
      final opened = _opened();
      final router = await _open(tester, _full(samples.wayward));
      final count = samples.wayward.length;
      await _tapBelow(tester, find.text('All $count tags'));
      expect(router.state.uri.path, placeTagsLocation('poi:1'));
      expect(find.byType(AllTagsPage), findsOneWidget);
      expect(
        find.text('The Wayward Cafe · node 1695212221 · version 7'),
        findsOneWidget,
      );
      expect(find.text('contact:phone'), findsOneWidget);
      expect(find.text('+1-206-524-0204'), findsOneWidget);
      await tester.ensureVisible(find.text('Open on openstreetmap.org'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Open on openstreetmap.org'));
      expect(opened, [_element.browseUri]);

      // Back up to the bar, and back to the card.
      await tester.fling(find.text('website'), const Offset(0, 2000), 3000);
      await tester.pumpAndSettle();
      await tester.tap(find.byTooltip('Back'));
      await tester.pumpAndSettle();
      expect(router.state.uri.path, placeLocation('poi:1'));
    });

    testWidgets('opens restored, by its location', (tester) async {
      await pumpFakeApp(
        tester,
        store: await _storeWith(_full(samples.viewpoint)),
        location: placeTagsLocation('poi:1'),
      );
      expect(find.text('direction'), findsOneWidget);
      expect(find.text('250'), findsOneWidget);
    });
  });

  group('platforms', () {
    testWidgets('Android: labelled buttons in a row that scrolls', (
      tester,
    ) async {
      await _open(
        tester,
        _full(samples.wayward),
        platform: TargetPlatform.android,
      );
      final row = find.byType(PlaceActionRow);
      expect(
        find.descendant(of: row, matching: find.byType(SingleChildScrollView)),
        findsOneWidget,
      );
      for (final label in ['Directions', 'Save', 'Call', 'Website']) {
        expect(find.descendant(of: row, matching: find.text(label)), findsOne);
      }
      // Material leads with its two main actions.
      expect(
        tester.getRect(_action('Save')).left,
        lessThan(tester.getRect(_action('Call')).left),
      );
    });

    testWidgets('iOS: equal tiles across the card, Save last', (tester) async {
      await _open(tester, _full(samples.wayward), platform: TargetPlatform.iOS);
      final widths = {
        for (final label in ['Directions', 'Call', 'Website', 'Save'])
          tester.getSize(_action(label)).width,
      };
      expect(widths, hasLength(1));
      expect(
        tester.getRect(_action('Save')).left,
        greaterThan(tester.getRect(_action('Website')).left),
      );
    });

    testWidgets('iOS: an hour-long chart has distinct endpoints', (
      tester,
    ) async {
      await _open(
        tester,
        _full({...samples.wayward, 'opening_hours': 'Mo-Fr 08:00-09:00'}),
        platform: TargetPlatform.iOS,
      );
      await tester.tap(find.byType(HoursDisclosure));
      await tester.pumpAndSettle();
      final chart = find.byType(HoursWeek);
      final first = find.descendant(of: chart, matching: find.text('8 AM'));
      final last = find.descendant(of: chart, matching: find.text('9 AM'));
      expect(first, findsOneWidget);
      expect(last, findsOneWidget);
      expect(tester.getRect(first).right, lessThan(tester.getRect(last).left));
    });

    testWidgets('iOS: actions reflow and split hours have room to wrap', (
      tester,
    ) async {
      tester.platformDispatcher.textScaleFactorTestValue = 2;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      await _open(tester, _full(samples.wayward), platform: TargetPlatform.iOS);
      expect(
        find.descendant(
          of: find.byType(PlaceActionRow),
          matching: find.byType(SingleChildScrollView),
        ),
        findsNothing,
      );
      final directions = tester.getRect(_action('Directions'));
      final save = tester.getRect(_action('Save'));
      expect(save.top, greaterThan(directions.bottom));
      expect(save.right, lessThan(appScreen.width));
      expect(save.width, directions.width);
      expect(tester.getRect(_action('Call')).right, save.right);
      await _tapBelow(tester, find.byType(HoursDisclosure));
      final hours = find.byType(HoursWeek);
      expect(
        find.descendant(of: hours, matching: find.text('8 AM')),
        findsNothing,
      );
      final monday = find.text('8 AM–2:30 PM, 4–8 PM').first;
      expect(tester.getRect(monday).right, lessThan(appScreen.width));
      expect(
        tester.getRect(monday).bottom,
        lessThanOrEqualTo(tester.getRect(find.text('Tue')).top),
      );
    });

    testWidgets('iOS: name compacts and both controls stay in reach', (
      tester,
    ) async {
      final router = await _open(
        tester,
        _full(samples.wayward),
        platform: TargetPlatform.iOS,
      );
      final close = find.byType(AppCloseButton);
      final buttons = find.descendant(
        of: find.byType(PlaceTitleBar),
        matching: find.byType(AppRoundButton),
      );
      expect(buttons, findsNWidgets(2));
      expect(tester.widget<AppCloseButton>(close).floating, isFalse);
      _sheet(tester).animateTo(PlacePage.endAnchor);
      await tester.pumpAndSettle();
      final initial = tester.getRect(close);
      final name = find.text('The Wayward Cafe');
      final height = tester.getSize(name).height;
      final scroll = Scrollable.of(tester.element(find.byType(HoursDisclosure)))
          .position;
      scroll.jumpTo(16);
      await tester.pump();
      expect(tester.getRect(close), initial);
      expect(find.bySemanticsLabel('The Wayward Cafe'), findsOneWidget);
      await tester.ensureVisible(find.text('Fix something'));
      await tester.pumpAndSettle();
      expect(tester.getSize(name).height, lessThan(height));
      expect(tester.getRect(close), initial);
      expect(buttons.hitTestable(), findsNWidgets(2));
      for (final button in tester.widgetList<AppRoundButton>(buttons)) {
        expect(button.floating, isTrue);
      }
      await tester.tap(close);
      await tester.pumpAndSettle();
      expect(router.state.uri.path, '/');
    });

    for (final full in [false, true]) {
      testWidgets(
        'Android: Save clears the ${full ? "bottom inset" : "peeking sheet"}',
        (tester) async {
          await _open(
            tester,
            _full(samples.wayward),
            platform: TargetPlatform.android,
          );
          if (full) {
            _sheet(tester).animateTo(PlacePage.endAnchor);
            await tester.pumpAndSettle();
          }
          await tester.tap(_action('Save'));
          await tester.pumpAndSettle();
          final edge =
              appScreen.height -
              (full ? appNavigationBar : _sheet(tester).extent);
          expect(snackBarRect(tester).bottom, closeTo(edge - 8, 1));
          expect(find.text('Move…').hitTestable(), findsOneWidget);
        },
      );

      testWidgets('iOS: Save clears the ${full ? "full" : "peeking"} header', (
        tester,
      ) async {
        await _open(
          tester,
          _full(samples.wayward),
          platform: TargetPlatform.iOS,
        );
        if (full) {
          _sheet(tester).animateTo(PlacePage.endAnchor);
          await tester.pumpAndSettle();
        }
        await tester.tap(_action('Save'));
        await tester.pumpAndSettle();
        final move = tester.getRect(find.text('Move…'));
        if (full) {
          expect(
            move.top,
            greaterThan(tester.getRect(_action('Manage')).bottom),
          );
        } else {
          expect(
            move.bottom,
            lessThan(tester.getRect(find.byType(AppCloseButton)).top),
          );
        }
        expect(find.text('Move…').hitTestable(), findsOneWidget);
        await tester.pump(const Duration(seconds: 6));
        await tester.pumpAndSettle();
      });
    }

    for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
      testWidgets(
        '${platform.name}: renders dark, the badge in its dark color',
        (tester) async {
          await _open(
            tester,
            _full(samples.wayward),
            platform: platform,
            brightness: Brightness.dark,
          );
          final badge = tester.widget<Container>(
            find.descendant(
              of: find.byType(KindBadge),
              matching: find.byType(Container),
            ),
          );
          expect(
            (badge.decoration! as BoxDecoration).color,
            KindGroup.amenity.dark,
          );
          // All the way down, without a fault.
          _sheet(tester).animateTo(PlacePage.endAnchor);
          await tester.pumpAndSettle();
          await tester.ensureVisible(find.text('Fix something'));
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
        },
      );
    }
  });

  testWidgets('a place the geocoder answers without its element settles', (
    tester,
  ) async {
    final geocoder = _LaterGeocoder(_pin);
    await _open(tester, _pin, offline: geocoder);
    geocoder.answer.complete();
    await tester.pumpAndSettle();
    expect(find.text('More details are on their way'), findsNothing);
    _sheet(tester).animateTo(PlacePage.endAnchor);
    await tester.pumpAndSettle();
    expect(find.text('Fix something'), findsOneWidget);
  });
}
