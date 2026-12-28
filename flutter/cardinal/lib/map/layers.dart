import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoIcons, CupertinoListTileChevron;
import 'package:material_ui/material_ui.dart';

import '../config.dart';
import '../directions/route_source.dart';
import '../offline/drawing/area_layer.dart';
import '../offline/offline_mode.dart';
import '../premium/entitlements.dart';
import '../premium/paywall.dart';
import '../premium/premium_badge.dart';
import '../premium/purchases.dart';
import '../store/store.dart';
import '../saved/saved_layers_sheet.dart';
import '../shared_maps/controller.dart';
import '../shared_maps/visibility.dart';
import '../ui/adaptive.dart';
import '../ui/symbols.dart';
import 'explore_layer.dart';
import 'location.dart';
import 'poi.dart';
import 'map_control.dart';
import 'route_layer.dart';
import 'saved_layer.dart';
import 'selection.dart';
import 'shared_layer.dart';

/// The map's style.
///
/// Topo and Satellite are premium: their rows in the picker open the paywall while
/// they're locked, and a lapse falls back to Streets at the next launch, never during
/// the session ([launchLayers]). Satellite also needs the network: in offline mode, and
/// in a build without [satelliteTileJson], its row is disabled, and in offline mode the map
/// shows Streets in its place without forgetting the choice ([MapLayers.shownStyle]).
/// The states are in `docs/premium.md` and `docs/offline-mode.md`.
enum MapStyle {
  /// The everyday map of streets and places, [mapStyle].
  streets,

  /// Cardinal Topo: contours and backcountry features, for hiking. Premium.
  topo,

  /// Satellite imagery, straight from the imagery provider ([satelliteTileJson]), with
  /// our own roads and labels on top ([satelliteStyle]). Premium (gated in the app
  /// only), and online only.
  satellite;

  /// What it needs, if it's premium.
  PremiumFeature? get premium => switch (this) {
    streets => null,
    topo => PremiumFeature.topo,
    satellite => PremiumFeature.satellite,
  };

  /// Whether it's drawn from the network on demand, so offline mode sets it aside.
  bool get online => premium?.online ?? false;
}

/// The Satellite style's imagery source, whose tiles sparkle reads from the provider's
/// TileJSON ([satelliteTileJson]) once the style draws from it.
const satelliteSource = 'satellite';

/// Whether this build has Satellite: it was built with [satelliteTileJson].
const satelliteBuilt = satelliteTileJson != '';

/// The units of Cardinal Topo's contour lines.
enum ContourUnits { imperial, metric }

/// The map's style.
final mapStyleChoice = Setting.choice(
  'map.style',
  MapStyle.values,
  MapStyle.streets,
);

/// Cardinal Topo's contour units, its `units` global state.
final contourUnits = Setting.choice(
  'map.contour_units',
  ContourUnits.values,
  ContourUnits.imperial,
);

/// What the layer picker chooses: the map's style, and Cardinal Topo's settings; and
/// whether the app is dark and the map is showing motor or bicycle navigation.
@immutable
class MapLayers {
  const MapLayers({
    this.style = MapStyle.streets,
    this.units = ContourUnits.imperial,
    this.dark = false,
    this.navigationStyle = false,
    this.exploring = false,
    this.offline = false,
  });

  /// The stored choice, for an app that's [dark] or not, in [offline] mode or not.
  static Future<MapLayers> read(
    SettingsStore settings, {
    bool dark = false,
    bool offline = false,
  }) async => MapLayers(
    style: await settings.get(mapStyleChoice),
    units: await settings.get(contourUnits),
    dark: dark,
    offline: offline,
  );

  final MapStyle style;
  final ContourUnits units;

  /// Whether the app is in dark mode, which each style has a version for.
  final bool dark;

  /// The temporary, simplified basemap for driving and cycling. Not a saved choice.
  final bool navigationStyle;

  /// Explore supplies its own POIs while filters are active.
  final bool exploring;

