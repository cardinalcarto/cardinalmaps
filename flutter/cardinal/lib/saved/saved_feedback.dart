import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../sheet/sheet.dart';
import '../ui/adaptive.dart';
import '../ui/toast.dart';

/// Shows an iOS toast or a floating Material snack bar. On iOS, place
/// feedback clears the title and controls when the card fills the screen.
Future<void> showSheetMessage(
  BuildContext context,
  String message, {
  String? action,
  VoidCallback? onAction,
  double above = 0,
  bool bottomOnFullSheet = false,
}) async {
  var view = SheetScaffold.maybeViewOf(context);
  if (view != null && view.controller.isTransitioning) {
    await SheetScaffold.waitForClosingPages(context);
    if (!context.mounted) return;
    view = SheetScaffold.maybeViewOf(context);
  }
  if (isCupertinoOf(context)) {
    showToast(
      context,
      message,
      action: action,
      onAction: onAction,
      bottom: bottomOnFullSheet && view != null && view.expansion > 0,
    );
    return;
  }
  // A floating snack bar already clears the system navigation area.
  // When the sheet fills the screen, clear only the visible bottom bar.
  double bottom = 0;
  if (view != null) {
    final cover = view.expansion > 0
        ? view.bottomBarCover
        : view.obscured.bottom;
    bottom = math.max(0.0, cover - view.geometry.padding.bottom);
  }
  ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    ..showSnackBar(
      SnackBar(
        content: Text(message),
        behavior: SnackBarBehavior.floating,
        persist: false,
        margin: view == null
            ? null
            : EdgeInsets.fromLTRB(8, 0, 8, bottom + above + 8),
        action: action == null
            ? null
            : SnackBarAction(label: action, onPressed: onAction ?? () {}),
      ),
    );
}
