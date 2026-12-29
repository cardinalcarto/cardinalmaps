import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:path_provider/path_provider.dart';
import 'package:sparkle/sparkle.dart';

import '../config.dart';
import '../navigation/navigation_controller.dart';
import '../navigation/navigation_scope.dart';
import '../offline/offline_mode.dart';
import '../premium/entitlements.dart';
import '../routes.dart';
import '../shared_maps/controller.dart';
import '../shared_maps/open_place.dart';
import '../sheet/sheet.dart';
import '../store/store.dart';
import '../user_agent.dart';
import 'explore_layer.dart';
import 'layers.dart';
import 'map_drawing.dart';
import 'map_fonts.dart';
import 'overlays.dart';
import 'poi.dart';
import 'route_layer.dart';
import 'saved_layer.dart';
import 'shared_layer.dart';
import 'tile_cache.dart';
import 'viewport.dart';

/// Where the map's tiles come from: a TileJSON URL, and the downloaded tiles' MBTiles
/// (read before the tile server), if there is one.
typedef MapTiles = ({String tileJson, String? basemap});

/// Provides the map's controller to the widgets below it.
class MapScope extends InheritedWidget {
  const MapScope({
    super.key,
    required this.controller,
    required this.overlays,
    required this.drawing,
    this.tiles,
    this.tileChanges,
    required super.child,
  });

  final SparkleMapController controller;
  final MapOverlays overlays;

  /// Whether a page holds the map still to draw on it (see `map_drawing.dart`).
  final MapDrawing drawing;

  /// Where the map's tiles come from; without it, [tilesUrl]'s TileJSON and no
  /// downloaded tiles.
  final Future<MapTiles> Function()? tiles;
  final Listenable? tileChanges;

  static Future<MapTiles> Function()? tilesOf(BuildContext context) =>
      context.getInheritedWidgetOfExactType<MapScope>()!.tiles;

  static SparkleMapController of(BuildContext context) =>
      context.getInheritedWidgetOfExactType<MapScope>()!.controller;

  static MapOverlays overlaysOf(BuildContext context) =>
      context.getInheritedWidgetOfExactType<MapScope>()!.overlays;

  static MapDrawing drawingOf(BuildContext context) =>
      context.getInheritedWidgetOfExactType<MapScope>()!.drawing;

  @override
  bool updateShouldNotify(MapScope oldWidget) =>
      controller != oldWidget.controller ||
      overlays != oldWidget.overlays ||
      drawing != oldWidget.drawing ||
      tiles != oldWidget.tiles ||
      tileChanges != oldWidget.tileChanges;
}

/// The map: the tile server's tiles in the style the layer picker chose (see `layers.dart`),
/// or the simplified style during driving and cycling navigation,
/// with the selected place on top (see `selection.dart`). The body of a [SheetScaffold]:
/// the camera keeps what it shows clear of the sheet.
class CardinalMap extends StatefulWidget {
  const CardinalMap({
    super.key,
    required this.controller,
    @visibleForTesting this.prepare = _mapArgs,
    @visibleForTesting this.render,
  });

  final SparkleMapController controller;

  /// Widget tests can stand in for the map's files and Flutter GPU.
  final Future<List<String>> Function(MapLayers, MapViewport, MapTiles) prepare;
  final Widget Function(SparkleMap map)? render;

  @override
  State<CardinalMap> createState() => _CardinalMapState();
}

class _CardinalMapState extends State<CardinalMap> {
  Future<List<String>?>? _args;
  late final Future<Map<int, WofArea>> _wofAreas = _loadWofAreas();
  Object? _error;
  Timer? _retry;
  int _retrySeconds = 2;
  int _attempt = 0;
  SheetController? _sheet;
  NavigationController? _navigation;

  /// What the style file was last written for.
  MapLayers? _layers;
  final _watching = <StreamSubscription<void>>[];

  /// The style file's writes, one after another.
  Future<void> _writing = Future.value();

