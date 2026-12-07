/// Whether a page that draws on the map is the one showing: the map is the page on
/// top's, and one under it leaves the map alone.
library;

import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';

/// A page in [router]'s stack, bottom to top: its key and the location it's at.
typedef StackedPage = ({LocalKey key, String location});

/// The pages [router] shows, bottom to top: a shell's pages are its matches', and a
/// page pushed is at the one location it was pushed with.
List<StackedPage> stackedPages(GoRouter router) =>
    _pages(router.routerDelegate.currentConfiguration.matches);

List<StackedPage> _pages(List<RouteMatchBase> matches) => [
  for (final match in matches)
    if (match is ShellRouteMatch)
      ..._pages(match.matches)
    else
      (key: match.pageKey, location: match.matchedLocation),
];

/// Whether the page of a [State] is covered, as the router's stack of pages has it:
/// a page over it that isn't one of its own, which [own] tells from its location
/// given the page's own. Its own (Trip details over directions, say) are pages it
/// draws the map for, so they don't cover it. Once it's out of the stack, popped or
/// replaced, it's covered for good.
///
/// | Covered | When | Then |
/// |---|---|---|
/// | no | a page that isn't its own is pushed over it or over one of its own, or it leaves the stack | covered: [onChanged] |
/// | yes | every page over it that isn't its own is popped | uncovered: [onChanged] |
///
/// Unlike `RouteAware`, which hears only of the page right over it, it's told of
/// every change to the stack, a page pushed over one of its own included.
class MapCover {
  /// Follows [_router]'s stack for the page keyed [_page], and tells [onChanged] each
  /// time whether it's covered changes.
  MapCover({
    required this._router,
    required this._page,
    required this.own,
    required this.onChanged,
  }) {
    _router.routerDelegate.addListener(_check);
    _covered = _isCovered();
  }

  final GoRouter _router;
  final LocalKey _page;

  /// Whether the page at a location, over this one at [at], is one of its own.
  final bool Function(String location, {required String at}) own;
  final VoidCallback onChanged;

  bool get covered => _covered;
  late bool _covered;
  bool _disposed = false;

  bool _isCovered() {
    final pages = stackedPages(_router);
    final at = pages.indexWhere((p) => p.key == _page);
    if (at < 0) return true;
    final here = pages[at].location;
    return pages.skip(at + 1).any((p) => !own(p.location, at: here));
  }

  void _check() {
    if (_disposed) return;
    final covered = _isCovered();
    if (covered == _covered) return;
    _covered = covered;
    onChanged();
  }

  void dispose() {
    _disposed = true;
    _router.routerDelegate.removeListener(_check);
  }
}

/// The key of [context]'s page, for [MapCover]; null if it isn't a page's.
LocalKey? pageKeyOf(BuildContext context) =>
    switch (ModalRoute.of(context)?.settings) {
      final Page<Object?> page => page.key,
      _ => null,
    };
