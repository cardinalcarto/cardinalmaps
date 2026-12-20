import 'dart:async';

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoActivityIndicator, CupertinoIcons;
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';

import '../geocoder/search_index.dart';
import '../routes.dart';
import '../map/map.dart';
import '../sheet/sheet.dart';
import '../ui/adaptive.dart';
import '../ui/symbols.dart';
import 'download_row.dart';
import 'downloads/database.dart';
import 'downloads/engine.dart';
import 'drawing/area_layer.dart';
import 'format.dart';
import 'geocoder_models.dart';
import 'offline_mode_tile.dart';
import 'offline_scope.dart';
import 'release_updates.dart';
import 'traffic_controls.dart';

/// Where drawing an area to download starts, over the Offline tab.
const downloadAreaLocation = '/offline/download';

/// The Offline tab: the areas downloaded, and Download an area.
///
/// | Downloads | Shows |
/// |---|---|
/// | not in this build | that they aren't available |
/// | opening | the title alone |
/// | no areas | what downloading is for, and Download an area |
/// | areas | each with its state, and Download an area in the header |
///
/// Each area is downloading (with its progress), finishing, indexing for offline search
/// (ready, but search can't find places in it yet), ready, failed to download or to index
/// (each with Retry), or being deleted. Deleting one asks first: from its menu on Android, by swiping it
/// on iOS. Tapping one shows its bounds on the map, framed above the sheet, until it's
/// tapped again, Download an area is tapped, it's deleted, or the tab is left.
///
/// Pulled down out of sight, the sheet leaves for home, collapsed there too
/// ([goHomeCollapsed]).
class OfflinePage extends StatefulWidget {
  const OfflinePage({super.key});

  @override
  State<OfflinePage> createState() => _OfflinePageState();
}

class _OfflinePageState extends State<OfflinePage> {
  static const _content = #offlineContent;

  /// Downloads, once open: null until then, and [_none] if this build has none.
  OfflineDownloads? _downloads;
  bool _none = false;
  bool _opening = false;
  StreamSubscription<List<RegionProgress>>? _watch;
  List<RegionProgress>? _areas;

  /// Offline search's index, once open, for which ready areas it's still being made.
  SearchIndex? _search;

  /// Stands in for [_search]'s pending and failed areas until it's open, or in a build
  /// without it.
  final _noAreas = ValueNotifier<Set<int>>(const {});

  /// Areas swiped away on iOS, gone from the list before downloads say so.
  final _dismissed = <int>{};

  late SparkleMapController _map;

  /// The area whose bounds the map shows.
  int? _shown;

  /// Space kept around a shown area, in logical pixels, as around a place.
  static const _margin = 48.0;

