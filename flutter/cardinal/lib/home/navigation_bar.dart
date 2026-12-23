import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoButton, CupertinoIcons;
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

import '../offline/offline_scope.dart';
import '../routes.dart';
import '../sheet/sheet.dart';
import '../ui/adaptive.dart';
import '../ui/glass.dart';
import 'app_icons.dart';

/// The bar along the bottom of the app's top-level pages: Saved Places,
/// Explore (iOS and Android), Search, Nearby Transit and Offline Maps.
///
/// On iOS it floats on glass, with the current page tinted on a lens. Elsewhere
/// it uses Material 3's labeled destinations and pill-shaped active indicator. While the
/// sheet is collapsed no page is current, and tapping the page under it brings the
/// sheet back. Search, Explore and Nearby Transit stay collapsed; Saved and Offline, pulled
/// down out of sight, leave for Search, collapsed ([goHomeCollapsed]).
class AppNavigationBar extends StatelessWidget {
  const AppNavigationBar({super.key});

  /// Height above the system navigation area.
  static double heightOf(BuildContext context) =>
      isCupertinoOf(context) ? 56 : materialHeight;

  static const double materialHeight = 80;

  /// Goes to [tab]'s top-level page. Tapped on its own page, it brings back the sheet
  /// if it's collapsed, and otherwise, for Search, starts searching.
  static void _go(BuildContext context, _Tab tab) {
    final router = GoRouter.of(context);
    final sheet = SheetScaffold.controllerOf(context);
    final path = router.state.uri.path;
    final tabs = _tabsOf(context);
    if (sheet.isCollapsed && tabs[_currentTab(path, tabs)] == tab) {
      sheet.expand();
    } else if (tab.location == '/' && path == '/') {
      searchRequests.value++;
    } else {
      router.go(tab.location);
    }
  }

  @override
  Widget build(BuildContext context) {
    final updates = context
        .dependOnInheritedWidgetOfExactType<OfflineScope>()
        ?.updates;
    Widget bar() => isCupertinoOf(context)
        ? _GlassTabBar(updates?.available ?? false)
        : _MaterialBar(updates?.available ?? false);
    if (updates == null) return bar();
    return ListenableBuilder(listenable: updates, builder: (_, _) => bar());
  }
}

/// A top-level page of the bar: its visible [label] and Material [tooltip].
typedef _Tab = ({IconData icon, String label, String tooltip, String location});

List<_Tab> _tabsOf(BuildContext context) => [
  (
    icon: AppIcons.saved,
    label: 'Saved',
    tooltip: 'Saved places',
    location: '/saved',
  ),
  if (Theme.of(context).platform == TargetPlatform.iOS ||
      Theme.of(context).platform == TargetPlatform.android)
    (
      icon: isCupertinoOf(context)
          ? CupertinoIcons.compass
          : Icons.explore_outlined,
      label: 'Explore',
      tooltip: 'Explore',
      location: '/explore',
    ),
  (icon: AppIcons.search, label: 'Search', tooltip: 'Search', location: '/'),
  (
    icon: AppIcons.transit,
    label: 'Transit',
    tooltip: 'Nearby transit',
    location: '/transit',
  ),
  (
    icon: AppIcons.offline,
    label: 'Offline',
    tooltip: 'Offline maps',
    location: '/offline',
  ),
];

/// Which of [_tabsOf] [path] is on: Search, the home page, for any path of its own.
int _currentTab(String path, List<_Tab> tabs) {
  final i = tabs.indexWhere(
    (t) => t.location != '/' && path.startsWith(t.location),
  );
  return i == -1 ? tabs.indexWhere((t) => t.location == '/') : i;
}

/// Builds [builder] with which of [_tabsOf] is selected: the one the router's on, or none
/// while the sheet is collapsed or returning home collapsed.
class _SelectedTab extends StatelessWidget {
  const _SelectedTab({required this.builder});

  final Widget Function(BuildContext context, int? selected) builder;

  @override
  Widget build(BuildContext context) {
    final router = GoRouter.of(context);
    final sheet = SheetScaffold.controllerOf(context);
    return ListenableBuilder(
      listenable: Listenable.merge([router.routerDelegate, sheet.collapsed]),
      builder: (context, _) => builder(
        context,
        // The sheet leaves its resting anchor during a page transition, even
        // when it stays out of sight the whole way home.
        sheet.isCollapsed || sheet.arrivingCollapsed
            ? null
            : _currentTab(
                router.routerDelegate.currentConfiguration.uri.path,
                _tabsOf(context),
              ),
      ),
    );
  }
}

const _updateLabel = 'Offline maps, update available';

Widget _tabIcon(
  _Tab tab,
  bool update, {
  required double size,
  required Color color,
}) {
  final icon = Icon(tab.icon, size: size, color: color);
  if (!update || tab.icon != AppIcons.offline) return icon;
  return Center(
    child: Semantics(
      label: _updateLabel,
      child: Badge(
        key: const ValueKey('offlineUpdateDot'),
        backgroundColor: const Color(0xFFFF3B30),
        smallSize: 8,
        child: icon,
      ),
    ),
  );
}

