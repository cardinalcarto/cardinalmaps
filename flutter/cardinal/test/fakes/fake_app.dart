import 'dart:convert';
import 'dart:typed_data';

import 'package:cardinal/directions/transit_plan.dart'
    show Journey, TransitAccess, TransitRoute;
import 'package:cardinal/explore/explore.dart';
import 'package:cardinal/go/go_bubble.dart';
import 'package:cardinal/go/go_controller.dart';
import 'package:cardinal/go/go_directions.dart';
import 'package:cardinal/go/go_scope.dart';
import 'package:cardinal/go/go_start.dart';
import 'package:cardinal/navigation/shared_fixes.dart';

import 'package:cardinal/directions/route_source.dart';
import 'package:cardinal/geocoder/geocoder.dart';
import 'package:cardinal/geocoder/search_index.dart';
import 'package:cardinal/home/navigation_bar.dart';
import 'package:cardinal/home/welcome.dart';
import 'package:cardinal/l10n/app_localizations.dart';
import 'package:cardinal/map/attribution.dart';
import 'package:cardinal/map/buttons.dart';
import 'package:cardinal/map/location.dart';
import 'package:cardinal/map/map.dart';
import 'package:cardinal/map/map_drawing.dart';
import 'package:cardinal/map/overlays.dart';
import 'package:cardinal/navigation/navigation_controller.dart';
import 'package:cardinal/navigation/navigation_page.dart';
import 'package:cardinal/navigation/navigation_scope.dart';
import 'package:cardinal/offline/downloads/engine.dart';
import 'package:cardinal/offline/historical_traffic.dart';
import 'package:cardinal/offline/traffic_controls.dart';
import 'package:cardinal/offline/offline_mode.dart';
import 'package:cardinal/offline/offline_scope.dart';
import 'package:cardinal/offline/release_updates.dart';
import 'package:cardinal/place/wikimedia.dart';
import 'package:cardinal/premium/entitlements.dart';
import 'package:cardinal/premium/purchases.dart';
import 'package:cardinal/routes.dart';
import 'package:cardinal/settings/settings_button.dart';
import 'package:cardinal/share_links.dart';
import 'package:cardinal/shared_maps/controller.dart';
import 'package:cardinal/sheet/sheet.dart';
import 'package:cardinal/speech/speech_download.dart';
import 'package:cardinal/store/store.dart';
import 'package:cardinal/transit/nearby_page.dart';
import 'package:cardinal/transit/nearby_source.dart';
import 'package:cardinal/transit/vehicle_markers.dart';
import 'package:cardinal/ui/glass.dart';
import 'package:cardinal/ui/startup_offers.dart';
import 'package:cardinal/ui/theme.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:go_router/go_router.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart' show SpriteImageInput;

import 'fake_geocoder.dart';
import 'fake_map.dart';
import 'fake_navigation.dart';
import 'fake_location.dart';
import 'fake_nearby.dart';
import 'fake_place_store.dart';
import 'fake_routes.dart';
import 'fake_saved_store.dart';
import 'fake_transit.dart';

const appScreen = Size(400, 800);
const appNavigationBar = 24.0;
const appBarHeight = AppNavigationBar.materialHeight;

/// The visible snack bar, excluding its transparent positioning margin.
Rect snackBarRect(WidgetTester tester) => tester.getRect(
  find
      .descendant(of: find.byType(SnackBar), matching: find.byType(Material))
      .first,
);

/// Vehicle markers without drawing them, which a widget test can't wait for: a pixel
/// each, by the names the device's would have.
Future<List<SpriteImageInput>> fakeVehicleMarkers(TransitRoute? route) async =>
    [
      for (final name in [vehicleMarkerName(route), vehicleHeadingName(route)])
        SpriteImageInput(
          name: name,
          pixels: Uint8List(4),
          width: 1,
          height: 1,
          pixelRatio: 1,
        ),
    ];