  /// How close the map zooms in on a small area.
  static const _maxZoom = 16.0;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _map = MapScope.of(context);
    if (_opening) return;
    _opening = true;
    final scope = OfflineScope.of(context);
    unawaited(_open(scope.downloads));
    if (scope.search case final search?) unawaited(_openSearch(search));
  }

  Future<void> _openSearch(Future<SearchIndex?> opening) async {
    final search = await opening;
    if (search == null || !mounted) return;
    setState(() => _search = search);
  }

  Future<void> _open(Future<OfflineDownloads?> opening) async {
    final downloads = await opening;
    if (!mounted) return;
    if (downloads == null) {
      setState(() => _none = true);
      return;
    }
    _downloads = downloads;
    _watch = downloads.watch().listen((regions) {
      if (!mounted) return;
      setState(() {
        _areas = [
          for (final r in regions)
            if (r.kind == RegionKind.explicit && !_dismissed.contains(r.id)) r,
        ];
      });
      if (_shown case final shown? when !_areas!.any((a) => a.id == shown)) {
        _hide();
      }
    });
  }

  @override
  void dispose() {
    _watch?.cancel();
    _noAreas.dispose();
    _clearMap();
    super.dispose();
  }

  /// Shows [area]'s bounds on the map, or stops if they're shown.
  void _toggle(RegionProgress area) {
    final polygon = area.polygon;
    if (polygon == null) return;
    if (_shown == area.id) {
      _hide();
      return;
    }
    setState(() => _shown = area.id);
    showArea(_map, polygon);
    final b = polygon.bounds;
    _map.setSubject(
      west: b.west,
      south: b.south,
      east: b.east,
      north: b.north,
      maxZoom: _maxZoom,
      margin: _margin,
    );
  }

  void _hide() {
    if (_shown == null) return;
    _clearMap();
    setState(() => _shown = null);
  }

  /// Takes the shown area off the map, and lets the camera go of it where it is.
  void _clearMap() {
    if (_shown == null) return;
    showArea(_map, null);
    _map.clearSubject();
  }

  void _download() {
    // Drawing uses the same layer.
    _hide();
    unawaited(context.push<void>(downloadAreaLocation));
  }

  /// Asks whether to delete [area], and deletes it if so; true if it's going.
  Future<bool> _delete(RegionProgress area) async {
    final name = _name(area);
    final delete = await showAppDialog<bool>(
      context: context,
      title: 'Delete “$name”?',
      message: 'Its maps and directions will be removed from this device.',
      actions: const [
        AppDialogAction(label: 'Cancel', value: false),
        AppDialogAction(label: 'Delete', value: true, isDestructive: true),
      ],
    );
    if (delete != true || !mounted) return false;
    if (_shown == area.id) _hide();
    setState(() {
      _dismissed.add(area.id);
      _areas = _areas?.where((a) => a.id != area.id).toList();
    });
    unawaited(_downloads!.delete(area.id));
    return true;
  }

  String _name(RegionProgress area) =>
      area.name ?? defaultAreaName(context, area.createdAt);

  @override
  Widget build(BuildContext context) {
    final areas = _areas;
    final updates = OfflineScope.of(context).updates;
    return SheetContent(
      showsBottomBar: true,
      collapsible: true,
      // Pulled down out of sight, it leaves for home.
      onCollapsed: () => goHomeCollapsed(context),
      anchors: const [SheetAnchor.section(_content)],
      slivers: [
        SliverToBoxAdapter(
          child: SheetSection(
            id: _content,
            // The sheet follows as areas come and go, rather than jumping.
            child: AnimatedSize(
              duration: const Duration(milliseconds: 250),
              curve: Curves.easeOutCubic,
              alignment: Alignment.topCenter,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  _Header(
                    onDownload: areas == null || areas.isEmpty
                        ? null
                        : _download,
                  ),
                  if (areas != null && areas.isNotEmpty && updates != null)
                    _UpdateAreas(updates: updates, areas: areas),
                  if (_none)
                    const _Unavailable()
                  else if (areas != null && areas.isEmpty)
                    _Empty(onDownload: _download)
                  else if (areas != null)
                    ListenableBuilder(
                      listenable: Listenable.merge([
                        _search?.pending ?? _noAreas,
                        _search?.failed ?? _noAreas,
                      ]),
                      builder: (context, _) => Padding(
                        padding: const EdgeInsets.only(bottom: 8),
                        child: AppListSection(
                          children: [
                            for (final area in areas)
                              _AreaRow(
                                key: ValueKey(area.id),
                                area: area,
                                index: switch (_search) {
                                  final s?
                                      when s.failed.value.contains(area.id) =>
                                    _Index.failed,
                                  final s?
                                      when s.pending.value.contains(area.id) =>
                                    _Index.pending,
                                  _ => _Index.done,
                                },
                                name: _name(area),
                                shown: _shown == area.id,
                                onTap: () => _toggle(area),
                                onRetry: () =>
                                    unawaited(_downloads!.retry(area.id)),
                                onRetryIndex: () => _search?.retry(),
                                onDelete: () => _delete(area),
                              ),
                          ],
                        ),
                      ),
                    ),
                  const GeocoderModelsRow(),
                  const OfflineModeSection(),
                ],
              ),
            ),
          ),
        ),
      ],
    );
  }
}