class _MaterialBar extends StatelessWidget {
  const _MaterialBar(this.update);
  final bool update;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    // NavigationBar requires a selected index, but a collapsed sheet has none.
    return Material(
      color: colors.surfaceContainer,
      child: SafeArea(
        top: false,
        child: _SelectedTab(
          builder: (context, selected) => Row(
            children: [
              for (final (i, tab) in _tabsOf(context).indexed)
                Expanded(
                  child: Semantics(
                    selected: i == selected,
                    button: true,
                    child: Tooltip(
                      message: tab.tooltip,
                      child: InkWell(
                        onTap: () => AppNavigationBar._go(context, tab),
                        child: Center(
                          child: Column(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              AnimatedContainer(
                                duration: const Duration(milliseconds: 200),
                                width: 64,
                                height: 32,
                                decoration: ShapeDecoration(
                                  shape: const StadiumBorder(),
                                  color: i == selected
                                      ? colors.secondaryContainer
                                      : Colors.transparent,
                                ),
                                child: _tabIcon(
                                  tab,
                                  update,
                                  size: 24,
                                  color: i == selected
                                      ? colors.onSecondaryContainer
                                      : colors.onSurfaceVariant,
                                ),
                              ),
                              const SizedBox(height: 4),
                              MediaQuery.withClampedTextScaling(
                                maxScaleFactor: 1.3,
                                child: Text(
                                  tab.label,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: theme.textTheme.labelMedium?.copyWith(
                                    color: i == selected
                                        ? colors.onSurface
                                        : colors.onSurfaceVariant,
                                  ),
                                ),
                              ),
                            ],
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The iOS bar: a glass capsule of the pages, floating over the bottom of the sheet,
/// with the current one on a lens.
class _GlassTabBar extends StatelessWidget {
  const _GlassTabBar(this.update);
  final bool update;

  static const double _height = 60;

  @override
  Widget build(BuildContext context) {
    return _SelectedTab(
      builder: (context, current) {
        return Padding(
          // Low, into the home indicator's margin, as iOS floats its tab bars.
          padding: const EdgeInsets.fromLTRB(16, 10, 16, 0),
          child: Align(
            alignment: Alignment.topCenter,
            child: SizedBox(
              height: _height,
              child: AppGlassLayer(
                child: GlassSurface(
                  radius: _height / 2,
                  floating: true,
                  child: Padding(
                    padding: const EdgeInsets.all(4),
                    child: Stack(
                      fit: StackFit.expand,
                      children: [
                        if (current != null) _TabLens(index: current),
                        Row(
                          children: [
                            for (final (i, tab) in _tabsOf(context).indexed)
                              Expanded(
                                child: _TabItem(
                                  tab: tab,
                                  selected: i == current,
                                  update:
                                      update && tab.icon == AppIcons.offline,
                                ),
                              ),
                          ],
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ),
        );
      },
    );
  }
}

/// A single highlight moves behind the buttons without moving their hit
/// targets. While collapsed there is no selection to animate from.
class _TabLens extends StatelessWidget {
  const _TabLens({required this.index});

  final int index;

  @override
  Widget build(BuildContext context) {
    final reduceMotion =
        MediaQuery.disableAnimationsOf(context) ||
        View.of(context).platformDispatcher.accessibilityFeatures.reduceMotion;
    final count = _tabsOf(context).length;
    return AnimatedAlign(
      alignment: AlignmentDirectional(2 * index / (count - 1) - 1, 0),
      duration: reduceMotion
          ? Duration.zero
          : const Duration(milliseconds: 220),
      curve: Curves.easeOutCubic,
      child: FractionallySizedBox(
        widthFactor: 1 / count,
        heightFactor: 1,
        child: DecoratedBox(
          decoration: ShapeDecoration(
            shape: const StadiumBorder(),
            color: Theme.of(context).colorScheme.primary
                .withValues(alpha: 0.14),
          ),
        ),
      ),
    );
  }
}

class _TabItem extends StatelessWidget {
  const _TabItem({
    required this.tab,
    required this.selected,
    required this.update,
  });
  final bool update;

  final _Tab tab;
  final bool selected;

  /// The most the system's text scale enlarges a label, as the platforms' own bars
  /// stop their labels growing, and as the directions tabs do: the bar is a fixed
  /// height, and the label is under its icon.
  static const double _maxTextScale = 1.3;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final color = selected
        ? theme.colorScheme.primary
        : theme.colorScheme.onSurface;
    void open() => AppNavigationBar._go(context, tab);
    return Semantics(
      button: true,
      selected: selected,
      onTap: open,
      label: update ? _updateLabel : tab.label,
      excludeSemantics: true,
      child: CupertinoButton(
        padding: EdgeInsets.zero,
        minimumSize: Size.zero,
        pressedOpacity: 0.6,
        onPressed: open,
        child: SizedBox.expand(
          child: Column(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              _tabIcon(tab, update, size: 22, color: color),
              const SizedBox(height: 2),
              MediaQuery.withClampedTextScaling(
                maxScaleFactor: _maxTextScale,
                child: Text(
                  tab.label,
                  maxLines: 1,
                  style: theme.textTheme.labelSmall?.copyWith(color: color),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
