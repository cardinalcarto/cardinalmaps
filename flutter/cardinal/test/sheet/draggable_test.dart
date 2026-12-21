import 'package:cardinal/sheet/sheet.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

const _screen = Size(400, 800);
const _low = SheetAnchor.fraction(0.25);
const _high = SheetAnchor.fraction(0.75);

/// A sheet with a page of [rows] rows, resting at its lower anchor.
Future<SheetController> _pump(
  WidgetTester tester, {
  required bool draggable,
  int rows = 100,
}) async {
  tester.view
    ..physicalSize = _screen * 2
    ..devicePixelRatio = 2;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    MaterialApp(
      home: Scaffold(
        body: SheetScaffold(
          body: const SizedBox.expand(),
          sheet: Navigator(
            pages: [
              SheetPage(
                child: SheetContent(
                  anchors: const [_low, _high],
                  draggable: draggable,
                  slivers: [
                    SliverList.builder(
                      itemCount: rows,
                      itemBuilder: (context, i) =>
                          SizedBox(height: 50, child: Text('row $i')),
                    ),
                  ],
                ),
              ),
            ],
            onDidRemovePage: (_) {},
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
  return SheetScaffold.controllerOf(tester.element(find.text('row 0')));
}

double _rowTop(WidgetTester tester) => tester.getTopLeft(find.text('row 0')).dy;

void main() {
  testWidgets('a draggable page moves with a finger', (tester) async {
    final sheet = await _pump(tester, draggable: true);
    final before = sheet.extent;
    await tester.drag(find.text('row 1'), const Offset(0, -100));
    expect(sheet.extent, greaterThan(before));
  });

  for (final fromHandle in [false, true]) {
    testWidgets(
      'an upward pull on the ${fromHandle ? "handle" : "body"} unwinds before lowering',
      (tester) async {
        final sheet = await _pump(tester, draggable: true, rows: 4);
        sheet.animateTo(_high);
        await tester.pumpAndSettle();
        final top = sheet.extent;
        final row = _rowTop(tester);
        final drag = await tester.startGesture(
          Offset(200, _screen.height - top + (fromHandle ? 12 : 80)),
        );
        await drag.moveBy(const Offset(0, -56));
        await tester.pump();
        await drag.moveBy(const Offset(0, -40));
        await tester.pump();
        final lift = sheet.extent - top;
        expect(lift, greaterThan(0));
        expect(_rowTop(tester), closeTo(row - lift, 0.01));

        await drag.moveBy(const Offset(0, 20));
        await tester.pump();
        expect(sheet.extent, inExclusiveRange(top, top + lift));
        await drag.moveBy(const Offset(0, 120));
        await tester.pump();
        expect(sheet.extent, lessThan(top));
        expect(_rowTop(tester), closeTo(row + top - sheet.extent, 0.01));
        await drag.up();
        await tester.pumpAndSettle();
      },
      variant: TargetPlatformVariant.only(TargetPlatform.iOS),
    );
  }

  testWidgets(
    'a finger can catch the spring above an anchor without starting a content bounce',
    (tester) async {
      final sheet = await _pump(tester, draggable: true, rows: 4);
      sheet.animateTo(_high);
      await tester.pumpAndSettle();
      final top = sheet.extent;
      final row = _rowTop(tester);
      final position = Scrollable.of(tester.element(find.text('row 0')))
          .position;
      const start = Offset(200, 320);
      await tester.flingFrom(start, const Offset(0, -120), 1600);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 32));
      final caught = sheet.extent;
      expect(caught, greaterThan(top));
      final finger = await tester.startGesture(start);
      await tester.pump(const Duration(milliseconds: 60));
      expect(sheet.extent, caught);
      expect(position.pixels, 0);
      expect(_rowTop(tester), closeTo(row + top - caught, 0.01));

      // The returning spring's travel belongs to the previous gesture. A
      // new downward drag should follow the finger immediately.
      await finger.moveBy(const Offset(0, 32));
      await tester.pump(const Duration(milliseconds: 16));
      await finger.moveBy(const Offset(0, 20));
      await tester.pump(const Duration(milliseconds: 16));
      final from = sheet.extent;
      await finger.moveBy(const Offset(0, 20));
      await tester.pump();
      expect(sheet.extent, closeTo(from - 20, 0.01));
      await finger.up();
      await tester.pumpAndSettle();
      expect(sheet.restingAt, _high);
      expect(sheet.extent, top);
      expect(position.pixels, 0);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.iOS),
  );

  testWidgets(
    'lowering the sheet during a bounce leaves the content at its top',
    (tester) async {
      final sheet = await _pump(tester, draggable: true);
      final top = _rowTop(tester);
      sheet.animateTo(_high);
      await tester.pumpAndSettle();
      final position = Scrollable.of(tester.element(find.text('row 0')))
          .position;
      position.jumpTo(160);
      await tester.pump();

      // Let the fling carry the list past its top, then catch it mid-bounce.
      await tester.flingFrom(
        const Offset(200, 350),
        const Offset(0, 100),
        1500,
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 100));
      expect(position.pixels, lessThan(0));

      await tester.dragFrom(const Offset(200, 350), const Offset(0, 320));
      await tester.pumpAndSettle();
      expect(sheet.restingAt, _low);
      expect(_rowTop(tester), moreOrLessEquals(top));
    },
    variant: TargetPlatformVariant.only(TargetPlatform.iOS),
  );

  for (final (name, delta) in [
    ('up', const Offset(0, -100)),
    ('down', const Offset(0, 100)),
  ]) {
    testWidgets('otherwise a finger dragging $name leaves the sheet', (
      tester,
    ) async {
      final sheet = await _pump(tester, draggable: false);
      final before = sheet.extent;
      final gesture = await tester.startGesture(
        tester.getCenter(find.text('row 1')),
      );
      await tester.pump();
      for (var i = 0; i < 5; i++) {
        await gesture.moveBy(delta / 5);
        await tester.pump(const Duration(milliseconds: 16));
        expect(sheet.extent, before);
      }
      await gesture.up();
      await tester.pumpAndSettle();
      expect(sheet.extent, before);
    });
  }

  testWidgets('or the drag handle', (tester) async {
    final sheet = await _pump(tester, draggable: false);
    final before = sheet.extent;
    final handle = Offset(_screen.width / 2, _screen.height - before + 12);
    final gesture = await tester.startGesture(handle);
    await tester.pump();
    await gesture.moveBy(const Offset(0, 60));
    await tester.pump(const Duration(milliseconds: 16));
    expect(sheet.extent, before);
    await gesture.up();
    await tester.pumpAndSettle();

    await tester.tapAt(handle);
    await tester.pumpAndSettle();
    expect(sheet.extent, before);
  });

  testWidgets('or a mouse wheel', (tester) async {
    final sheet = await _pump(tester, draggable: false);
    final before = sheet.extent;
    final mouse = TestPointer(1, PointerDeviceKind.mouse);
    await tester.sendEventToBinding(
      mouse.hover(tester.getCenter(find.text('row 1'))),
    );
    await tester.sendEventToBinding(mouse.scroll(const Offset(0, 40)));
    await tester.pumpAndSettle();
    expect(sheet.extent, before);
  });

  testWidgets('the content still scrolls', (tester) async {
    await _pump(tester, draggable: false);
    final before = _rowTop(tester);
    await tester.drag(find.text('row 1'), const Offset(0, -30));
    await tester.pumpAndSettle();
    expect(_rowTop(tester), lessThan(before));
  });

  testWidgets('and the app can still move it', (tester) async {
    final sheet = await _pump(tester, draggable: false);
    final before = sheet.extent;
    sheet.animateTo(_high);
    await tester.pumpAndSettle();
    expect(sheet.extent, greaterThan(before));
  });
}
