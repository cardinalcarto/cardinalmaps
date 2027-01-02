import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';

import 'package:flutter/services.dart';
import 'package:go_router/go_router.dart';
import 'package:path_provider/path_provider.dart';
import 'package:material_ui/material_ui.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:routing/routing.dart'
    show SessionCommand, SessionLogSource, freeBytes, initRouting;
import 'package:sparkle/sparkle.dart';

import 'car/car_destinations.dart';
import 'car/car_link.dart';
import 'car/car_screen.dart';
import 'config.dart';
import 'developer/session_logs.dart';
import 'directions/map_requests.dart';
import 'directions/online_routing.dart';
import 'directions/route_source.dart';
import 'explore/explore_licenses.dart';
import 'geocoder/geocoder.dart';
import 'geocoder/offline_geocoder.dart';
import 'go/go_controller.dart';
import 'go/go_directions.dart';
import 'go/go_planner.dart';
import 'go/go_scope.dart';
import 'go/go_start.dart';
import 'go/live_activity.dart';
import 'go/trip_live_activity.dart';
import 'l10n/app_localizations.dart';
import 'l10n/lookup.dart';
import 'logging/log_capture.dart';
import 'logging/native_log.dart';
import 'map/location.dart';
import 'map/map.dart';
import 'map/map_drawing.dart';
import 'map/map_fonts.dart';
import 'map/overlays.dart';
import 'map/viewport.dart';
import 'navigation/road_matcher.dart';
import 'navigation/navigation_controller.dart';
import 'navigation/navigation_location.dart';
import 'navigation/navigation_notification.dart';
import 'navigation/navigation_scope.dart';
import 'navigation/session_recorder.dart';
import 'navigation/shared_fixes.dart';
import 'navigation/trip_notification.dart';
import 'navigation/speech.dart';
import 'offline/downloads/bucket.dart';
import 'offline/downloads/geometry.dart';
import 'offline/geocoder_models.dart';
import 'offline/historical_traffic.dart';
import 'offline/offline_area.dart';
import 'offline/offline_mode.dart';
import 'offline/offline_scope.dart';
import 'offline/realtime.dart';
import 'offline/release_updates.dart';
import 'place/wikimedia.dart';
import 'premium/entitlements.dart';
import 'premium/purchases.dart';
import 'premium/redemption.dart';
import 'premium/revenuecat.dart';
import 'premium/sideload.dart';
import 'routes.dart';
import 'share_links.dart';
import 'shared_maps/controller.dart';
import 'sharing/installation.dart';
import 'speech/navigation_voice_page.dart';
import 'speech/pocket_speaker.dart';
import 'speech/speech_licenses.dart';
import 'speech/user_voices.dart';
import 'speech/voice_moderation.dart';
import 'speech/voice_recorder.dart';
import 'speech/voice_share.dart';
import 'store/legacy_traffic.dart';
import 'store/store.dart';
import 'transit/nearby_page.dart';
import 'transit/nearby_source.dart';
import 'ui/glass.dart';
import 'ui/theme.dart';

/// The simulated trip navigation follows, with `CARDINAL_SIMULATE_NAVIGATION`, for
/// development tools to steer (see [SimulatedTripLocation]); null otherwise.
SimulatedTripLocation? simulatedTrip;

/// The trip's Android notification, on Android; null elsewhere. A tap on it while go
/// mode runs shows go mode's screen, and its Directions turn-by-turn for the leg on the
/// streets the rider is on ([TripNotification.onOpenGo], [TripNotification.onDirections]).
TripNotification? tripNotification;

