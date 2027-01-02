import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoIcons, CupertinoSearchTextField;
import 'package:material_ui/material_ui.dart';

import '../ui/adaptive.dart';
import '../ui/theme.dart' show emojiFontFallback;

Future<void> showPlaceLayersSheet(
  BuildContext context,
  WidgetBuilder builder,
) => showModalBottomSheet<void>(
  context: context,
  useRootNavigator: true,
  isScrollControlled: true,
  enableDrag: false,
  constraints: const BoxConstraints.expand(),
  shape: const RoundedRectangleBorder(),
  builder: builder,
);

/// A minus means only some places in the layer are visible.
class CupertinoLayerIndicator extends StatelessWidget {
  const CupertinoLayerIndicator(this.shown, {super.key});

  final bool? shown;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    return Icon(switch (shown) {
      true => CupertinoIcons.checkmark_circle_fill,
      null => CupertinoIcons.minus_circle_fill,
      false => CupertinoIcons.circle,
    }, color: shown == false ? colors.outline : colors.primary);
  }
}

/// Folders have a stable [id]. Places only need their [parent] and a
/// callback for that particular copy. A null [shown] means partially on.
class LayerChoice {
  const LayerChoice({
    this.id,
    this.parent,
    this.icon,
    this.emoji,
    required this.name,
    required this.shown,
    required this.onChanged,
  });

  final Object? id;
  final Object? parent;
  final IconData? icon;
  final String? emoji;
  final String name;
  final bool? shown;
  final ValueChanged<bool> onChanged;
}

typedef _Row = ({LayerChoice item, int depth});

/// The Saved and Shared layers share a picker. Choices arrive in display
/// order, folders before places. Only this sheet owns the filter and folds.
class PlaceLayersSheet extends StatefulWidget {
  const PlaceLayersSheet({
    super.key,
    required this.title,
    required this.empty,
    required this.choices,
  });

  final String title;
  final String empty;
  final List<LayerChoice>? choices;

  @override
  State<PlaceLayersSheet> createState() => _PlaceLayersSheetState();
}

class _PlaceLayersSheetState extends State<PlaceLayersSheet> {
  static const _rowHeight = 48.0;
  // Keep the focused field mounted when the keyboard moves it into the
  // scroll view on short screens.
  final _headerKey = GlobalKey();
  final _filter = TextEditingController();
  final _folders = <Object, LayerChoice>{};
  final _children = <Object?, List<LayerChoice>>{};
  Set<Object>? _expanded;

  void _index() {
    _folders.clear();
    _children.clear();
    if (widget.choices case final choices?) {
      for (final item in choices) {
        if (item.id case final id?) _folders[id] = item;
        (_children[item.parent] ??= []).add(item);
      }
      // Open to the original picks. Keep the user's folds across live edits.
      _expanded ??= {
        for (final entry in _folders.entries)
          if (entry.value.shown == null) entry.key,
      };
    }
  }

  @override
  void initState() {
    super.initState();
    _index();
    _filter.addListener(() => setState(() {}));
  }

