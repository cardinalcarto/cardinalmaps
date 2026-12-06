/// The geocoder's models, which offline search needs: requested without asking on the
/// first Download an area, and offered from the Offline tab, then downloaded in the
/// background as a region of their own (see `OfflineDownloads.startGeocoderModels`).
library;

import 'dart:async';
import 'dart:ui' show PlatformDispatcher;

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoActivityIndicator, CupertinoIcons;
import 'package:material_ui/material_ui.dart';

import '../map/iso_639.dart';
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../ui/toast.dart';
import 'downloads/database.dart';
import 'downloads/engine.dart';
import 'format.dart';
import 'offline_scope.dart';

/// Whether the models have been asked for once: by the first Download an area
/// ([requestGeocoderModels]), or from the Offline tab's sheet (answered or put off).
final geocoderModelsOffered = Setting.flag(
  'offline.geocoderModelsOffered',
  false,
);

/// The language of the categories model to download: the device's, as ISO 639-3 (the
/// release's file names), or null if it has no such code.
String? geocoderModelLanguage() =>
    iso639_3[PlatformDispatcher.instance.locale.languageCode];

/// Shows the sheet offering [plan], and starts downloading it if that's chosen. Either
/// way, the first Download an area won't request them.
Future<void> offerGeocoderModels(
  BuildContext context,
  OfflineDownloads downloads,
  GeocoderModelsPlan plan,
) async {
  final settings = StoreScope.of(context).settings;
  final download = await showAppSheet<bool>(
    context: context,
    builder: (context) => GeocoderModelsSheet(plan: plan),
  );
  await settings.set(geocoderModelsOffered, true);
  if (download == true) {
    try {
      await downloads.startGeocoderModels(plan);
    } on Object catch (e) {
      debugPrint('offline: starting the geocoder models: $e');
    }
  }
}

/// What offline search needs and how big it is, with Download and Not now.
class GeocoderModelsSheet extends StatelessWidget {
  const GeocoderModelsSheet({super.key, required this.plan});

  final GeocoderModelsPlan plan;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final muted = theme.textTheme.bodyMedium?.copyWith(
      color: theme.colorScheme.onSurfaceVariant,
    );
    Widget item(String label, int? bytes) => Padding(
      padding: const EdgeInsets.only(top: 6),
      child: Row(
        children: [
          Expanded(child: Text(label, style: theme.textTheme.bodyMedium)),
          Text(formatBytes(bytes ?? 0), style: muted),
        ],
      ),
    );
    return SafeArea(
      child: Padding(
        padding: const EdgeInsets.fromLTRB(20, 0, 20, 12),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text('Search offline', style: theme.textTheme.titleLarge),
            const SizedBox(height: 8),
            Text(
              'Search works without a connection, right on your phone. It just '
              'needs a one-time download.',
              style: muted,
            ),
            const SizedBox(height: 10),
            item('Addresses and places', plan.tagger.bytes),
            if (plan.categories case final categories?)
              item('Categories, like “coffee”', categories.bytes),
            const SizedBox(height: 16),
            AppButton(
              label: 'Download · ${formatBytes(plan.bytes)}',
              onPressed: () => Navigator.of(context).pop(true),
            ),
            const SizedBox(height: 4),
            AppButton(
              kind: AppButtonKind.plain,
              label: 'Not now',
              onPressed: () => Navigator.of(context).pop(false),
            ),
          ],
        ),
      ),
    );
  }
}

/// The models the first area brings, for its page to count in what it needs: null once
/// they've been asked for ([geocoderModelsOffered]), if they're already there or under
/// way, if the release has none, or if it can't be read (offline, say).
Future<GeocoderModelsPlan?> geocoderModelsToRequest(
  SettingsStore settings,
  OfflineDownloads downloads,
) async {
  try {
    if (await settings.get(geocoderModelsOffered)) return null;
    if (await downloads.watchGeocoderModels().first != null) return null;
    return await downloads.planGeocoderModels(geocoderModelLanguage());
  } on Object catch (e) {
    debugPrint('offline: planning the geocoder models: $e');
    return null;
  }
}

/// Starts downloading the geocoder's models in the background, without asking, once the
/// first area has started downloading: an area is for offline use, and offline search
/// needs them. [plan] is what [geocoderModelsToRequest] found as the area was measured,
/// if anything; without it they're planned now. Done once: [geocoderModelsOffered] is
/// set once the download has started, is already there or under way, or the release
/// has no models. If the release can't be read (offline, say), the next area tries
/// again. After that, the Offline tab's row offers them.
Future<void> requestGeocoderModels(
  SettingsStore settings,
  OfflineDownloads downloads, {
  GeocoderModelsPlan? plan,
}) async {
  if (await settings.get(geocoderModelsOffered)) return;
  try {
    if (await downloads.watchGeocoderModels().first == null) {
      plan ??= await downloads.planGeocoderModels(geocoderModelLanguage());
      if (plan != null) await downloads.startGeocoderModels(plan);
    }
    await settings.set(geocoderModelsOffered, true);
  } on Object catch (e) {
    debugPrint('offline: requesting the geocoder models: $e');
  }
}