  /// Whether offline mode is on: an online style ([MapStyle.online], Satellite) shows
  /// as Streets meanwhile, and comes back when it's off. Not a saved choice: [style]
  /// stays what was chosen.
  final bool offline;

  /// The style the map shows for [style]: Streets in place of an online style while
  /// [offline].
  MapStyle get shownStyle => offline && style.online ? MapStyle.streets : style;

  /// Navigation overrides the basemap without losing the layer picker's choice.
  /// Walking (including wheelchair navigation) and idle keep that choice.
  MapLayers forNavigation(TravelMode? mode) => copyWith(
    navigationStyle: mode == TravelMode.driving || mode == TravelMode.cycling,
  );

  MapLayers copyWith({
    MapStyle? style,
    ContourUnits? units,
    bool? dark,
    bool? navigationStyle,
    bool? exploring,
    bool? offline,
  }) => MapLayers(
    style: style ?? this.style,
    units: units ?? this.units,
    dark: dark ?? this.dark,
    navigationStyle: navigationStyle ?? this.navigationStyle,
    exploring: exploring ?? this.exploring,
    offline: offline ?? this.offline,
  );

  @override
  bool operator ==(Object other) =>
      other is MapLayers &&
      other.style == style &&
      other.units == units &&
      other.dark == dark &&
      other.navigationStyle == navigationStyle &&
      other.exploring == exploring &&
      other.offline == offline;

  @override
  int get hashCode =>
      Object.hash(style, units, dark, navigationStyle, exploring, offline);
}

/// The layers to start the map in, given the [stored] ones: a premium style the
/// entitlement doesn't allow at launch falls back to Streets, which is stored, so the
/// picker shows it too. That's the only place a lapse changes the map: never during the
/// session (see `docs/premium.md`). So does Satellite in a build without it
/// ([satellite] false), which can never show it.
///
/// Waits for the store's first answer only when [stored] is premium, and no longer than
/// [timeout]; with no answer by then, it keeps [stored] for this session.
Future<MapLayers> launchLayers(
  MapLayers stored,
  Entitlements entitlements,
  SettingsStore settings, {
  Duration timeout = const Duration(seconds: 2),
  bool satellite = satelliteBuilt,
}) async {
  Future<MapLayers> streets() async {
    await settings.set(mapStyleChoice, MapStyle.streets);
    return stored.copyWith(style: MapStyle.streets);
  }

  if (stored.style == MapStyle.satellite && !satellite) return streets();
  final feature = stored.style.premium;
  if (feature == null) return stored;
  final status = await entitlements.settled(timeout: timeout);
  if (!status.settled || entitlements.allows(feature)) return stored;
  return streets();
}

/// The style JSON for [layers], from the bundled styles, with where you are and the
/// selected place on top.
///
/// Satellite has one look for light and dark mode: imagery is what it is, so its labels
/// are always light on dark halos, and what's drawn over it (saved places, routes) is
/// in its dark version too, to match. The app's own chrome (sheets, buttons, the
/// attribution) still follows the theme.
Future<Map<String, Object?>> styleFor(MapLayers layers) async {
  final shown = layers.shownStyle;
  final file = layers.navigationStyle
      ? (layers.dark ? darkDrivingStyle : drivingStyle)
      : switch (shown) {
          MapStyle.streets => layers.dark ? darkMapStyle : mapStyle,
          MapStyle.topo => layers.dark ? darkTopoStyle : topoStyle,
          MapStyle.satellite => satelliteStyle,
        };
  final dark =
      layers.dark || (!layers.navigationStyle && shown == MapStyle.satellite);
  final style = jsonDecode(
    await rootBundle.loadString('assets/map/$file'),
  ) as Map<String, Object?>;
  setGlobalStateDefaults(style, {'units': layers.units.name});
  if (layers.exploring) {
    // Preserve layer IDs and order. Removing layers makes Sparkle drop all
    // cached tiles when entering and leaving Explore.
    for (final layer
        in (style['layers'] as List).cast<Map<String, Object?>>()) {
      if (layer['source-layer'] != poiLayer) continue;
      final layout = layer['layout'] as Map<String, Object?>?;
      layer['layout'] = {...?layout, 'visibility': 'none'};
    }
  }
  // Different IDs can still overlap, for example a private pin copied to
  // a shared map. Keep the user's Saved marker and label on top.
  addSharedLayers(style);
  addSavedLayers(style, dark: dark);
  addExploreLayers(style, dark: dark);
  addAreaLayers(style);
  addRouteLayers(style, dark: dark);
  addSelectionLayers(style);
  addLocationLayers(style);
  return style;
}

