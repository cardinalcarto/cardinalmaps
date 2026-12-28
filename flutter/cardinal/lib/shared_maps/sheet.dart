import 'dart:async';

import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../navigation/navigation_scope.dart';
import '../saved/my_maps_sheet.dart';
import '../sheet/sheet.dart';

const sharedMapsLocation = '/saved/shared';

String sharedMapLocation(String id, {String? list}) =>
    '$sharedMapsLocation/map/${Uri.encodeComponent(id)}'
    '${list == null ? '' : '/list/${Uri.encodeComponent(list)}'}';

/// A shared map page that can finish a write while another sheet covers it.
/// When used as a short-lived route argument (e.g. an invitation), discard
/// the argument on restoration so no link fragment is ever serialized.
class SharedScreen extends StatefulWidget {
  const SharedScreen(this.child, {super.key});
  final Widget? child;
  Object? toJson() => null;

  @override
  State<SharedScreen> createState() => _SharedScreenState();
}

Future<T?> openScreen<T>(BuildContext context, Widget child) =>
    context.push<T>('$sharedMapsLocation/action', extra: SharedScreen(child));

/// External invitations and notice alerts can arrive while Settings covers
/// the map. Reveal the existing sheet navigator before pushing, otherwise
/// the router would mount a second map and attach its route observer twice.
Future<void> openSharedSheetFromOutside(
  NavigatorState root,
  Widget child, {
  required bool Function() stillWanted,
}) async {
  while (root.mounted && stillWanted()) {
    // Navigation must stay current to handle a trip ending externally.
    // This covers both directions and Go, even with Settings on top.
    final screen = NavigationScope.maybeOf(root.context)?.screen;
    if (screen != null && screen.shown) {
      final hidden = Completer<void>();
      void changed() {
        if (screen.shown) return;
        screen.removeListener(changed);
        hidden.complete();
      }

      screen.addListener(changed);
      await hidden.future;
      continue;
    }
    final router = GoRouter.of(root.context);
    final stack = router.routerDelegate.currentConfiguration.matches;
    final reveal =
        stack.firstOrNull is ShellRouteMatch && stack.last is! ShellRouteMatch;
    // Never dismiss an in-progress recording, dialog or other pageless
    // route. Wait for its owner and check for a newer invitation again.
    Future<Object?>? covering;
    root.popUntil((route) {
      if (route.isFirst) return true;
      if (route.settings is Page) return !reveal;
      covering = route.popped;
      return true;
    });
    if (covering != null) {
      await covering;
      continue;
    }
    unawaited(openScreen<void>(root.context, child));
    return;
  }
}

final sharedActionRoute = GoRoute(
  path: 'action',
  pageBuilder: (context, state) => SheetPage<Object?>(
    key: state.pageKey,
    child: switch (state.extra) {
      final SharedScreen action => action,
      _ => const SharedScreen(null),
    },
  ),
);

/// A tap on the map can push a place while a write is in progress. Never
/// pop that newer route. A completed form should close when uncovered.
void finishSharedSheet(BuildContext context, [bool? result]) {
  if (ModalRoute.isCurrentOf(context) == true) {
    Navigator.pop(context, result);
  } else {
    context.findAncestorStateOfType<_SharedScreenState>()?.finishOnReturn(
      result,
    );
  }
}

class _SharedScreenState extends State<SharedScreen> {
  bool _finished = false;
  bool? _result;

  void finishOnReturn(bool? result) {
    setState(() {
      _finished = true;
      _result = result;
    });
  }

  @override
  Widget build(BuildContext context) {
    // A restored route has no action, since its arguments were discarded.
    if (_finished || widget.child == null) {
      final route = ModalRoute.of(context)!;
      if (route.isCurrent) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted && route.isCurrent) Navigator.pop(context, _result);
        });
      }
    }
    return widget.child ?? const SizedBox.shrink();
  }
}

/// Shared maps use the same scrollable sheet, height and collapse behavior
/// as private lists. The header stays in reach at any scroll position.
class SharedSheet extends StatelessWidget {
  const SharedSheet({
    super.key,
    required this.title,
    this.subtitle,
    this.leading = const BackButton(),
    this.actions = const [],
    this.footer,
    this.preview,
    this.slivers = const [],
  });

  final String title;
  final String? subtitle;
  final Widget leading;
  final List<Widget> actions;
  final Widget? footer;
  final List<Widget> slivers;

  /// Size a form or review to include these controls above the bar. Regular
  /// lists keep the same height all the way through the folder hierarchy.
  final Widget? preview;
  static const _preview = 'shared-sheet-preview';

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final largeText = MediaQuery.textScalerOf(context).scale(14) > 18;
    final geometry = SheetScaffold.viewOf(context).geometry;
    // On a short display the bar alone can fill a 40% sheet. Leave
    // room for the header and a row, including a separate large title.
    final minHeight =
        geometry.handleHeight +
        geometry.padding.bottom +
        SheetScaffold.bottomBarHeightOf(context) +
        (largeText ? 260 : 160);
    final heading = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        Semantics(
          header: true,
          child: Text(
            title,
            maxLines: 2,
            overflow: TextOverflow.ellipsis,
            style: theme.textTheme.titleLarge,
          ),
        ),
        if (subtitle case final detail?)
          Text(
            detail,
            maxLines: largeText ? 2 : 1,
            overflow: TextOverflow.ellipsis,
            style: theme.textTheme.bodySmall?.copyWith(
              color: theme.colorScheme.onSurfaceVariant,
            ),
          ),
      ],
    );
    // On short displays a fixed footer can obscure the entire review.
    // Let the action follow the choices in the scrollable content.
    final inlineFooter = largeText || geometry.maxExtent < 600;
    return MyMapsSheet(
      minimum: preview == null
          ? SheetAnchor.fraction(
              (minHeight / geometry.maxExtent).clamp(.4, 1.0),
            )
          : const SheetAnchor.section(_preview),
      header: Padding(
        padding: const EdgeInsetsDirectional.fromSTEB(4, 4, 8, 4),
        child: Row(
          children: [
            leading,
            if (largeText)
              const Spacer()
            else
              Expanded(
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 4),
                  child: heading,
                ),
              ),
            ...actions,
          ],
        ),
      ),
      footer: inlineFooter ? null : footer,
      slivers: [
        // Let a large heading scroll away, keeping the actions available
        // even in landscape with the keyboard open.
        if (largeText)
          SliverToBoxAdapter(
            child: Padding(
              padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
              child: heading,
            ),
          ),
        if (preview case final content?)
          SliverToBoxAdapter(
            child: SheetSection(id: _preview, child: content),
          ),
        ...slivers,
        if (inlineFooter && footer != null) SliverToBoxAdapter(child: footer),
      ],
    );
  }
}

/// Bring the fields above the keyboard, including when the sheet started
/// at a glance or is docked beside the map in landscape.
void expandForEditing(BuildContext context) {
  final sheet = SheetScaffold.controllerOf(context);
  if (!sheet.isAtMax) sheet.animateTo(const SheetAnchor.full());
}

class SharedSheetMessage extends StatelessWidget {
  const SharedSheetMessage(this.text, {super.key});
  final String text;

  @override
  Widget build(BuildContext context) => SliverToBoxAdapter(
    child: Padding(
      padding: const EdgeInsets.all(24),
      child: Text(text, textAlign: TextAlign.center),
    ),
  );
}
