import 'dart:async';

import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoPage;
import 'package:flutter/services.dart' show appFlavor;
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';

import 'developer/session_logs_page.dart';
import 'directions/directions.dart';
import 'directions/directions_page.dart';
import 'directions/followed_journey.dart';
import 'directions/route_source.dart' show TravelMode;
import 'directions/steps_page.dart';
import 'directions/trip_details_page.dart';
import 'explore/explore.dart';
import 'explore/explore_sheet.dart';
import 'go/go_bubble.dart';
import 'go/go_page.dart';
import 'home/navigation_bar.dart';
import 'home/welcome.dart';
import 'map/attribution.dart';
import 'map/buttons.dart';
import 'map/map.dart';
import 'map/map_drawing.dart';
import 'map/overlays.dart';
import 'navigation/navigation_controller.dart';
import 'navigation/navigation_page.dart';
import 'offline/download_page.dart';
import 'offline/offline_page.dart';
import 'offline/traffic_controls.dart';
import 'place/all_tags_page.dart';
import 'place/facts_page.dart';
import 'place/place_page.dart';
import 'saved/saved_page.dart';
import 'search/search_sheet.dart';
import 'settings/settings_button.dart';
import 'settings/settings_page.dart';
import 'shared_maps/access_page.dart';
import 'shared_maps/map_page.dart';
import 'shared_maps/maps_page.dart';
import 'shared_maps/open_place.dart';
import 'shared_maps/sheet.dart';
import 'sheet/sheet.dart';
import 'speech/clone_voice_page.dart';
import 'speech/navigation_voice_page.dart';
import 'speech/speech_download.dart';
import 'transit/nearby_page.dart';
import 'transit/nearby_transit.dart' show NearbyRoute;
import 'transit/route_detail_page.dart';
import 'ui/adaptive.dart';
import 'ui/glass.dart';
import 'ui/startup_offers.dart';

/// Explore, My Maps and Nearby transit open at 30%, or just high enough
/// to fit their header above the tab bar in a short window.
const tabSheetHeader = #tabSheetHeader;
const tabSheetFraction = .3;
const tabSheetMinimum = SheetAnchor.section(
  tabSheetHeader,
  minimumFraction: tabSheetFraction,
);

/// Tells the sheet's pages when a page covers them and when it closes again, so the
/// page under it can be as it was: see `SearchSheet`.
final sheetPages = RouteObserver<PageRoute<Object?>>();

/// Counts taps on the app bar's Search button on the search page, which is how
/// `SearchSheet` hears of them.
final searchRequests = ValueNotifier<int>(0);

/// Back to the home screen, the search page, with the sheet down out of sight: for a
/// page that leaves for home when it's pulled down out of sight
/// ([SheetContent.onCollapsed]), rather than resting there.
void goHomeCollapsed(BuildContext context) {
  SheetScaffold.controllerOf(context).arriveCollapsed();
  GoRouter.of(context).go('/');
}

/// The location of a place's screen, `/place/<id>`, for a [Place](store/store.dart) ID.
///
/// IDs such as `osm:way/123` contain a slash, so the ID is escaped; the route's `id`
/// parameter is the ID again.
String placeLocation(String id) => '/place/${Uri.encodeComponent(id)}';

/// The location of the page listing every tag of the place with [id], over its card.
String placeTagsLocation(String id) => '${placeLocation(id)}/tags';

/// The location of "Facts about this place", what Wikidata says of the place with [id],
/// over its card.
String placeFactsLocation(String id) => '${placeLocation(id)}/facts';

/// The location of the screen with directions to the place with [id]: from where you
/// are, or from the place with ID [from]; and by [mode], or as last chosen.
///
/// `/place/<id>/directions?from=<id>&mode=<mode>`, with [mode] by its name.
String directionsLocation(String id, {String? from, TravelMode? mode}) {
  final path = '${placeLocation(id)}/directions';
  final query = {'from': ?from, 'mode': ?mode?.name};
  return query.isEmpty ? path : '$path?${Uri(queryParameters: query).query}';
}

/// The location of the steps of the route selected in directions to the place with
/// [id]. The directions page pushes it with its trip, which this page shows the
/// selected route of; without one, as when the app restores it, it's directions.
String stepsLocation(String id) => '${directionsLocation(id)}/steps';