class _UpdateAreas extends StatelessWidget {
  const _UpdateAreas({required this.updates, required this.areas});

  final ReleaseUpdates updates;
  final List<RegionProgress> areas;

  Future<void> _confirm(BuildContext context) async {
    final accepted = await showAppDialog<bool>(
      context: context,
      title: 'Update all offline maps?',
      message:
          'Your areas will be unavailable offline while they download again. '
          'This may use a lot of data. You can wait until you’re on Wi-Fi and plugged in.',
      actions: const [
        AppDialogAction(label: 'Later', value: false),
        AppDialogAction(label: 'Update now', value: true, isDefault: true),
      ],
    );
    if (accepted == true) await updates.update();
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: updates,
    builder: (context, _) {
      if (!updates.available) return const SizedBox.shrink();
      final busy = areas.any(
        (area) =>
            area.state != RegionState.ready && area.state != RegionState.failed,
      );
      final canUpdate = updates.online && !busy && !updates.preparing;
      return Padding(
        padding: const EdgeInsets.only(bottom: 8),
        child: AppListSection(
          children: [
            DownloadRow(
              leading: Icon(
                _icon(context, Icons.update, CupertinoIcons.arrow_clockwise),
                color: Theme.of(context).colorScheme.primary,
              ),
              title: updates.preparing
                  ? 'Preparing update…'
                  : 'Update available',
              status: updates.preparing
                  ? 'Checking downloads and storage…'
                  : !updates.online
                  ? 'Turn off offline mode to update your areas.'
                  : busy
                  ? 'Wait for current downloads to finish.'
                  : updates.error ??
                        'Update all areas together when you’re ready.',
              failed: canUpdate && updates.error != null,
              showProgress: updates.preparing,
              trailing: canUpdate
                  ? AppButton(
                      label: 'Update all',
                      kind: AppButtonKind.tinted,
                      onPressed: () => unawaited(_confirm(context)),
                    )
                  : null,
            ),
          ],
        ),
      );
    },
  );
}

class _Header extends StatelessWidget {
  const _Header({required this.onDownload});

  /// Null leaves the button out: the empty page has its own.
  final VoidCallback? onDownload;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsetsDirectional.only(
      start: 20,
      end: 12,
      top: 4,
      bottom: 8,
    ),
    child: ConstrainedBox(
      constraints: const BoxConstraints(minHeight: 48),
      child: Wrap(
        alignment: WrapAlignment.spaceBetween,
        runAlignment: WrapAlignment.center,
        crossAxisAlignment: WrapCrossAlignment.center,
        spacing: 8,
        runSpacing: 8,
        children: [
          Semantics(
            header: true,
            child: Text(
              'Offline maps',
              style: isCupertinoOf(context)
                  ? Theme.of(context).textTheme.headlineSmall
                  : Theme.of(context).textTheme.titleLarge,
            ),
          ),
          if (onDownload case final onDownload?)
            _DownloadAreaButton(onDownload: onDownload, inHeader: true),
        ],
      ),
    ),
  );
}

class _DownloadAreaButton extends StatelessWidget {
  const _DownloadAreaButton({required this.onDownload, this.inHeader = false});

  final VoidCallback onDownload;
  final bool inHeader;