  SettingsStore? _settings;
  SavedMapLayer? _savedLayer;
  SharedMapLayer? _sharedLayer;
  late final AppLifecycleListener _lifecycle;
  Timer? _viewSaver;
  MapViewport? _savedView;

  /// How often where the map is looking is kept, if it's moved: leaving with the back
  /// button can end the app before a save on the way out finishes.
  static const _viewSaveInterval = Duration(seconds: 2);

  @override
  void initState() {
    super.initState();
    // As the app goes away too, whichever comes first: it may not come back from any.
    _lifecycle = AppLifecycleListener(
      onResume: _retryNow,
      onHide: _saveView,
      onPause: _saveView,
      onDetach: _saveView,
    );
    _viewSaver = Timer.periodic(_viewSaveInterval, (_) => _saveView());
  }

  /// On first launch both the release lookup and Sparkle opening its TileJSON can
  /// need the network. Only a failed attempt schedules the next one.
  void _retryLater(Object error) {
    if (!mounted || _retry != null || _error != null) return;
    if (_attempt == 0) debugPrint('map: startup failed: $error');
    final delay = Duration(seconds: _retrySeconds);
    _retrySeconds = (_retrySeconds * 2).clamp(2, 30);
    setState(() => _retry = Timer(delay, _retryNow));
  }

  void _retryNow() {
    if (_retry == null || !mounted) return;
    // If the timer expired in the background, resume will pick it up.
    if (WidgetsBinding.instance.lifecycleState != AppLifecycleState.resumed) {
      return;
    }
    _retry!.cancel();
    setState(() {
      _retry = null;
      _attempt++;
      // Once prepared, reuse the files and listeners. Only Sparkle needs to reopen.
      if (_layers == null) _args = null;
    });
  }

  void _mapFailed(int attempt, Object error) {
    if (!mounted || attempt != _attempt) return;
    // Sparkle reports all startup failures alike. Once it's attached, keep
    // reporting drawing errors without restarting a working map.
    if (widget.controller.isReady) {
      setState(() => _error = error);
    } else {
      _retryLater(error);
    }
  }

  /// Keeps where the map is looking, to open there next time, if it's moved.
  void _saveView() {
    final settings = _settings;
    final view = MapViewport.of(widget.controller);
    if (settings == null || view == null || view == _savedView) return;
    _savedView = view;
    settings.set(savedViewport, view);
  }

  Listenable? _tileChanges;
  MapViewport? _reopenAt;

  void _reloadTiles() {
    _reopenAt = MapViewport.of(widget.controller);
    _retry?.cancel();
    _retry = null;
    _retrySeconds = 2;
    for (final watch in _watching) {
      unawaited(watch.cancel());
    }
    _watching.clear();
    setState(() {
      _attempt++;
      _error = null;
      _args = null;
      _layers = null;
    });
  }