/// Sets the defaults of the `["global-state", name]` values [style] declares, leaving
/// alone any it doesn't.
void setGlobalStateDefaults(
  Map<String, Object?> style,
  Map<String, Object?> values,
) {
  final state = style['state'];
  if (state is! Map<String, Object?>) return;
  for (final MapEntry(:key, :value) in values.entries) {
    final declared = state[key];
    if (declared is Map<String, Object?>) declared['default'] = value;
  }
}

/// The button that opens the layer picker; see `MapButtons`.
class LayerButton extends StatelessWidget {
  const LayerButton({super.key});

  @override
  Widget build(BuildContext context) => MapControl(
    tooltip: 'Map layers',
    icon: AppSymbols.of(context).layers,
    onPressed: () => showLayerPicker(context),
  );
}

/// Shows the layer picker, which stores each choice as it's made.
Future<void> showLayerPicker(BuildContext context) {
  final store = StoreScope.of(context);
  return showModalBottomSheet<void>(
    context: context,
    showDragHandle: true,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (context) =>
        LayerPicker(settings: store.settings, saved: store.saved),
  );
}

/// The map's styles, one row each, with each style's settings on its row. The rows and
/// their settings stay put whichever is chosen, so nothing moves under a tap; choosing a
/// style's setting chooses the style too.
///
/// A premium style the entitlement doesn't allow has a [PremiumBadge], in room every
/// row keeps; choosing it, or one of its settings, opens the paywall, and buying there
/// chooses it. The style the map shows is left alone if the entitlement lapses.
///
/// Satellite's row is disabled, with why under its name, in a build without it
/// ([satellite] false) and in offline mode; in offline mode the row chosen is the one
/// the map shows, Streets, though Satellite stays stored and comes back when offline
/// mode is turned off. Offline mode is read before the rows are shown, so they don't
/// change as it arrives.
class LayerPicker extends StatefulWidget {
  const LayerPicker({
    super.key,
    required this.settings,
    required this.saved,
    this.satellite = satelliteBuilt,
  });

  final SettingsStore settings;
  final SavedStore saved;

  /// Whether this build has Satellite ([satelliteTileJson]).
  final bool satellite;

  @override
  State<LayerPicker> createState() => _LayerPickerState();
}

class _LayerPickerState extends State<LayerPicker> {
  MapLayers? _layers;
  late final Stream<SavedTree> _savedTree = widget.saved.watch();

  @override
  void initState() {
    super.initState();
    final mode = OfflineModeScope.maybeRead(context);
    () async {
      final layers = await MapLayers.read(widget.settings);
      // Offline mode too, before the rows show, so Satellite's doesn't change under
      // the eye as it arrives.
      await mode?.current();
      if (mounted) setState(() => _layers = layers);
    }();
  }

  /// Why Satellite can't be chosen now, if it can't: under its name, on its row.
  String? _satelliteBlocked(BuildContext context) {
    if (!widget.satellite) return 'Not available in this build';
    if (OfflineModeScope.maybeOf(context)?.value ?? false) {
      return 'Needs internet';
    }
    return null;
  }

  /// [layers] with offline mode, for the style the map shows.
  MapLayers _shown(BuildContext context, MapLayers layers) => layers.copyWith(
    offline: OfflineModeScope.maybeOf(context)?.value ?? false,
  );

