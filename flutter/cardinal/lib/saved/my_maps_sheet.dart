import 'package:material_ui/material_ui.dart';

import '../routes.dart' show goHomeCollapsed, tabSheetHeader, tabSheetMinimum;
import '../sheet/sheet.dart';

/// Keep the same height when browsing private lists and shared maps. Dragging
/// the whole sheet away goes home with the map unobstructed.
class MyMapsSheet extends StatelessWidget {
  const MyMapsSheet({
    super.key,
    required this.header,
    required this.slivers,
    this.footer,
    this.minimum = tabSheetMinimum,
    this.showsBottomBar = true,
    this.collapsible = true,
  });

  final Widget header;
  final List<Widget> slivers;
  final Widget? footer;
  final SheetAnchor minimum;
  final bool showsBottomBar;
  final bool collapsible;

  @override
  Widget build(BuildContext context) => SheetContent(
    showsBottomBar: showsBottomBar,
    collapsible: collapsible,
    onCollapsed: () => goHomeCollapsed(context),
    keepsHeight: true,
    // An invitation or a notice can arrive over a collapsed Search sheet.
    expandOnReturn: true,
    anchors: [minimum, const SheetAnchor.full()],
    freeRanges: [SheetRange(minimum, const SheetAnchor.full())],
    footer: footer,
    slivers: [
      PinnedHeaderSliver(
        child: SheetBuilder(
          // The sheet already tints the glass. By the time rows can
          // scroll under the header, the sheet is solid.
          builder: (context, sheet, child) {
            final color = sheet.surfaceColor;
            return ColoredBox(
              color: color.a < 1 ? Colors.transparent : color,
              child: child,
            );
          },
          child: SheetSection(id: tabSheetHeader, child: header),
        ),
      ),
      ...slivers,
    ],
  );
}