/// The location of the details of the transit journey open in directions to the place
/// with [id]. The directions page pushes it with the journey it opens; without one, as
/// when the app restores it, it's directions.
String tripDetailsLocation(String id) => '${directionsLocation(id)}/trip';

/// The location of the navigation screen, over directions to the place with [id].
String navigationLocation(String id) => '${directionsLocation(id)}/navigate';

/// A car-started trip has no directions page underneath. Keep End available
/// on the phone after disconnect, even if notifications were declined.
const carNavigationLocation = '/navigate';

void showCarNavigation(GoRouter router, NavigationController controller) {
  final trip = controller.tripId;
  // The car can start the engine before the phone has drawn a single frame.
  WidgetsBinding.instance
    ..addPostFrameCallback((_) {
      if (controller.tripId != trip ||
          controller.state == NavigationState.idle) {
        return;
      }
      if (router.state.uri.path == carNavigationLocation) return;
      unawaited(router.push(carNavigationLocation));
    })
    ..scheduleFrame();
}

/// The location of go mode's screen. It stands on its own, not under directions, as
/// it's opened from anywhere go mode runs; opened while go mode is idle, as when the
/// app restores it, it goes back at once.
const goLocation = '/go';

/// The location of the navigation screen for a walk or ride on the streets of the
/// trip go mode follows, over go mode's screen.
const goNavigationLocation = '$goLocation/navigate';

/// The link that opens go mode's screen from outside the app: tapping go mode's iOS
/// Live Activity opens the app with it (`GoActivityWidget.swift`'s `widgetURL`), and
/// `GoLinkObserver` takes it.
const goLink = appFlavor == 'beta' ? 'cardinal-beta:///go' : 'cardinal:///go';

/// The location of a nearby route's detail: [routeId] of [feed] from [stopId], on the
/// page of [headsigns] (none for the departures without one).
///
/// `/transit/route/<feed>/<route>/<stop>?headsign=…`, each ID escaped as a place's is,
/// with a `headsign` for each of the page's, in its order.
String routeDetailLocation({
  required String feed,
  required String routeId,
  required String stopId,
  required List<String> headsigns,
}) => Uri(
  path: [
    '/transit/route',
    Uri.encodeComponent(feed),
    Uri.encodeComponent(routeId),
    Uri.encodeComponent(stopId),
  ].join('/'),
  queryParameters: headsigns.isEmpty ? null : {'headsign': headsigns},
).toString();

/// Shows the place with [id], tapped on the map. It takes the place of a place card
/// already open, so that going back leaves the map's places all at once. During
/// turn-by-turn navigation, place taps are ignored rather than replacing navigation.
/// Selecting a [shared] copy opens at its usual glance, even if the same
/// POI was already open from a different list.
void openPlaceFromMap(GoRouter router, String id, {SharedPlaceSource? shared}) {
  final location = placeLocation(id);
  // Of the page on top: a pushed page isn't in the router's configuration's URI.
  final uri = router.state.uri;
  if (uri.pathSegments
      case ['place', _, 'directions', 'navigate'] ||
          ['go', 'navigate'] ||
          ['navigate']) {
    return;
  }
  final current = uri.toString();
  if (current == location && shared == null) return;
  if (current.startsWith('/place/')) {
    router.pushReplacement(location, extra: shared);
  } else {
    router.push(location, extra: shared);
  }
}

/// The app's routes: sheet pages over the map.
///
/// The app bar's pages are siblings: going to one replaces the one showing. Back on any
/// but search goes to search, which has started over.
///
/// The app restores where it was (see `MainApp`): routes carry only IDs, and what they
/// show is in the store, so restoring the location restores the screens.
GoRouter appRouter(SparkleMapController map) => GoRouter(
  restorationScopeId: 'router',
  routes: [
    ShellRoute(
      restorationScopeId: 'sheet',
      observers: [sheetPages],
      // The welcome, your location and speech synthesis's data are offered over the
      // map once it's up, one after the other.
      builder: (context, state, child) => StartupOffersHost(
        child: WelcomePrompt(
          child: SpeechDownloadPrompt(
            // Go mode's bubble, over the sheet and its pages.
            child: GoBubbleLayer(
              child: Scaffold(
                resizeToAvoidBottomInset: false,
                body: SheetScaffold(
                  body: CardinalMap(controller: map),
                  floating: const NavigationLayer(
                    child: Stack(
                      fit: StackFit.expand,
                      children: [
                        MapDrawingLayer(
                          child: Stack(
                            fit: StackFit.expand,
                            children: [MapButtons(), SettingsButton()],
                          ),
                        ),
                        MapAttribution(),
                        TrafficDownloadPrompt(),
                      ],
                    ),
                  ),
                  bottomBar: const AppNavigationBar(),
                  bottomBarHeight: AppNavigationBar.heightOf(context),
                  backdrop: sheetGlassOf(context),
                  sheet: child,
                ),
              ),
            ),
          ),
        ),
      ),
      routes: sheetRoutes(),
    ),
    settingsRoute(),
  ],
);