  /// Shows [layers] at once and stores what changed, once the paywall has unlocked
  /// their style if it's premium.
  Future<void> _choose(MapLayers layers) async {
    if (layers.style == MapStyle.satellite &&
        _satelliteBlocked(context) != null) {
      return;
    }
    final feature = layers.style.premium;
    // At once if it's allowed, as any other choice is; after the paywall if not.
    if (feature != null && !PremiumScope.read(context).allows(feature)) {
      if (!await showPaywall(context, feature) || !mounted) return;
    }
    final old = _layers;
    setState(() => _layers = layers);
    final settings = widget.settings;
    await Future.wait([
      if (old?.style != layers.style)
        settings.set(mapStyleChoice, layers.style),
      if (old?.units != layers.units) settings.set(contourUnits, layers.units),
    ]);
  }

  /// iOS's version: grouped rows, a checkmark on the chosen style, the topo settings as
  /// rows of their own, and Done in the bar at the top.
  Widget _cupertino(BuildContext context, MapLayers layers, int? sharedCount) {
    final accent = Theme.of(context).colorScheme.primary;
    Widget? tick(bool on) =>
        on ? Icon(CupertinoIcons.checkmark, color: accent) : null;
    final shown = _shown(context, layers).shownStyle;
    final satelliteBlocked = _satelliteBlocked(context);
    return SafeArea(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          AppSheetBar(title: 'Map', onDone: () => Navigator.of(context).pop()),
          AppListSection(
            header: 'Map style',
            children: [
              AppListTile(
                leading: Icon(CupertinoIcons.map, color: accent),
                title: const Text('Streets'),
                trailing: tick(shown == MapStyle.streets),
                onTap: () => _choose(layers.copyWith(style: MapStyle.streets)),
              ),
              AppListTile(
                leading: Icon(CupertinoIcons.tree, color: accent),
                title: _labelled('Topo', MapStyle.topo),
                trailing: tick(shown == MapStyle.topo),
                onTap: () => _choose(layers.copyWith(style: MapStyle.topo)),
              ),
              Semantics(
                enabled: satelliteBlocked == null,
                child: Opacity(
                  opacity: satelliteBlocked == null ? 1 : _disabledOpacity,
                  child: AppListTile(
                    leading: Icon(CupertinoIcons.globe, color: accent),
                    title: _labelled('Satellite', MapStyle.satellite),
                    subtitle: satelliteBlocked == null
                        ? null
                        : Text(satelliteBlocked),
                    trailing: tick(shown == MapStyle.satellite),
                    onTap: satelliteBlocked == null
                        ? () => _choose(
                            layers.copyWith(style: MapStyle.satellite),
                          )
                        : null,
                  ),
                ),
              ),
            ],
          ),
          AppListSection(
            header: 'Topo',
            footer: 'Changing these shows the topo map.',
            children: [
              AppListTile(
                title: const Text('Contours'),
                trailing: AppSegmentedControl<ContourUnits>(
                  segments: const {
                    ContourUnits.imperial: Text('ft'),
                    ContourUnits.metric: Text('m'),
                  },
                  selected: layers.units,
                  onChanged: (units) => _choose(
                    layers.copyWith(style: MapStyle.topo, units: units),
                  ),
                ),
              ),
            ],
          ),
          StreamBuilder(
            stream: _savedTree,
            builder: (context, snapshot) {
              final count = snapshot.data?.shownPlaces.length ?? 0;
              return AppListSection(
                header: 'Layers',
                children: [
                  _cupertinoLayer(
                    context,
                    CupertinoIcons.star,
                    'Saved places',
                    count,
                    () => showSavedLayersSheet(context),
                  ),
                  if (sharedCount != null)
                    _cupertinoLayer(
                      context,
                      CupertinoIcons.person_2,
                      'Shared maps',
                      sharedCount,
                      () => showSharedLayersSheet(context),
                    ),
                ],
              );
            },
          ),
          const SizedBox(height: 8),
        ],
      ),
    );
  }

  /// [style]'s badge, if it's premium.
  Widget? _badge(MapStyle style) => style.premium == null
      ? null
      : PremiumBadge(status: PremiumScope.of(context).status);

  /// [label] with [style]'s badge after it, if it has one.
  Widget _labelled(String label, MapStyle style) {
    final badge = _badge(style);
    if (badge == null) return Text(label);
    return Row(
      children: [
        Flexible(child: Text(label, overflow: TextOverflow.ellipsis)),
        const SizedBox(width: 8),
        badge,
      ],
    );
  }

  Widget _cupertinoLayer(
    BuildContext context,
    IconData icon,
    String label,
    int count,
    VoidCallback onTap,
  ) {
    final colors = Theme.of(context).colorScheme;
    return AppListTile(
      leading: Icon(icon, color: colors.primary),
      title: Text(label),
      trailing: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(
            count == 0 ? 'Off' : '$count on',
            style: TextStyle(color: colors.onSurfaceVariant),
          ),
          const SizedBox(width: 6),
          const CupertinoListTileChevron(),
        ],
      ),
      onTap: onTap,
    );
  }

  Widget _layer(
    BuildContext context,
    IconData icon,
    String label,
    int count,
    VoidCallback onTap,
  ) => _StyleRow(
    icon: icon,
    label: label,
    selected: false,
    onTap: onTap,
    settings: [
      Text(
        count == 0 ? 'Off' : '$count on',
        style: Theme.of(context).textTheme.bodyMedium,
      ),
      const Icon(Icons.chevron_right),
    ],
  );

  @override
  Widget build(BuildContext context) =>
      SingleChildScrollView(child: _picker(context));

  Widget _picker(BuildContext context) {
    final layers = _layers;
    final maps = SharedMapsScope.maybeOf(context);
    final sharedCount = maps != null && maps.enabled
        ? shownSharedMarkers(maps.maps).length
        : null;
    if (layers != null && isCupertinoOf(context)) {
      return _cupertino(context, layers, sharedCount);
    }
    final shown = layers == null ? null : _shown(context, layers).shownStyle;
    final satelliteBlocked = _satelliteBlocked(context);
    return SafeArea(
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
        child: layers == null
            // As tall as the picker, so the sheet doesn't grow when the rows arrive.
            ? SizedBox(
                height:
                    2 * _titleHeight +
                    (sharedCount == null ? 0 : _StyleRow.height + 8) +
                    4 * _StyleRow.height +
                    2 * 8 +
                    _sectionGap,
              )
            : Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  SizedBox(
                    height: _titleHeight,
                    child: Padding(
                      padding: const EdgeInsetsDirectional.only(start: 8),
                      child: Align(
                        alignment: AlignmentDirectional.topStart,
                        child: Text(
                          'Map style',
                          style: Theme.of(context).textTheme.titleMedium,
                        ),
                      ),
                    ),
                  ),
                  _StyleRow(
                    icon: Icons.map_outlined,
                    label: 'Streets',
                    selected: shown == MapStyle.streets,
                    onTap: () =>
                        _choose(layers.copyWith(style: MapStyle.streets)),
                  ),
                  const SizedBox(height: 8),
                  _StyleRow(
                    icon: Icons.terrain_outlined,
                    label: 'Topo',
                    badge: _badge(MapStyle.topo),
                    selected: shown == MapStyle.topo,
                    onTap: () => _choose(layers.copyWith(style: MapStyle.topo)),
                    settings: [
                      SegmentedButton<ContourUnits>(
                        showSelectedIcon: false,
                        style: const ButtonStyle(
                          visualDensity: VisualDensity.compact,
                        ),
                        segments: const [
                          ButtonSegment(
                            value: ContourUnits.imperial,
                            label: Text('ft'),
                            tooltip: 'Contours in feet',
                          ),
                          ButtonSegment(
                            value: ContourUnits.metric,
                            label: Text('m'),
                            tooltip: 'Contours in meters',
                          ),
                        ],
                        selected: {layers.units},
                        onSelectionChanged: (chosen) => _choose(
                          layers.copyWith(
                            style: MapStyle.topo,
                            units: chosen.single,
                          ),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 8),
                  _StyleRow(
                    icon: Icons.satellite_alt_outlined,
                    label: 'Satellite',
                    badge: _badge(MapStyle.satellite),
                    subtitle: satelliteBlocked,
                    enabled: satelliteBlocked == null,
                    selected: shown == MapStyle.satellite,
                    onTap: () =>
                        _choose(layers.copyWith(style: MapStyle.satellite)),
                  ),
                  const SizedBox(height: _sectionGap),
                  SizedBox(
                    height: _titleHeight,
                    child: Padding(
                      padding: const EdgeInsetsDirectional.only(start: 8),
                      child: Align(
                        alignment: AlignmentDirectional.topStart,
                        child: Text(
                          'Layers',
                          style: Theme.of(context).textTheme.titleMedium,
                        ),
                      ),
                    ),
                  ),
                  StreamBuilder(
                    stream: _savedTree,
                    builder: (context, snapshot) {
                      final count = snapshot.data?.shownPlaces.length ?? 0;
                      return _layer(
                        context,
                        Icons.star_border,
                        'Saved places',
                        count,
                        () => showSavedLayersSheet(context),
                      );
                    },
                  ),
                  if (sharedCount != null) ...[
                    const SizedBox(height: 8),
                    _layer(
                      context,
                      Icons.group_outlined,
                      'Shared maps',
                      sharedCount,
                      () => showSharedLayersSheet(context),
                    ),
                  ],
                ],
              ),
      ),
    );
  }
}