  @override
  Widget build(BuildContext context) => LayoutBuilder(
    builder: (context, constraints) {
      // The iOS button with an icon ellipsizes its label. Let the label use
      // the full button and wrap when there isn't room for both.
      final showIcon =
          constraints.maxWidth >=
          56 + 9 * MediaQuery.textScalerOf(context).scale(17);
      final button = AppButton(
        kind: inHeader ? AppButtonKind.tinted : AppButtonKind.filled,
        icon: !showIcon
            ? null
            : inHeader
            ? AppSymbols.of(context).add
            : _icon(context, Icons.download, CupertinoIcons.arrow_down),
        label: 'Download an area',
        onPressed: onDownload,
      );
      if (showIcon || isCupertinoOf(context)) return button;
      // A tall stadium-shaped button cuts across the ends of wrapped lines.
      return FilledButtonTheme(
        data: FilledButtonThemeData(
          style: FilledButton.styleFrom(
            shape: RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(20),
            ),
            padding: const EdgeInsets.symmetric(horizontal: 20, vertical: 12),
          ),
        ),
        child: button,
      );
    },
  );
}

class _Empty extends StatelessWidget {
  const _Empty({required this.onDownload});

  final VoidCallback onDownload;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            'Download an area to see its map and get directions there without '
            'a connection.',
            style: theme.textTheme.bodyMedium?.copyWith(
              color: theme.colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 16),
          _DownloadAreaButton(onDownload: onDownload),
        ],
      ),
    );
  }
}

class _Unavailable extends StatelessWidget {
  const _Unavailable();

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final muted = theme.colorScheme.onSurfaceVariant;
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
      child: Row(
        children: [
          Icon(
            _icon(context, Icons.cloud_off_outlined, CupertinoIcons.cloud),
            size: 20,
            color: muted,
          ),
          const SizedBox(width: 12),
          Expanded(
            child: Text(
              "Offline downloads aren't available in this build.",
              style: theme.textTheme.bodyMedium?.copyWith(color: muted),
            ),
          ),
        ],
      ),
    );
  }
}

/// Offline mode and the controls for historical traffic and live transit.
class OfflineModeSection extends StatelessWidget {
  const OfflineModeSection({super.key});

  @override
  Widget build(BuildContext context) {
    final color = isCupertinoOf(context)
        ? Theme.of(context).colorScheme.primary
        : Theme.of(context).colorScheme.onSurfaceVariant;
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: AppListSection(
        children: [
          OfflineModeTile(
            leading: Icon(
              _icon(context, Icons.cloud_off_outlined, CupertinoIcons.cloud),
              color: color,
            ),
          ),
          if (OfflineScope.of(context).traffic case final traffic?)
            HistoricalTrafficTile(
              traffic: traffic,
              leading: Icon(
                _icon(
                  context,
                  Icons.directions_car_outlined,
                  CupertinoIcons.car,
                ),
                color: color,
              ),
            ),
          LiveTransitTile(
            leading: Icon(
              _icon(context, Icons.directions_bus_outlined, CupertinoIcons.bus),
              color: color,
            ),
          ),
        ],
      ),
    );
  }
}

/// A downloaded area: its name, its state, and how big it is and when it was started.
class _AreaRow extends StatelessWidget {
  const _AreaRow({
    super.key,
    required this.area,
    required this.index,
    required this.name,
    required this.shown,
    required this.onTap,
    required this.onRetry,
    required this.onRetryIndex,
    required this.onDelete,
  });

  final RegionProgress area;

  /// Where offline search's index is with it, once it's ready.
  final _Index index;
  final String name;

  /// Whether the map shows its bounds.
  final bool shown;

  /// Shows its bounds, or stops.
  final VoidCallback onTap;
  final VoidCallback onRetry;

  /// Tries again to make offline search's index, after it failed.
  final VoidCallback onRetryIndex;

