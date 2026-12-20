import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoButton;
import 'package:material_ui/material_ui.dart';

import '../ui/adaptive.dart';

/// One of the map's buttons. On iOS just the icon, for [MapButtons] to group on glass;
/// elsewhere a floating action button of its own.
class MapControl extends StatelessWidget {
  const MapControl({
    super.key,
    required this.tooltip,
    required this.icon,
    required this.onPressed,
    this.quarterTurns = 0,
  });

  /// The control's size on iOS: Apple's minimum touch target.
  static const double size = 48;

  final String tooltip;
  final IconData icon;
  final VoidCallback onPressed;

  /// How many quarter turns clockwise the icon is drawn at, for an icon drawn on its
  /// side.
  final int quarterTurns;

  @override
  Widget build(BuildContext context) {
    if (!isCupertinoOf(context)) {
      return FloatingActionButton(
        heroTag: null,
        tooltip: tooltip,
        onPressed: onPressed,
        child: RotatedBox(quarterTurns: quarterTurns, child: Icon(icon)),
      );
    }
    return Semantics(
      button: true,
      label: tooltip,
      excludeSemantics: true,
      onTap: onPressed,
      child: Tooltip(
        message: tooltip,
        child: CupertinoButton(
          padding: EdgeInsets.zero,
          minimumSize: const Size.square(size),
          onPressed: onPressed,
          child: RotatedBox(
            quarterTurns: quarterTurns,
            child: Icon(
              icon,
              size: 22,
              color: Theme.of(context).colorScheme.onSurface,
            ),
          ),
        ),
      ),
    );
  }
}