const _titleHeight = 36.0;
const _sectionGap = 12.0;

/// How faint a style that can't be chosen is.
const _disabledOpacity = 0.45;

/// One of the picker's styles: outlined and tinted when it's chosen, with the style's
/// settings at its end. One that can't be chosen is faint, says why under its label,
/// and takes no taps; its height is every row's, so nothing moves either way.
class _StyleRow extends StatelessWidget {
  const _StyleRow({
    required this.icon,
    required this.label,
    required this.selected,
    required this.onTap,
    this.settings = const [],
    this.badge,
    this.subtitle,
    this.enabled = true,
  });

  /// Every row's height, settings or not, so the rows line up.
  static const height = 64.0;

  final IconData icon;
  final String label;
  final bool selected;
  final VoidCallback onTap;
  final List<Widget> settings;

  /// After the label, a premium style's [PremiumBadge].
  final Widget? badge;

  /// Under the label: why it can't be chosen.
  final String? subtitle;
  final bool enabled;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final text = Theme.of(context).textTheme;
    final faint = enabled ? 1.0 : _disabledOpacity;
    return Semantics(
      selected: selected,
      button: true,
      enabled: enabled,
      child: Material(
        color: selected
            ? scheme.primaryContainer.withValues(alpha: 0.4)
            : Colors.transparent,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(16),
          side: BorderSide(
            color: selected ? scheme.primary : scheme.outlineVariant,
            width: selected ? 2 : 1,
          ),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: enabled ? onTap : null,
          child: SizedBox(
            height: height,
            child: Padding(
              padding: const EdgeInsetsDirectional.only(start: 16, end: 8),
              child: Row(
                children: [
                  Opacity(
                    opacity: faint,
                    child: Icon(
                      icon,
                      color: selected
                          ? scheme.primary
                          : scheme.onSurfaceVariant,
                    ),
                  ),
                  const SizedBox(width: 16),
                  Expanded(
                    child: Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Row(
                          children: [
                            Flexible(
                              child: Opacity(
                                opacity: faint,
                                child: Text(
                                  label,
                                  overflow: TextOverflow.ellipsis,
                                  style: text.titleSmall,
                                ),
                              ),
                            ),
                            if (badge case final badge?) ...[
                              const SizedBox(width: 8),
                              badge,
                            ],
                          ],
                        ),
                        if (subtitle case final subtitle?)
                          Text(
                            subtitle,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: text.bodySmall?.copyWith(
                              color: scheme.onSurfaceVariant,
                            ),
                          ),
                      ],
                    ),
                  ),
                  ...settings,
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