/// Go mode that's never started, for a test that doesn't follow a trip.
GoController _idleGo(TransitSource transit) {
  final go = GoController(
    location: SharedFixes(FakeNavigationLocation()),
    planner: const _NoPlanner(),
    source: transit,
  );
  addTearDown(go.dispose);
  return go;
}

class _NoPlanner implements GoPlanner {
  const _NoPlanner();

  @override
  Future<Journey?> fromHere({
    required LngLat from,
    required LngLat to,
    required TransitAccess access,
  }) async => null;

  @override
  Future<Journey?> fromRide({
    required RideOrigin from,
    required LngLat to,
    required TransitAccess access,
  }) async => null;
}

/// A store of fakes.
Store fakeStore() {
  final places = FakePlaceStore();
  return Store.withoutDatabase(places: places, saved: FakeSavedStore(places));
}

/// The app's real sheet pages and navigation bar, over a blank body, starting at
/// [location], in a window of [size].
Future<GoRouter> pumpFakeApp(
  WidgetTester tester, {
  Store? store,
  ExploreSource? exploreSource,
  String location = '/',
  RouteSource? routes,
  TransitSource? transit,
  NearbyTransitSource? nearby,
  DateTime Function()? clock,
  VehicleMarkerPainter? vehicleMarkers,
  LocationSource? locationSource,
  FakeMap? map,
  Widget mapBody = const SizedBox.expand(),
  MapOverlays? overlays,
  MapDrawing? drawing,
  Future<OfflineDownloads?>? downloads,
  HistoricalTraffic? traffic,
  ReleaseUpdates? updates,
  Future<SearchIndex?>? search,
  Future<int> Function()? freeBytes,
  TargetPlatform? platform,
  NavigationController? navigation,
  Geocoder? online,
  Geocoder? offline,
  bool offerWelcome = false,
  bool offerSpeech = false,
  bool locationButton = false,
  bool mapButtons = false,
  bool settingsButton = false,
  bool attribution = false,
  Entitlements? entitlements,
  OfflineMode? offlineMode,
  SharedMaps? sharedMaps,
  Wikimedia? wikimedia,
  GoController? go,
  Brightness brightness = Brightness.light,
  Size size = appScreen,
}) async {
  final here = locationSource ?? FakeLocation();
  tester.view
    ..physicalSize = size * 2
    ..devicePixelRatio = 2
    ..padding = const FakeViewPadding(bottom: appNavigationBar * 2)
    ..viewPadding = const FakeViewPadding(bottom: appNavigationBar * 2);
  addTearDown(tester.view.reset);
  final routeSource = routes ?? FakeRoutes();
  final navigationController = navigation ?? fakeNavigationController();
  final goController = go ?? _idleGo(transit ?? FakeTransit());
  final goDirections = GoDirections(
    go: goController,
    navigation: navigationController,
    routes: routeSource,
  );
  addTearDown(goDirections.dispose);
  final router = GoRouter(
    initialLocation: location,
    routes: [
      ShellRoute(
        observers: [sheetPages],
        builder: (context, state, child) {
          final scaffold = GoBubbleLayer(
            child: Scaffold(
              resizeToAvoidBottomInset: false,
              body: SheetScaffold(
                body: mapBody,
                floating: NavigationLayer(
                  child: Stack(
                    fit: StackFit.expand,
                    children: [
                      MapDrawingLayer(
                        // With its offer of your location at startup, if the test
                        // wants it.
                        child: Stack(
                          fit: StackFit.expand,
                          children: [
                            if (mapButtons)
                              MapButtons(
                                location: MyLocationButton(source: here),
                              ),
                            if (locationButton) MyLocationButton(source: here),
                            if (settingsButton) const SettingsButton(),
                          ],
                        ),
                      ),
                      // The map's credits, as the app has them, if the test wants
                      // them.
                      if (attribution) const MapAttribution(),
                      if (traffic != null) const TrafficDownloadPrompt(),
                    ],
                  ),
                ),
                bottomBar: const AppNavigationBar(),
                bottomBarHeight: AppNavigationBar.heightOf(context),
                backdrop: sheetGlassOf(context),
                sheet: child,
              ),
            ),
          );
          // As the app offers them, if the test wants the offers.
          final speech = offerSpeech
              ? SpeechDownloadPrompt(child: scaffold)
              : scaffold;
          final welcome = offerWelcome ? WelcomePrompt(child: speech) : speech;
          // The app's startup offers, each waiting for the ones before it.
          return StartupOffersHost(child: welcome);
        },
        routes: sheetRoutes(exploreSource: exploreSource),
      ),
      settingsRoute(),
    ],
  );
  addTearDown(router.dispose);
  // Ahead of the router, as `main.dart` adds it.
  final shares = ShareLinkObserver(router);
  WidgetsBinding.instance.addObserver(shares);
  addTearDown(() => WidgetsBinding.instance.removeObserver(shares));
  final link = GoLinkObserver(router: router, go: goController);
  WidgetsBinding.instance.addObserver(link);
  addTearDown(() => WidgetsBinding.instance.removeObserver(link));
  await tester.pumpWidget(
    PremiumScope(
      // A build without a store, unless the test gives entitlements.
      entitlements: entitlements ?? Entitlements(const NoPurchases()),
      // Search on the device, unless the test says otherwise.
      child: OfflineModeScope(
        mode: offlineMode ?? OfflineMode.fixed(true),
        child: StoreScope(
          store: store ?? fakeStore(),
          child: GeocoderScope(
            online:
                online ??
                OnlineGeocoder(
                  Uri.parse('http://localhost:3000'),
                  client: MockClient(
                    (_) async =>
                        http.Response(jsonEncode({'results': []}), 200),
                  ),
                ),
            offline: offline ?? FakeGeocoder(),
            child: DirectionsScope(
              routes: routeSource,
              transit: transit ?? FakeTransit(),
              location: here,
              clock: clock ?? DateTime.now,
              child: MapScope(
                controller: map ?? FakeMap(),
                overlays: overlays ?? MapOverlays(),
                drawing: drawing ?? MapDrawing(),
                child: OfflineScope(
                  // A build without downloads, unless the test gives some.
                  downloads: downloads ?? Future.value(),
                  traffic: traffic,
                  updates: updates,
                  search: search,
                  freeBytes: freeBytes ?? () async => 64 * 1000 * 1000 * 1000,
                  child: NavigationScope(
                    controller: navigationController,
                    screen: NavigationScreen(),
                    child: GoScope(
                      controller: goController,
                      directions: goDirections,
                      child: NearbyTransitScope(
                        source: nearby ?? FakeNearbySource(),
                        clock: clock ?? DateTime.now,
                        vehicleMarkers: vehicleMarkers ?? fakeVehicleMarkers,
                        child: _withSharedMaps(
                          sharedMaps,
                          _withWikimedia(
                            wikimedia,
                            MaterialApp.router(
                              debugShowCheckedModeBanner: false,
                              // The app's theme for [platform], or the test's default theme.
                              theme:
                                  platform == null &&
                                      brightness == Brightness.light
                                  ? null
                                  : appTheme(brightness, platform: platform),
                              routerConfig: router,
                              // The app's strings, as `main.dart` gives them.
                              localizationsDelegates:
                                  AppLocalizations.localizationsDelegates,
                              supportedLocales:
                                  AppLocalizations.supportedLocales,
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
  await tester.pumpAndSettle();
  return router;
}

/// [child] with [wikimedia], as `main.dart` gives it; without one, places aren't looked
/// up on Wikimedia.
Widget _withWikimedia(Wikimedia? wikimedia, Widget child) => wikimedia == null
    ? child
    : WikimediaScope(wikimedia: wikimedia, child: child);

Widget _withSharedMaps(SharedMaps? maps, Widget child) =>
    maps == null ? child : SharedMapsScope(maps: maps, child: child);
