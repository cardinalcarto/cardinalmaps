import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../map/buttons.dart';
import '../map/map_control.dart';
import '../sheet/sheet.dart';
import '../ui/adaptive.dart';
import '../ui/glass.dart';
import '../ui/symbols.dart';
import 'settings_page.dart';

/// The app's picture in a circle at the top start corner of the map, opening Settings:
/// on glass on iOS as the map's other controls are, on an opaque disc elsewhere. It
/// fades with them as the sheet rises ([FadesWithSheet]), and sits clear of the status
/// bar, the start edge's inset, and the sheet while it's docked along that edge.
class SettingsButton extends StatelessWidget {
  const SettingsButton({super.key});

  static const _picture = 'assets/icon/icon_foreground.png';

  @override
  Widget build(BuildContext context) {
    final padding = MediaQuery.paddingOf(context);
    return SheetBuilder(
      child: _button(context),
      builder: (context, sheet, child) {
        final docked = sheet.geometry.placement == SheetPlacement.docked;
        return Stack(
          children: [
            PositionedDirectional(
              top: 16 + padding.top,
              start: 16 + (docked ? sheet.obscured.left : padding.left),
              child: FadesWithSheet(sheet: sheet, child: child!),
            ),
          ],
        );
      },
    );
  }

  Widget _button(BuildContext context) {
    const size = MapControl.size;
    final ratio = MediaQuery.devicePixelRatioOf(context);
    // The adaptive icon's foreground, which is drawn to sit in a circle, a little larger
    // than the launcher shows it.
    final picture = ClipOval(
      child: Transform.scale(
        scale: 1.1,
        child: Image.asset(
          _picture,
          excludeFromSemantics: true,
          width: size,
          height: size,
          cacheWidth: (size * ratio).round(),
          filterQuality: FilterQuality.medium,
        ),
      ),
    );
    void open() => context.push(settingsLocation);
    final cupertino = isCupertinoOf(context);
    final colors = Theme.of(context).colorScheme;
    final button = Stack(
      alignment: AlignmentDirectional.bottomEnd,
      children: [
        if (cupertino)
          AppGlassLayer(
            tintAmount: 0.8,
            child: GlassSurface(
              radius: size / 2,
              floating: true,
              child: SizedBox.square(dimension: size, child: picture),
            ),
          )
        else
          Material(
            color: colors.surface,
            shape: const CircleBorder(),
            elevation: 6,
            child: picture,
          ),
        DecoratedBox(
          decoration: BoxDecoration(
            color: colors.surface,
            shape: BoxShape.circle,
          ),
          child: Padding(
            padding: const EdgeInsets.all(2),
            child: Icon(
              AppSymbols.of(context).settings,
              size: 17,
              color: colors.onSurface,
            ),
          ),
        ),
        // Keep the full badge tappable beyond the circular Material's edge.
        if (!cupertino)
          Positioned.fill(
            child: Material(
              type: MaterialType.transparency,
              child: InkWell(customBorder: const CircleBorder(), onTap: open),
            ),
          ),
      ],
    );
    if (cupertino) {
      return Semantics(
        label: 'Settings',
        button: true,
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: open,
          child: button,
        ),
      );
    }
    return Tooltip(message: 'Settings', child: button);
  }
}