  /// Starts the map in the stored layers, then follows the layer picker's choices.
  Future<List<String>?> _start(SettingsStore settings) async {
    final attempt = _attempt;
    _settings = settings;
    _savedLayer ??= SavedMapLayer(
      store: StoreScope.of(context).saved,
      map: widget.controller,
      overlays: MapScope.overlaysOf(context),
      onShownIds: (ids) => _sharedLayer?.preferSaved(ids),
      painter: discMarkerPainter(
        WidgetsBinding.instance.platformDispatcher.views.first.devicePixelRatio,
      ),
    )..start();
    if (SharedMapsScope.maybeRead(context) case final shared?) {
      _sharedLayer ??= SharedMapLayer(
        maps: shared,
        map: widget.controller,
        overlays: MapScope.overlaysOf(context),
        pixelRatio: WidgetsBinding
            .instance
            .platformDispatcher
            .views
            .first
            .devicePixelRatio,
      )..start();
    }
    final tiles = MapScope.tilesOf(context);
    final entitlements = PremiumScope.read(context);
    _offlineMode ??= OfflineModeScope.maybeRead(context)
      ?..addListener(_offlineModeChanged);
    _offline = await _offlineMode?.current() ?? false;
    if (!mounted || attempt != _attempt) return null;
    final MapTiles source;
    try {
      source = await tiles?.call() ?? (tileJson: tilesUrl, basemap: null);
    } on Object catch (e) {
      if (attempt == _attempt) _retryLater(e);
      return null;
    }
    if (!mounted || attempt != _attempt) return null;
    // A premium style starts only if it's still allowed (see `launchLayers`).
    final stored = await launchLayers(
      await MapLayers.read(settings),
      entitlements,
      settings,
    );
    final view = _reopenAt ?? openingView(await settings.get(savedViewport));
    if (!mounted || attempt != _attempt) return null;
    // Tiles beyond the downloaded ones are fetched only while offline mode is off, and
    // Satellite shows as Streets meanwhile.
    final layers = _currentAppearance(stored);
    final args = await widget.prepare(layers, view, source);
    if (!mounted || attempt != _attempt) return args;
    widget.controller.offline = _offline;
    _layers = layers;
    // The theme or navigation may have changed while the map files were prepared.
    _change(_currentAppearance);
    _watching.addAll([
      settings
          .watch(mapStyleChoice)
          .listen((v) => _change((l) => l.copyWith(style: v))),
      settings
          .watch(contourUnits)
          .listen((v) => _change((l) => l.copyWith(units: v))),
    ]);
    return args;
  }

  /// Writes the style for a changed choice; sparkle reloads the file when it changes,
  /// keeping what it can.
  void _change(MapLayers Function(MapLayers) update) {
    final current = _layers;
    if (current == null) return;
    final next = update(current);
    if (next == current) return;
    _layers = next;
    _writing = _writing.then((_) => _writeStyle(next)).catchError((Object e) {
      if (mounted) setState(() => _error = e);
    });
  }

  /// Whether the app is dark: the map has a dark style to match.
  bool _dark = false;

  /// Whether offline mode is on, as last heard.
  bool _offline = false;

  MapOverlays? _overlays;

  MapLayers _currentAppearance(MapLayers layers) => layers
      .copyWith(dark: _dark, offline: _offline, exploring: _overlays?.exploring)
      .forNavigation(_navigation?.mode);

  void _appearanceChanged() => _change(_currentAppearance);

  OfflineMode? _offlineMode;

  void _offlineModeChanged() {
    if (_offlineMode?.value case final offline?) {
      widget.controller.offline = offline;
      // Satellite steps aside for Streets while it's on, and comes back after.
      _offline = offline;
      _change(_currentAppearance);
      _retryNow();
    }
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final scope = context.dependOnInheritedWidgetOfExactType<MapScope>();
    if (_overlays != scope?.overlays) {
      _overlays?.removeListener(_appearanceChanged);
      _overlays = scope?.overlays?..addListener(_appearanceChanged);
    }
    final changes = scope?.tileChanges;
    if (_tileChanges != changes) {
      _tileChanges?.removeListener(_reloadTiles);
      _tileChanges = changes?..addListener(_reloadTiles);
    }
    _dark = Theme.of(context).brightness == Brightness.dark;
    final navigation = context
        .dependOnInheritedWidgetOfExactType<NavigationScope>()
        ?.controller;
    if (navigation != _navigation) {
      _navigation?.removeListener(_appearanceChanged);
      _navigation = navigation?..addListener(_appearanceChanged);
    }
    _change(_currentAppearance);
    final sheet = SheetScaffold.controllerOf(context);
    if (sheet != _sheet) {
      _sheet?.removeListener(_updatePadding);
      _sheet = sheet..addListener(_updatePadding);
    }
    // The sheet's layout or the system bars may have changed.
    _updatePadding();
  }

  @override
  void dispose() {
    _saveView();
    _retry?.cancel();
    _tileChanges?.removeListener(_reloadTiles);
    _overlays?.removeListener(_appearanceChanged);
    _savedLayer?.dispose();
    _sharedLayer?.dispose();
    _viewSaver?.cancel();
    _lifecycle.dispose();
    _navigation?.removeListener(_appearanceChanged);
    _offlineMode?.removeListener(_offlineModeChanged);
    _sheet?.removeListener(_updatePadding);
    for (final watching in _watching) {
      watching.cancel();
    }
    super.dispose();
  }

