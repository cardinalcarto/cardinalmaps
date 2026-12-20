import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../sheet/sheet.dart';
import '../ui/adaptive.dart';
import '../ui/toast.dart';

/// Shows [message] as an iOS toast or a Material snack bar. Place feedback
/// ([aboveSheet] false) avoids covering its actions when peeking and its
/// title and controls when full.
void showSheetMessage(
  BuildContext context,
  String message, {
  String? action,
  VoidCallback? onAction,
  double above = 0,
  bool aboveSheet = true,
}) {
  final view = SheetScaffold.maybeViewOf(context);
  if (isCupertinoOf(context)) {
    showToast(
      context,
      message,
      action: action,
      onAction: onAction,
      bottom: !aboveSheet && view != null && view.expansion > 0,
    );
    return;
  }
  final double bottom;
  if (view == null) {
    bottom = MediaQuery.viewPaddingOf(context).bottom;
  } else if (!aboveSheet) {
    // Leave room for the place actions, and the navigation bar on return.
    // A floating snackbar already clears the system navigation area.
    bottom = SheetScaffold.bottomBarHeightOf(context);
  } else {
    final geometry = view.geometry;
    final full = view.extent >= geometry.maxExtent - 1;
    // Above the sheet, or the bottom bar when the sheet's under it or covers it all.
    bottom = full
        ? geometry.padding.bottom + SheetScaffold.bottomBarHeightOf(context)
        : math.max(view.extent, view.bottomBarCover);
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