  @override
  void didUpdateWidget(PlaceLayersSheet oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.choices != oldWidget.choices) _index();
  }

  @override
  void dispose() {
    _filter.dispose();
    super.dispose();
  }

  String get _query => _filter.text.trim().toLowerCase();

  List<_Row> _rows() {
    final query = _query;
    if (query.isNotEmpty) {
      return [
        for (final item in widget.choices ?? const <LayerChoice>[])
          if (item.name.toLowerCase().contains(query)) (item: item, depth: 0),
      ];
    }
    final rows = <_Row>[];
    final stack = <_Row>[
      for (final item in _children[null]?.reversed ?? const <LayerChoice>[])
        (item: item, depth: 0),
    ];
    while (stack.isNotEmpty) {
      final row = stack.removeLast();
      rows.add(row);
      final id = row.item.id;
      if (id != null && _expanded!.contains(id)) {
        for (final item in _children[id]?.reversed ?? const <LayerChoice>[]) {
          stack.add((item: item, depth: row.depth + 1));
        }
      }
    }
    return rows;
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final rows = _rows();
    return Padding(
      padding: EdgeInsets.only(
        // From the window: a modal sheet takes the status bar out of its media query.
        top: MediaQueryData.fromView(View.of(context)).padding.top,
        bottom: MediaQuery.viewInsetsOf(context).bottom,
      ),
      child: SafeArea(
        top: false,
        child: LayoutBuilder(
          builder: (context, box) {
            // Leave room for the title, filter, and a complete row.
            final compact =
                box.maxHeight <
                120 + 3 * MediaQuery.textScalerOf(context).scale(20);
            final header = _header();
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                if (!compact) header,
                Expanded(
                  child: CustomScrollView(
                    slivers: [
                      if (compact) SliverToBoxAdapter(child: header),
                      if (widget.choices != null &&
                          rows.isEmpty &&
                          _query.isEmpty)
                        SliverToBoxAdapter(
                          child: Padding(
                            padding: const EdgeInsets.all(24),
                            child: Text(
                              widget.empty,
                              textAlign: TextAlign.center,
                              style: theme.textTheme.bodyMedium?.copyWith(
                                color: theme.colorScheme.onSurfaceVariant,
                              ),
                            ),
                          ),
                        )
                      else
                        SliverList.builder(
                          itemCount: rows.length,
                          itemBuilder: (context, index) => _tile(rows[index]),
                        ),
                    ],
                  ),
                ),
              ],
            );
          },
        ),
      ),
    );
  }

  Widget _header() {
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    return Column(
      key: _headerKey,
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (cupertino)
          AppSheetBar(
            title: widget.title,
            onDone: () => Navigator.of(context).pop(),
          )
        else
          Padding(
            padding: const EdgeInsetsDirectional.fromSTEB(16, 4, 4, 4),
            child: Row(
              children: [
                Expanded(
                  child: Text(
                    widget.title,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: theme.textTheme.titleLarge,
                  ),
                ),
                IconButton(
                  tooltip: 'Close',
                  icon: const Icon(Icons.close),
                  onPressed: () => Navigator.of(context).pop(),
                ),
              ],
            ),
          ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
          child: cupertino
              ? CupertinoSearchTextField(
                  controller: _filter,
                  placeholder: 'Filter',
                )
              : TextField(
                  controller: _filter,
                  decoration: const InputDecoration(
                    isDense: true,
                    prefixIcon: Icon(Icons.search),
                    hintText: 'Filter',
                    border: OutlineInputBorder(),
                  ),
                ),
        ),
      ],
    );
  }

  Widget _tile(_Row row) {
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    final item = row.item;
    final filtering = _query.isNotEmpty;
    final state = item.shown;
    void toggle() => item.onChanged(state != true);
    final id = item.id;
    final count = id == null ? 0 : _children[id]?.length ?? 0;
    final expandable = count > 0 && !filtering;
    final open = _expanded!.contains(id);
    // Deeply nested lists must still leave room for a label and a count.
    final indent = math.min(
      row.depth * 16.0,
      MediaQuery.sizeOf(context).width * 0.28,
    );
    final contents = Row(
      children: [
        if (cupertino)
          Padding(
            padding: const EdgeInsets.all(8),
            child: CupertinoLayerIndicator(state),
          )
        else
          ExcludeSemantics(
            child: Checkbox(
              value: state,
              tristate: true,
              visualDensity: VisualDensity.compact,
              onChanged: (_) => toggle(),
            ),
          ),
        const SizedBox(width: 4),
        SizedBox(
          width: 24,
          child: switch (item.emoji) {
            final emoji? => Text(
              emoji,
              textAlign: TextAlign.center,
              maxLines: 1,
              style: const TextStyle(
                fontSize: 18,
                fontFamilyFallback: emojiFontFallback,
              ),
            ),
            null => Icon(
              item.icon ??
                  (id == null
                      ? (cupertino
                            ? CupertinoIcons.placemark
                            : Icons.place_outlined)
                      : (cupertino
                            ? CupertinoIcons.folder
                            : Icons.folder_outlined)),
            ),
          },
        ),
        const SizedBox(width: 12),
        Expanded(
          child: Text(
            filtering ? _path(item) : item.name,
            // The last segment distinguishes otherwise identical paths.
            maxLines: filtering ? null : 1,
            overflow: filtering ? TextOverflow.visible : TextOverflow.ellipsis,
            style: theme.textTheme.bodyLarge,
          ),
        ),
        if (id != null) Text('$count', style: theme.textTheme.bodySmall),
      ],
    );
    return Padding(
      padding: EdgeInsetsDirectional.only(start: 8.0 + indent, end: 16),
      child: Row(
        children: [
          SizedBox(
            width: 32,
            child: !expandable
                ? null
                : IconButton(
                    tooltip: open ? 'Collapse' : 'Expand',
                    visualDensity: VisualDensity.compact,
                    padding: EdgeInsets.zero,
                    icon: Icon(
                      cupertino
                          ? (open
                                ? CupertinoIcons.chevron_down
                                : CupertinoIcons.chevron_right)
                          : (open ? Icons.expand_more : Icons.chevron_right),
                      size: cupertino ? 16 : null,
                    ),
                    onPressed: () => setState(() {
                      if (!_expanded!.remove(id)) _expanded!.add(id!);
                    }),
                  ),
          ),
          Expanded(
            child: Semantics(
              container: true,
              checked: state ?? false,
              mixed: state == null,
              child: InkWell(
                onTap: toggle,
                child: ConstrainedBox(
                  constraints: const BoxConstraints(minHeight: _rowHeight),
                  child: contents,
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }

  String _path(LayerChoice item) {
    final parts = [item.name];
    for (var p = _folders[item.parent]; p != null; p = _folders[p.parent]) {
      parts.add(p.name);
    }
    return parts.reversed.join(' › ');
  }
}
