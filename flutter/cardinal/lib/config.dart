/// Where the app's servers are, from `--dart-define`s (see `dart_defines.example.json`).
library;

/// Shared map delivery. Without a service only debug builds allow local
/// drafts. Each map must opt in before those drafts can sync. A link can
/// never change the destination.
const deliveryUrl = String.fromEnvironment('CARDINAL_DELIVERY_URL');

/// The tile server for the `openmaptiles` source. With [releasesUrl], it's a PMTiles
/// accelerator serving every map release (`deploy/pmtiles-accelerator/`), and the map
/// reads `<url>/<release>/planet.json` for the release the app pinned. Without, it's a
/// TileJSON URL, used as is (a development tile server).
const tilesUrl = String.fromEnvironment('CARDINAL_TILES_URL');

/// Where the geocoder's API is: requests go to `<url>/v1/...`. Cardinal's own by
/// default.
const geocoderUrl = String.fromEnvironment(
  'CARDINAL_GEOCODER_URL',
  defaultValue: 'https://api.cardinalmaps.co/geocoder',
);

/// Where the hosted street router is (`valinor-server`): Valhalla's API, routes asked at
/// `<url>/route`, used while offline mode is off. Cardinal's own by default; empty means
/// every route is the device's, over the offline areas.
const routingUrl = String.fromEnvironment(
  'CARDINAL_ROUTING_URL',
  defaultValue: 'https://api.cardinalmaps.co/routing',
);

/// Where the hosted router's transit API is: plans asked at `<url>/plan`, nearby
/// departures at `<url>/nearby`, and so on, used while offline mode is off. Cardinal's
/// own by default; empty means transit is always the device's.
const transitUrl = String.fromEnvironment(
  'CARDINAL_TRANSIT_URL',
  defaultValue: 'https://api.cardinalmaps.co/routing/transit',
);

/// Where the Who's On First service is (`wof_service/`): requests go to `<url>/v1/places`.
/// Offline search fetches the areas of each downloaded region from it, once, when the
/// region is ready. Empty means offline search has no areas (no cities, no "in Seattle").
const wofUrl = String.fromEnvironment('CARDINAL_WOF_URL');

/// Where offline releases are published: the bucket's `releases/` over HTTPS, holding
/// `latest.json` (see `publish/README.md`). Empty means no downloads.
const releasesUrl = String.fromEnvironment('CARDINAL_RELEASES_URL');

/// Test builds can follow a separate release pointer in the same bucket.
/// Both channels use the same dated files and the same device update rules.
const canaryReleases = bool.fromEnvironment('CARDINAL_CANARY_RELEASES');

/// The public GTFS-RT cache root, including its `gtfs-rt/` prefix.
/// Empty means transit uses the static timetable without fetching real-time feeds.
const realtimeCacheUrl = String.fromEnvironment('CARDINAL_REALTIME_CACHE_URL');

/// The offline folder: the directory holding `routing/<date>/`, `transit/<date>/` and
/// `map/<date>/`, laid out as the bucket's `releases/` are. Empty means the app's
/// `offline/` folder (see `offline/offline_area.dart`).
const offlineRoot = String.fromEnvironment('CARDINAL_OFFLINE_ROOT');

/// For development, a routing release put in the offline folder by hand, its date, as
/// in `routing/<date>/`: with [transitRelease], directions and transit use these rather
/// than the releases downloads pinned.
const routingRelease = String.fromEnvironment('CARDINAL_ROUTING_RELEASE');

/// For development, the transit release put in the offline folder by hand with
/// [routingRelease], its date, as in `transit/<date>/`.
const transitRelease = String.fromEnvironment('CARDINAL_TRANSIT_RELEASE');

/// The bundled map style, a file in `assets/map`.
const mapStyle = String.fromEnvironment(
  'CARDINAL_STYLE',
  defaultValue: 'headway.json',
);

/// The bundled map style for dark mode, a file in `assets/map`, made from [mapStyle] by
/// `tool/dark_style.dart`.
const darkMapStyle = String.fromEnvironment(
  'CARDINAL_DARK_STYLE',
  defaultValue: 'headway-dark.json',
);

/// The bundled Cardinal Topo style, a file in `assets/map`.
const topoStyle = 'cardinal-topo.json';

/// The bundled Cardinal Topo style for dark mode, a file in `assets/map`, made from
/// [topoStyle] by `tool/dark_topo_style.dart`.
const darkTopoStyle = 'cardinal-topo-dark.json';

/// The bundled Satellite style, a file in `assets/map`, made from [darkMapStyle] by
/// `tool/satellite_style.dart`: imagery, from [satelliteTileJson], under our roads and
/// labels.
/// One look for light and dark mode.
const satelliteStyle = 'cardinal-satellite.json';

/// The imagery provider's TileJSON URL, API key and all, for Satellite: the map asks the
/// provider (Stadia Maps today, `https://tiles.stadiamaps.com/data/imagery.json?api_key=…`)
/// directly for its tiles and shows its attribution, so another provider needs only
/// another URL. The key ships in the app and can be pulled out of it, which is accepted;
/// sparkle never logs it. Empty means a build without Satellite: its row in the layer
/// picker is there but disabled. See `docs/offline-mode.md` (Satellite).
const satelliteTileJson = String.fromEnvironment('CARDINAL_SATELLITE_TILEJSON');

/// The simplified basemaps for driving and cycling navigation, in `assets/map`.
const drivingStyle = 'cardinal-driving.json';
const darkDrivingStyle = 'cardinal-driving-dark.json';

/// Where the map opens on the first launch, as `lng,lat,zoom`; the whole planet if empty.
/// After that it opens where it was (see `map/viewport.dart`).
const initialView = String.fromEnvironment('CARDINAL_VIEW');

/// For development, whether navigation follows a simulated trip along the route rather
/// than the device's location (see `SimulatedTripLocation`), so it can be driven on a
/// desktop or at a desk. Off unless built with
/// `--dart-define=CARDINAL_SIMULATE_NAVIGATION=true`; it's read in any build mode,
/// since the desktop is run in profile mode to see the map as it draws on a phone.
const simulateNavigation = bool.fromEnvironment('CARDINAL_SIMULATE_NAVIGATION');

/// Cardinal's public pages, linked from Settings and the paywall.
const privacyPolicyUrl = 'https://cardinalcarto.com/privacy.html';
const termsOfServiceUrl = 'https://cardinalcarto.com/terms.html';
const sourceCodeUrl = 'https://github.com/cardinalcarto/cardinalmaps';