/// What the engine that draws a car's screen runs in [main]'s place (see
/// `car_screen.dart`); `CarPlaySceneDelegate.swift` and `CarMapSurface.kt` start it by
/// this name.
@pragma('vm:entry-point')
void carMain() => runCarScreen();

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  registerMapFontLicenses();
  registerSpeechLicenses();
  if (defaultTargetPlatform == TargetPlatform.iOS ||
      defaultTargetPlatform == TargetPlatform.android) {
    registerExploreLicenses();
  }
  // Draw under the system bars; the sheet keeps its content clear of them. Asked again
  // each time the app comes to the screen: on Android this may have started for a car,
  // with no screen of the phone's to ask it of yet (see `AppEngine.kt`).
  SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);
  AppLifecycleListener(
    onResume: () =>
        SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge),
  );
  final store = Store.open();
  unawaited(store.prune());
  unawaited(clearLegacyTrafficData(getApplicationSupportDirectory));
  final map = SparkleMapController();
  // The store this build buys from, if any, which answers from its cache at once.
  final purchases = purchasesForThisBuild(store.settings);
  final entitlements = Entitlements(purchases);
  unawaited(entitlements.start());
  // The sideload flavor's store asks again when the app comes back to the front, as
  // RevenueCat's SDK does for the others.
  if (purchases is SideloadPurchases) {
    AppLifecycleListener(onResume: () => unawaited(purchases.resumed()));
  }
  // Migrated from search's old Offline/Online choice first, then followed.
  final offlineMode = OfflineMode(store.settings);
  Future<String> supportFolder(String name) async =>
      '${(await getApplicationSupportDirectory()).path}/$name';
  final sharedMaps = SharedMaps(
    folder: SharingInstallation.mapFolder,
    installation: SharingInstallation.instance,
    offline: offlineMode,
    entitlements: entitlements,
    server: deliveryUrl,
  );
  unawaited(sharedMaps.start());
  final traffic = releasesUrl.isEmpty
      ? null
      : HistoricalTraffic(
          settings: store.settings,
          entitlements: entitlements,
          mode: offlineMode,
          hasHostedRouter: routingUrl.isNotEmpty,
          bucket: Bucket(Uri.parse(releasesUrl)),
          directory: () => supportFolder('schedule-priors'),
        );
  if (traffic != null) {
    AppLifecycleListener(onResume: () => unawaited(traffic.refresh()));
  }
  final offline = OfflineAreas.open(traffic: traffic?.profile);
  Future<int> spaceForDownloads() async {
    await initRouting();
    return freeBytes(path: await offlineFolder());
  }

  final updates = ReleaseUpdates(
    downloads: offline.downloads,
    mode: offlineMode,
    settings: store.settings,
    changed: offline.releasesChanged,
    freeBytes: spaceForDownloads,
  );
  unawaited(updates.start());
  AppLifecycleListener(onResume: () => unawaited(updates.check()));
  Future<MapTiles> mapTiles() => offline.tiles(offline: offlineMode.current);
  // Online while offline mode is off, from the hosted router; on the device while it's
  // on.
  final routes = ModeRouteSource(
    offline: OfflineRouteSource(
      offline.area,
      settings: store.settings,
      used: (shape) => unawaited(
        offline.downloads.then(
          (d) => d?.touchRoute([for (final p in shape) GeoPoint(p.lat, p.lng)]),
        ),
      ),
    ),
    online: routingUrl.isEmpty
        ? null
        : OnlineRouteSource(
            OnlineRouter(Uri.parse(routingUrl)),
            settings: store.settings,
          ),
    offlineMode: offlineMode,
  );
  final transitRouter = transitUrl.isEmpty
      ? null
      : OnlineRouter(Uri.parse(transitUrl));
  // Turn-by-turn and go mode take the same fixes: a transfer needs both.
  final fixes = SharedFixes(
    simulateNavigation
        ? simulatedTrip = SimulatedTripLocation()
        : deviceNavigationSource(),
  );
  // Developer mode can record turn-by-turn sessions to list and share.
  final sessionLogs = SessionLogs.platform();
  // Start watching the setting at launch to clear old recordings even
  // when the user never starts another trip.
  final recorder = RustSessionRecorder(
    logs: sessionLogs,
    settings: store.settings,
    package: PackageInfo.fromPlatform(),
    routingRelease: () async => (await offline.area())?.routingRelease ?? '',
    simulated: simulateNavigation,
  );
  // The app's own log and uncaught errors go into the trip being recorded.
  LogCapture(
    (level, message) => recorder.text(level, SessionLogSource.dart, message),
  ).install();
  // So do the Android app's log lines.
  if (defaultTargetPlatform == TargetPlatform.android) {
    NativeLogs(recorder.text).listen();
  }
  // And the app's comings and goings while one is recorded.
  AppLifecycleListener(
    onStateChange: (state) =>
        recorder.command(SessionCommand.lifecycle, detail: state.name),
  );
  // Voices the user made, in the support folder's `voices`.
  final userVoices = FileUserVoices(() => supportFolder('voices'));
  // On a phone, speech synthesis speaks once its data is downloaded, and the platform's
  // voice until then; the user's voices only while premium allows them. It says
  // Settings' samples of voices too, with the same engine.
  final pocketSpeaker = switch (defaultTargetPlatform) {
    TargetPlatform.android || TargetPlatform.iOS => PocketSpeaker(
      platform: PlatformSpeaker(),
      downloads: offline.downloads,
      settings: store.settings,
      userVoicePath: userVoices.path,
      canUseUserVoices: () => entitlements.allows(PremiumFeature.userVoices),
      userVoicesAllowance: entitlements,
    ),
    _ => null,
  };
  // The microphone, for Clone a voice, where voices can be made: on a phone.
  final voiceRecorder = pocketSpeaker == null ? null : PlatformVoiceRecorder();
  final navigation = NavigationController(
    routes: routes,
    location: fixes,
    // flutter_tts has no Linux engine.
    speaker:
        pocketSpeaker ??
        switch (defaultTargetPlatform) {
          TargetPlatform.linux => const LogSpeaker(),
          _ => PlatformSpeaker(),
        },
    screen: const PlatformScreenWake(),
    matcher: OfflineRoadMatcher(offline.area),
    settings: store.settings,
    recorder: recorder,
  );
  if (simulatedTrip case final simulated?) {
    navigation.addListener(
      () => simulated.route.value = navigation.route?.navigable,
    );
  }
  // Directions, go mode and nearby transit share each area's real-time messages,
  // fetched in offline mode too while live transit is on.
  final realtime = AreaRealtimeFeeds(
    offline: offlineMode.realtimeOff,
    offlineMode: offlineMode.current,
  );
  final transit = ModeTransitSource(
    offline: OfflineTransitSource(offline.area, realtime),
    online: transitRouter == null ? null : OnlineTransitSource(transitRouter),
    offlineMode: offlineMode,
  );
  // Go mode follows a transit trip on the same fixes as turn-by-turn, planning on the
  // device as directions do.
  final go = GoController(
    location: fixes,
    planner: TransitGoPlanner(transit),
    source: transit,
  );
  // Turn-by-turn for go mode's walks and rides on the streets, closed as go mode takes
  // the rider past them.
  final goDirections = GoDirections(
    go: go,
    navigation: navigation,
    routes: routes,
  );
  // On Android, the notification that keeps turn-by-turn and go mode going with the
  // screen off, and go mode's alerts.
  if (defaultTargetPlatform == TargetPlatform.android) {
    tripNotification = TripNotification(
      controller: navigation,
      fixes: fixes,
      go: go,
      speechIdle: () => pocketSpeaker!.idle,
      notifier: AndroidNavigationNotifier(),
      settings: store.settings,
    )..start();
  }
  // On iOS, go mode's Live Activity, worded as the Android notification is.
  TripLiveActivity? tripLiveActivity;
  if (defaultTargetPlatform == TargetPlatform.iOS) {
    tripLiveActivity = TripLiveActivity(
      go: go,
      activity: ChannelGoLiveActivity(),
      appName: appFlavor == 'beta' ? 'Cardinal Beta' : 'Cardinal',
      settings: store.settings,
    )..start();
  }
  final nearby = ModeNearbySource(
    offline: OfflineNearbySource(offline.area, realtime),
    online: transitRouter == null ? null : OnlineNearbySource(transitRouter),
    offlineMode: offlineMode,
  );
  final offlineGeocoder = OfflineGeocoder(
    index: offline.search,
    models: () async =>
        await (await offline.downloads)?.geocoderModelFiles() ??
        (tagger: null, categories: null),
  );
  // It opens again with the models once they're downloaded.
  unawaited(offline.downloads.then((d) => d?.addListener(offlineGeocoder)));
  // Search models for an install whose areas came before they came with the first.
  unawaited(
    offline.downloads.then(
      (d) => d == null
          ? null
          : requestGeocoderModelsForAreas(
              store.settings,
              d,
              offline: offlineMode.current,
            ),
    ),
  );
  final onlineGeocoder = OnlineGeocoder(Uri.parse(geocoderUrl));
  final router = appRouter(map);
  // A car's screen shows the trip too, when one's connected: CarPlay or Android Auto.
  // With no trip it shows where you are, and starts trips to saved and recent places.
  // All of it runs here, not in the widgets: a car can start this engine without the
  // phone's screen.
  if (defaultTargetPlatform == TargetPlatform.iOS ||
      defaultTargetPlatform == TargetPlatform.android) {
    CarLink(
      controller: navigation,
      settings: store.settings,
      tiles: mapTiles,
      tileChanges: offline.tileChanges,
      offlineMode: offlineMode,
      // Where you are, as last known: free drive moves it from there once it has a
      // fix. Without one, where the phone's map is, or was.
      view: () async =>
          switch (await const GeolocatorSource().lastKnown()) {
            final here? => MapViewport(
              lng: here.lng,
              lat: here.lat,
              zoom: carOpeningMaxZoom,
            ),
            null => null,
          } ??
          MapViewport.of(map) ??
          openingView(await store.settings.get(savedViewport)),
      freeDrive: true,
      freeDriveInBackground: defaultTargetPlatform == TargetPlatform.iOS,
      endTripCarLeaves: defaultTargetPlatform == TargetPlatform.iOS,
      unattendedArrivalTimeout: defaultTargetPlatform == TargetPlatform.android
          ? arrivedTimeout
          : null,
      destinations: CarDestinations(
        controller: navigation,
        saved: store.saved,
        recents: store.recentSearches,
        routes: routes,
        location: const GeolocatorSource(),
        words: deviceLocalizations,
        search: (query, focus, abort) async {
          final geocoder = await offlineMode.current()
              ? offlineGeocoder
              : onlineGeocoder;
          return geocoder.search(
            query,
            focus: focus,
            lang: PlatformDispatcher.instance.locale.toLanguageTag(),
            limit: 5,
            abort: abort,
          );
        },
        onTripStarted: defaultTargetPlatform == TargetPlatform.android
            ? () => showCarNavigation(router, navigation)
            : null,
      ),
    ).start();
  }
  // The sideload flavor's purchases arrive as links, whatever the app is showing.
  unawaited(
    RedemptionLinks(
      entitlements: entitlements,
      scheme: revenueCatSideloadScheme,
      say: toastOver(router.routerDelegate.navigatorKey),
    ).start(),
  );
  // What Wikipedia and Wikidata say of places, kept for the session.
  final wikimedia = HttpWikimedia();
  WidgetsBinding.instance.addObserver(ShareLinkObserver(router));
  // A tap on go mode's iOS Live Activity, which opens the app with go mode's link.
  WidgetsBinding.instance.addObserver(GoLinkObserver(router: router, go: go));
  // A tap on the approach alert posted in the Live Activity's place, without one.
  tripLiveActivity?.onOpenGo = () => showGoScreen(router);
  if (tripNotification case final notification?) {
    notification
      ..onOpenGo = (() => showGoScreen(router))
      ..onDirections = (() => openGoDirections(router, goDirections));
  }
  runApp(
    PremiumScope(
      entitlements: entitlements,
      child: OfflineModeScope(
        mode: offlineMode,
        child: StoreScope(
          store: store,
          child: GeocoderScope(
            online: onlineGeocoder,
            offline: offlineGeocoder,
            child: DirectionsScope(
              routes: routes,
              transit: transit,
              location: const GeolocatorSource(),
              child: MapScope(
                controller: map,
                overlays: MapOverlays(),
                drawing: MapDrawing(),
                tiles: mapTiles,
                tileChanges: offline.tileChanges,
                child: OfflineScope(
                  downloads: offline.downloads,
                  traffic: traffic,
                  search: offline.search,
                  freeBytes: spaceForDownloads,
                  updates: updates,
                  child: NavigationScope(
                    controller: navigation,
                    screen: NavigationScreen(),
                    child: GoScope(
                      controller: go,
                      directions: goDirections,
                      child: NearbyTransitScope(
                        source: nearby,
                        // The user's voices, and samples of voices for Settings;
                        // on a phone, making voices from recordings too.
                        child: SpeechScope(
                          voices: userVoices,
                          samples: pocketSpeaker,
                          cloning: pocketSpeaker,
                          recorder: voiceRecorder,
                          // Wikipedia and Wikidata for the place card, never
                          // offline.
                          child: WikimediaScope(
                            wikimedia: wikimedia,
                            child: SessionLogsScope(
                              logs: sessionLogs,
                              child: VoiceNoticeAlerts(
                                navigator: router.routerDelegate.navigatorKey,
                                service: VoiceSharing.instance,
                                settings: store.settings,
                                onTrip: tripUnderWay,
                                child: SharedMapsScope(
                                  maps: sharedMaps,
                                  child: GlassPreferences(
                                    child: MainApp(router: router),
                                  ),
                                ),
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    ),
  );
  // Nearby transit's timetables open once the first frame is out, so the launch doesn't
  // wait for them, and the tab's first answer doesn't either. They open on the routing
  // library's threads.
  SchedulerBinding.instance.addPostFrameCallback((_) => nearby.prepare());
  // Directions and places other apps ask for: from Maps, and as the default navigation
  // app. Taken once the first frame is out, so the router has restored where the app
  // was, and the request goes over it.
  if (defaultTargetPlatform == TargetPlatform.iOS ||
      defaultTargetPlatform == TargetPlatform.android) {
    SchedulerBinding.instance.addPostFrameCallback(
      (_) => unawaited(
        MapRequests(
          router: router,
          places: store.places,
          offline: offlineGeocoder,
          online: onlineGeocoder,
          offlineMode: offlineMode,
          location: const GeolocatorSource(),
          tripInProgress: defaultTargetPlatform == TargetPlatform.android
              ? () =>
                    navigation.state != NavigationState.idle ||
                    go.state != GoState.idle
              : null,
          endTrip: () async {
            if (navigation.state != NavigationState.idle) {
              await navigation.end();
            }
          },
          lang: PlatformDispatcher.instance.locale.toLanguageTag(),
        ).start(),
      ),
    );
  }
}

class MainApp extends StatefulWidget {
  const MainApp({super.key, required this.router});

  final GoRouter router;

  @override
  State<MainApp> createState() => _MainAppState();
}

class _MainAppState extends State<MainApp> {
  // Android registers predictive Back on the activity. A new activity attached
  // to this engine gets no navigation notification until the stack changes.
  bool _handlesBack = false;
  AppLifecycleListener? _lifecycle;

  @override
  void initState() {
    super.initState();
    if (defaultTargetPlatform == TargetPlatform.android) {
      _lifecycle = AppLifecycleListener(onResume: _updateBack);
    }
  }

  void _updateBack() {
    if (WidgetsBinding.instance.lifecycleState != AppLifecycleState.detached) {
      unawaited(SystemNavigator.setFrameworkHandlesBack(_handlesBack));
    }
  }

  bool _navigationChanged(NavigationNotification notification) {
    _handlesBack = notification.canHandlePop;
    _updateBack();
    return true;
  }

  @override
  void dispose() {
    _lifecycle?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return MaterialApp.router(
      // Restores where the app was when the system ends it in the background.
      restorationScopeId: 'app',
      debugShowCheckedModeBanner: false,
      theme: appTheme(Brightness.light),
      darkTheme: appTheme(Brightness.dark),
      routerConfig: widget.router,
      onNavigationNotification: _lifecycle == null ? null : _navigationChanged,
      // English only for now; other languages come as reviewed translations do.
      localizationsDelegates: AppLocalizations.localizationsDelegates,
      supportedLocales: AppLocalizations.supportedLocales,
    );
  }
}