/// Settings over the map, with pages for session logs and the navigation voice.
GoRoute settingsRoute() => GoRoute(
  path: settingsLocation,
  pageBuilder: (context, state) =>
      _fullScreenPage(context, state, const SettingsPage()),
  routes: [
    GoRoute(
      path: 'session-logs',
      pageBuilder: (context, state) =>
          _fullScreenPage(context, state, const SessionLogsPage()),
    ),
    GoRoute(
      path: 'voice',
      pageBuilder: (context, state) => _fullScreenPage(
        context,
        state,
        // Clone a voice opens over it, outside the router: see `openCloneVoice`.
        const NavigationVoicePage(openCloneVoice: openCloneVoice),
      ),
    ),
  ],
);

/// A full-screen page for [state]'s route, restorable: iOS's on iOS, Material's
/// elsewhere.
Page<void> _fullScreenPage(
  BuildContext context,
  GoRouterState state,
  Widget child,
) => isCupertinoOf(context)
    ? CupertinoPage(
        key: state.pageKey,
        restorationId: state.pageKey.value,
        child: child,
      )
    : MaterialPage(
        key: state.pageKey,
        restorationId: state.pageKey.value,
        child: child,
      );

/// The pages of the sheet.
List<RouteBase> sheetRoutes({ExploreSource? exploreSource}) => [
  GoRoute(
    path: '/',
    // The search sheet decides its own focus: see `SearchSheet`.
    pageBuilder: (context, state) =>
        _page(state, const SearchSheet(), requestFocus: false),
    routes: [
      GoRoute(
        path: 'place/:id',
        pageBuilder: (context, state) => _page(
          state,
          PlacePage(
            // GoRouter reuses the route across external requests. The
            // place subscriptions belong to one particular destination.
            key: ValueKey(state.pathParameters['id']),
            id: state.pathParameters['id']!,
            shared: switch (state.extra) {
              final SharedPlaceSource source => source,
              _ => null,
            },
          ),
        ),
        routes: [
          GoRoute(
            path: 'tags',
            pageBuilder: (context, state) =>
                _page(state, AllTagsPage(id: state.pathParameters['id']!)),
          ),
          GoRoute(
            path: 'facts',
            pageBuilder: (context, state) =>
                _page(state, PlaceFactsPage(id: state.pathParameters['id']!)),
          ),
          GoRoute(
            path: 'directions',
            pageBuilder: (context, state) => _page(
              state,
              HidesMapOverlays(
                child: DirectionsPage(
                  key: ValueKey((
                    state.pathParameters['id'],
                    state.uri.queryParameters['from'],
                  )),
                  to: state.pathParameters['id']!,
                  from: state.uri.queryParameters['from'],
                  mode: _modeOf(state),
                ),
              ),
            ),
            routes: [
              GoRoute(
                path: 'steps',
                redirect: (context, state) => state.extra is Directions
                    ? null
                    : directionsLocation(state.pathParameters['id']!),
                pageBuilder: (context, state) => _page(
                  state,
                  HidesMapOverlays(
                    child: StepsPage(
                      directions: state.extra! as Directions,
                      to: state.pathParameters['id']!,
                    ),
                  ),
                ),
              ),
              GoRoute(
                path: 'trip',
                redirect: (context, state) => switch (state.extra) {
                  TripDetails(journey: FollowedJourney(closed: false)) => null,
                  _ => directionsLocation(state.pathParameters['id']!),
                },
                pageBuilder: (context, state) {
                  final details = state.extra! as TripDetails;
                  return _page(
                    state,
                    HidesMapOverlays(
                      child: TripDetailsPage(
                        journey: details.journey,
                        units: details.units,
                      ),
                    ),
                  );
                },
              ),
              GoRoute(
                path: 'navigate',
                pageBuilder: (context, state) => _page(
                  state,
                  const HidesMapOverlays(child: NavigationPage()),
                ),
              ),
            ],
          ),
        ],
      ),
    ],
  ),
  GoRoute(
    path: carNavigationLocation,
    pageBuilder: (context, state) =>
        _page(state, const HidesMapOverlays(child: NavigationPage())),
  ),
  GoRoute(
    path: goLocation,
    pageBuilder: (context, state) =>
        _page(state, const HidesMapOverlays(child: GoPage())),
    routes: [
      GoRoute(
        path: 'navigate',
        pageBuilder: (context, state) =>
            _page(state, const HidesMapOverlays(child: NavigationPage())),
      ),
    ],
  ),
  GoRoute(
    path: '/saved',
    pageBuilder: (context, state) => _page(state, const SavedPage()),
    routes: [
      GoRoute(
        path: 'shared',
        pageBuilder: (context, state) => _page(state, const SharedMapsPage()),
        routes: [
          GoRoute(
            path: 'map/:mapId',
            pageBuilder: (context, state) => _page(
              state,
              SharedScreen(SharedMapPage(id: state.pathParameters['mapId']!)),
            ),
            routes: [
              GoRoute(
                path: 'list/:sharedListId',
                pageBuilder: (context, state) => _page(
                  state,
                  SharedScreen(
                    SharedMapPage(
                      id: state.pathParameters['mapId']!,
                      listId: state.pathParameters['sharedListId']!,
                    ),
                  ),
                ),
              ),
              GoRoute(
                path: 'people',
                pageBuilder: (context, state) => _page(
                  state,
                  SharedScreen(
                    MapAccessPage(id: state.pathParameters['mapId']!),
                  ),
                ),
              ),
            ],
          ),
          sharedActionRoute,
        ],
      ),
      GoRoute(
        path: ':listId',
        pageBuilder: (context, state) => _page(
          state,
          SavedPage(listId: int.parse(state.pathParameters['listId']!)),
        ),
      ),
    ],
  ),
  _topLevel(
    '/explore',
    ExploreSheet(session: ExploreSession(), source: exploreSource),
  ),
  _topLevel(
    '/transit',
    const NearbyTransitPage(),
    routes: [
      GoRoute(
        path: 'route/:feed/:route/:stop',
        pageBuilder: (context, state) => _page(
          state,
          HidesMapOverlays(
            child: RouteDetailPage(
              feed: state.pathParameters['feed']!,
              routeId: state.pathParameters['route']!,
              stopId: state.pathParameters['stop']!,
              headsigns: state.uri.queryParametersAll['headsign'] ?? const [],
              // The row it was opened from, unless the app restored it.
              from: state.extra is NearbyRoute
                  ? state.extra! as NearbyRoute
                  : null,
            ),
          ),
        ),
      ),
    ],
  ),
  _topLevel(
    '/offline',
    const OfflinePage(),
    routes: [
      GoRoute(
        path: 'download',
        pageBuilder: (context, state) => _page(state, const DownloadAreaPage()),
      ),
    ],
  ),
];

/// The way of traveling a directions location asks for, if any.
TravelMode? _modeOf(GoRouterState state) =>
    TravelMode.values.asNameMap()[state.uri.queryParameters['mode']];

/// An app bar page other than search.
GoRoute _topLevel(
  String path,
  Widget child, {
  List<RouteBase> routes = const [],
}) => GoRoute(
  path: path,
  routes: routes,
  pageBuilder: (context, state) => _page(
    state,
    PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) context.go('/');
      },
      child: child,
    ),
  ),
);

/// A sheet page for [state]'s route, restorable.
SheetPage<void> _page(
  GoRouterState state,
  Widget child, {
  bool? requestFocus,
}) => SheetPage(
  key: state.pageKey,
  restorationId: state.pageKey.value,
  requestFocus: requestFocus,
  child: child,
);