/// As the app starts, requests the models ([requestGeocoderModels]) for an install that
/// already has an area downloaded but never had them asked for: one from before they
/// came with the first area. Asks nothing of the network otherwise, nor while
/// [offline] (offline mode is on); the next start tries again.
Future<void> requestGeocoderModelsForAreas(
  SettingsStore settings,
  OfflineDownloads downloads, {
  required Future<bool> Function() offline,
}) async {
  try {
    if (await settings.get(geocoderModelsOffered)) return;
    final regions = await downloads.regions();
    if (!regions.any((r) => r.kind == RegionKind.explicit)) return;
    if (await offline()) return;
  } on Object catch (e) {
    debugPrint('offline: reading the areas for the geocoder models: $e');
    return;
  }
  await requestGeocoderModels(settings, downloads);
}

/// The Offline tab's row for the models, under the search toggle: Download until
/// they're downloaded, then their progress, or Retry if they failed. Nothing once
/// they're ready, or in a build without downloads.
class GeocoderModelsRow extends StatefulWidget {
  const GeocoderModelsRow({super.key});

  @override
  State<GeocoderModelsRow> createState() => _GeocoderModelsRowState();
}

class _GeocoderModelsRowState extends State<GeocoderModelsRow> {
  OfflineDownloads? _downloads;
  StreamSubscription<RegionProgress?>? _watch;

  /// The models' region, once watched; null in it while there's none.
  ({RegionProgress? region})? _models;
  bool _planning = false;
  bool _opening = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (_opening) return;
    _opening = true;
    unawaited(_open(OfflineScope.of(context).downloads));
  }

  Future<void> _open(Future<OfflineDownloads?> opening) async {
    final downloads = await opening;
    if (downloads == null || !mounted) return;
    _downloads = downloads;
    _watch = downloads.watchGeocoderModels().listen((region) {
      if (mounted) setState(() => _models = (region: region));
    });
  }

  @override
  void dispose() {
    _watch?.cancel();
    super.dispose();
  }

  Future<void> _offer() async {
    final downloads = _downloads!;
    setState(() => _planning = true);
    GeocoderModelsPlan? plan;
    try {
      plan = await downloads.planGeocoderModels(geocoderModelLanguage());
    } on Object catch (e) {
      debugPrint('offline: planning the geocoder models: $e');
    }
    if (!mounted) return;
    setState(() => _planning = false);
    if (plan == null) {
      showToast(context, "Couldn't reach the download server");
      return;
    }
    await offerGeocoderModels(context, downloads, plan);
  }

  @override
  Widget build(BuildContext context) {
    final models = _models;
    if (models == null) return const SizedBox.shrink();
    final region = models.region;
    if (region?.state == RegionState.ready) return const SizedBox.shrink();
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    final colors = theme.colorScheme;
    final failed = region?.state == RegionState.failed;
    final small = theme.textTheme.bodySmall?.copyWith(
      color: failed ? colors.error : colors.onSurfaceVariant,
    );
    final downloading =
        region != null && !failed && region.state != RegionState.deleting;
    final status = switch (region?.state) {
      null || RegionState.deleting => 'One-time download',
      RegionState.failed => 'Download failed',
      RegionState.installing => 'Finishing…',
      _ =>
        region!.bytesTotal > 0
            ? 'Downloading · ${formatBytes(region.bytesDone)} of '
                  '${formatBytes(region.bytesTotal)}'
            : 'Downloading…',
    };
    final Widget? trailing = switch (region?.state) {
      null || RegionState.deleting =>
        _planning
            ? (cupertino
                  ? const CupertinoActivityIndicator()
                  : const SizedBox.square(
                      dimension: 20,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    ))
            : AppButton(
                kind: AppButtonKind.plain,
                label: 'Download',
                onPressed: _offer,
              ),
      RegionState.failed => AppButton(
        kind: AppButtonKind.plain,
        label: 'Retry',
        onPressed: () => unawaited(_downloads!.retry(region!.id)),
      ),
      _ => null,
    };
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: AppListSection(
        children: [_row(context, region, trailing, status, small, downloading)],
      ),
    );
  }

  Widget _row(
    BuildContext context,
    RegionProgress? region,
    Widget? trailing,
    String status,
    TextStyle? small,
    bool downloading,
  ) {
    final cupertino = isCupertinoOf(context);
    final colors = Theme.of(context).colorScheme;
    final failed = region?.state == RegionState.failed;
    return AppListTile(
      leading: Icon(
        failed
            ? (cupertino
                  ? CupertinoIcons.exclamationmark_circle
                  : Icons.error_outline)
            : (cupertino ? CupertinoIcons.arrow_down : Icons.download),
        color: failed
            ? colors.error
            : (cupertino ? colors.primary : colors.onSurfaceVariant),
      ),
      title: const Text('Offline search'),
      subtitle: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(status, style: small),
          if (downloading)
            Padding(
              padding: const EdgeInsets.only(top: 6, bottom: 2),
              child: ClipRRect(
                borderRadius: BorderRadius.circular(2),
                child: LinearProgressIndicator(
                  value:
                      region!.bytesTotal > 0 &&
                          region.state != RegionState.installing
                      ? region.bytesDone / region.bytesTotal
                      : null,
                  minHeight: 4,
                  backgroundColor: colors.onSurface.withValues(alpha: 0.08),
                ),
              ),
            ),
        ],
      ),
      trailing: trailing,
    );
  }
}