  /// Center the camera clear of the status bar and the sheet's map inset.
  /// Explore keeps that inset fixed while the user scrolls through results.
  void _updatePadding() {
    if (!mounted) return;
    final covered = SheetScaffold.viewOf(context).mapInsets;
    widget.controller.setPadding(
      EdgeInsets.only(top: MediaQuery.paddingOf(context).top) + covered,
    );
  }

  void _dropPin(Offset position) {
    final point = widget.controller.screenToLngLat(position);
    if (point == null) return;
    final pin = droppedPin(LngLat(point.lng, point.lat));
    if (pin == null) return;
    openPlaceFromMap(GoRouter.of(context), pin.id);
  }

  /// A route callout selects the route. Sparkle orders place hits by
  /// distance, with the topmost (Saved) layer winning equal distances.
  Future<void> _openPoi(List<ClickedFeature> features) async {
    final callout = features
        .where((f) => f.source == routeCalloutSource)
        .firstOrNull;
    final route = int.tryParse(callout?.properties[routeIndexProperty] ?? '');
    if (route != null) {
      routeTaps.add(route);
      return;
    }
    if (_overlays?.explorePlaces case final places?) {
      // Ignore fading basemap symbols and pins from superseded pages.
      final place = exploreHit(features, places);
      if (place == null) return;
      await StoreScope.of(context).places.put(place);
      if (mounted) openPlaceFromMap(GoRouter.of(context), place.id);
      return;
    }
    var staleMarker = false;
    for (final hit in features) {
      if (hit.source == savedSource) {
        if (hit.properties[savedPlaceProperty] case final id?) {
          openPlaceFromMap(GoRouter.of(context), id);
          return;
        }
      } else if (hit.source == sharedSource) {
        final target = _sharedLayer?.hit(hit.id);
        if (target != null) {
          openSharedPlace(context, target.map, target.place, list: target.list);
          return;
        }
        staleMarker = true;
      }
    }
    if (staleMarker) return;
    final poi = features.where((f) => f.sourceLayer == poiLayer).firstOrNull;
    if (poi == null) return;
    // Now, while the tile is sure to be loaded: it names the smaller areas.
    final inTile = <int, WofArea>{};
    for (final MapEntry(key: placetype, value: id) in poiAdmins(
      poi.properties,
    ).entries) {
      if (namedInApp.contains(placetype)) continue;
      final names = widget.controller.featureBeside(
        poi,
        adminsLayer,
        id,
      )?[adminNames];
      if (names != null) {
        inTile[id] = WofArea(jsonDecode(names) as Map<String, Object?>);
      }
    }
    final inApp = await _wofAreas;
    if (!mounted) return;
    final place = placeFromPoi(
      poi,
      lang: PlatformDispatcher.instance.locale.languageCode,
      area: (placetype, id) =>
          namedInApp.contains(placetype) ? inApp[id] : inTile[id],
    );
    await StoreScope.of(context).places.put(place);
    if (!mounted) return;
    openPlaceFromMap(GoRouter.of(context), place.id);
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final opening = _args ??= _start(StoreScope.of(context).settings);
    return ColoredBox(
      color: scheme.surfaceDim,
      child: FutureBuilder(
        key: ObjectKey(opening),
        future: opening,
        builder: (context, snapshot) {
          final error = _error ?? snapshot.error;
          final args = snapshot.data;
          final retrying = _retry != null;
          if (error != null || retrying) {
            final message = _offline
                ? 'The map is unavailable. Try turning off offline mode.'
                : 'Couldn’t load the map. We’ll keep trying.';
            return Center(
              child: Padding(
                padding: const EdgeInsets.all(24),
                child: Text(
                  error == null
                      ? message
                      : 'The map could not be shown: $error',
                  textAlign: TextAlign.center,
                ),
              ),
            );
          }
          if (args == null) return const SizedBox.expand();
          final attempt = _attempt;
          final map = SparkleMap(
            key: ValueKey(attempt),
            args: _offline ? [...args, '--offline'] : args,
            controller: widget.controller,
            onTilesPruned: (tiles, bytes) => debugPrint(
              'sparkle: memory pressure map=phone pruned_tiles=$tiles estimated_bytes=$bytes',
            ),
            onError: (e) => _mapFailed(attempt, e),
            onFeaturesClicked: _openPoi,
            onLongPress: _dropPin,
          );
          return widget.render?.call(map) ?? map;
        },
      ),
    );
  }
}