  /// Asks, then deletes; true if it's going.
  final Future<bool> Function() onDelete;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    final colors = theme.colorScheme;
    final area = this.area;
    final ready = area.state == RegionState.ready;
    final indexFailed = ready && index == _Index.failed;
    final failed = area.state == RegionState.failed || indexFailed;
    final deleting = area.state == RegionState.deleting;
    final date = areaDate(context, area.createdAt);
    final (String status, double? progress, bool bar) = switch (area.state) {
      RegionState.planned || RegionState.downloading => (
        area.bytesTotal > 0
            ? 'Downloading · ${formatBytes(area.bytesDone)} of '
                  '${formatBytes(area.bytesTotal)}'
            : 'Downloading…',
        area.bytesTotal > 0 ? area.bytesDone / area.bytesTotal : null,
        true,
      ),
      RegionState.installing => ('Finishing…', null, true),
      // Its maps and directions work; search finds nothing in it yet.
      RegionState.ready when index == _Index.pending => (
        'Indexing for search…',
        null,
        true,
      ),
      // Short, beside Retry. Its maps and directions still work.
      RegionState.ready when indexFailed => ('Indexing failed', null, false),
      // An area inside others brought nothing of its own: no size to show.
      RegionState.ready => (
        area.bytesTotal > 0
            ? 'Ready · ${formatBytes(area.bytesTotal)} · $date'
            : 'Ready · $date',
        1,
        false,
      ),
      // Short, beside Retry.
      RegionState.failed => ('Download failed', null, false),
      RegionState.deleting => ('Deleting…', null, false),
    };
    final Widget trailing = deleting
        ? (cupertino
              ? const CupertinoActivityIndicator()
              : const SizedBox.square(
                  dimension: 20,
                  child: CircularProgressIndicator(strokeWidth: 2),
                ))
        : Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (failed)
                AppButton(
                  kind: AppButtonKind.plain,
                  label: 'Retry',
                  onPressed: indexFailed ? onRetryIndex : onRetry,
                ),
              // On iOS an area is deleted by swiping it.
              if (!cupertino)
                PopupMenuButton<_Action>(
                  tooltip: 'More',
                  icon: const Icon(Icons.more_vert),
                  // Once the menu has closed, so the question opens over the page.
                  onSelected: (_) => unawaited(onDelete()),
                  itemBuilder: (context) => const [
                    PopupMenuItem(value: _Action.delete, child: Text('Delete')),
                  ],
                ),
            ],
          );
    final row = Opacity(
      opacity: deleting ? 0.5 : 1,
      child: DownloadRow(
        leading: Icon(
          failed
              ? _icon(
                  context,
                  Icons.error_outline,
                  CupertinoIcons.exclamationmark_circle,
                )
              : ready && index == _Index.done
              ? _icon(
                  context,
                  Icons.check_circle,
                  CupertinoIcons.check_mark_circled_solid,
                )
              : shown
              ? _icon(context, Icons.map, CupertinoIcons.map_fill)
              : _icon(context, Icons.map_outlined, CupertinoIcons.map),
          color: failed
              ? colors.error
              : (cupertino || shown || ready
                    ? colors.primary
                    : colors.onSurfaceVariant),
        ),
        title: name,
        status: status,
        failed: failed,
        showProgress: bar,
        progress: progress,
        trailing: cupertino && !failed && !deleting ? null : trailing,
        onTap: deleting ? null : onTap,
      ),
    );
    if (!cupertino || deleting) return row;
    return Dismissible(
      key: ValueKey('dismiss ${area.id}'),
      direction: DismissDirection.endToStart,
      confirmDismiss: (_) => onDelete(),
      background: ColoredBox(
        color: colors.error,
        child: Align(
          alignment: AlignmentDirectional.centerEnd,
          child: Padding(
            padding: const EdgeInsetsDirectional.only(end: 20),
            child: Text(
              'Delete',
              style: theme.textTheme.labelLarge?.copyWith(
                color: const Color(0xFFFFFFFF),
              ),
            ),
          ),
        ),
      ),
      child: row,
    );
  }
}

/// Where offline search's index is with a ready area.
enum _Index { done, pending, failed }

/// What an area's menu does.
enum _Action { delete }

/// [cupertino] on iOS, [material] elsewhere.
IconData _icon(BuildContext context, IconData material, IconData cupertino) =>
    isCupertinoOf(context) ? cupertino : material;