/// The names of the large areas that tiles leave out, from `tool/wof_areas.py`.
Future<Map<int, WofArea>> _loadWofAreas() async {
  // Gzipped, but not named `.gz`: Android's packaging would take that off its name.
  final data = await rootBundle.load('assets/map/wof_areas.jsongz');
  return compute(
    _decodeWofAreas,
    data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes),
  );
}

Map<int, WofArea> _decodeWofAreas(Uint8List compressed) {
  final areas =
      jsonDecode(utf8.decode(gzip.decode(compressed))) as Map<String, Object?>;
  return {
    for (final MapEntry(:key, :value) in areas.entries)
      int.parse(key): WofArea(value as Map<String, Object?>),
  };
}

/// The bundled map assets, which sparkle reads from files.
const _assets = ['sprites@2x.json', 'sprites@2x.png'];

/// Where sparkle reads the map's files from.
Future<Directory> _mapDir() async =>
    Directory('${(await getApplicationSupportDirectory()).path}/map');

/// Writes the style for [layers] where sparkle reads it. Written aside and renamed into
/// place, so sparkle never reads half a file.
Future<void> _writeStyle(MapLayers layers) async {
  final dir = await _mapDir();
  final partial = File('${dir.path}/style.json.partial');
  await partial.writeAsString(jsonEncode(await styleFor(layers)), flush: true);
  await partial.rename('${dir.path}/style.json');
}

/// Arguments for sparkle (as `sparkle_harness` takes them): the style for [layers] and
/// the bundled sprites and fonts, copied out to files, [tiles]' TileJSON, and the
/// [view] to open. With a basemap, the downloaded tiles are read before the tile server's, once the
/// first download creates the file (`--local-tiles`). The tile server is sent
/// [userAgent]. The map adds `--offline` when opening, including on retries.
Future<List<String>> _mapArgs(
  MapLayers layers,
  MapViewport view,
  MapTiles tiles,
) async {
  if (tiles.tileJson.isEmpty) {
    throw StateError(
      'no tiles: build with --dart-define=CARDINAL_TILES_URL=<tile server URL>',
    );
  }
  final dir = await _mapDir();
  await dir.create(recursive: true);
  for (final name in _assets) {
    final data = await rootBundle.load('assets/map/$name');
    await File('${dir.path}/$name').writeAsBytes(
      data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes),
      flush: true,
    );
  }
  await _writeStyle(layers);
  final fonts = await copyMapFonts(dir.parent.path);
  final cache = await getApplicationCacheDirectory();
  final d = dir.path;
  return [
    '--style',
    '$d/style.json',
    '--sprite',
    '$d/sprites',
    '--fonts',
    fonts,
    '--cache',
    await tileCache('${cache.path}/tiles', tiles.basemap),
    '--cache-size',
    '500',
    '--view',
    view.arg,
    '--user-agent',
    await userAgent(),
    '--tiles',
    'openmaptiles=${tiles.tileJson}',
    if (tiles.basemap case final basemap?) ...[
      '--local-tiles',
      'openmaptiles=$basemap',
    ],
    // The provider's TileJSON, key included, as given: read only once the Satellite
    // style draws from it, so Streets and Topo never ask the provider anything. Sparkle
    // redacts the key from what it logs.
    if (satelliteBuilt) ...[
      '--tiles-on-demand',
      '$satelliteSource=$satelliteTileJson',
    ],
  ];
}
