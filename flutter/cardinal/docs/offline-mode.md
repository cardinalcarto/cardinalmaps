# Offline mode: states and what each surface does

Status: built on `online-routing` (2026-11-28). One setting, `offlineMode`
(`lib/offline/offline_mode.dart`), off by default, replaces search's Offline/Online
choice (`search.online`). It's on the Offline tab, where that choice was, and mirrored
as a row on the Settings page, in a General section of its own above Subscription.

While it's on, the app makes no network request the user didn't start: no online
search, no satellite, no GTFS-RT (unless live transit is on, below), and no map tiles
beyond the downloaded regions and what the tile cache already holds. Downloads the user starts
still run (planning and fetching a region, its Who's On First areas), and so do
RevenueCat's checks.

## The setting

| Key | Stored | Reads as |
| --- | --- | --- |
| `offlineMode` | `true` / `false` once set (by the switch, or by the migration) | `false` until then |
| `offlineMode.historicalTraffic` | Whether to use the shared image with Premium | enabled by default, subject to [download consent](#historical-traffic) |
| `offlineMode.liveTransit` | `true` / `false` once its switch is used | `false` until then |
| `search.online` (old) | never written again | read once, by the migration |
| `search.onlineFallback` (old) | never written again | not read: the remembered Always/Never is dropped |

Migration (`migrateOfflineMode`, run once at start, before anything asks the mode):

| `offlineMode` stored | `search.online` stored | Then |
| --- | --- | --- |
| yes | any | nothing |
| no | `false` | `offlineMode` = `true` |
| no | `true` | `offlineMode` = `false` |
| no | no row (never touched, or a fresh install) | nothing: reads as `false` |

`search.online`'s default was `false`, but a default is never stored: the settings
table has a row only for a setting that was set, and the Offline tab's control was the
only writer. So "stored `false`" (someone chose Offline after choosing Online) is told
apart from "never chose" (no row), and only the first gets offline mode on.

Until the first read of the setting (milliseconds after launch) the mode is unknown;
everything that would go online waits for it, and search stays on the device.

Toggling takes effect for the next request: each one asks the mode when it starts. A
request already under way finishes. The map stops (or resumes) fetching tiles at once;
tiles already being fetched finish.

## Updating offline maps

The app checks `latest.json` by default. Test builds with
`--dart-define=CARDINAL_CANARY_RELEASES=true` check `canary.json` in the
same bucket. Checks run at startup and on resume while online, and when
offline mode is turned off. The first map lookup still
pins the initial release. Without saved areas, newer releases take effect
automatically. The app discards on-demand routing data and the phone and car
tile caches. Speech, search models and historical traffic update separately.

With saved areas, a red dot on Offline and an **Update all** button indicate
a newer release. **Later** keeps the current downloads and the dot. The
app remembers the notice across launches, including offline launches.
**Update now** can use mobile data. Users can wait for Wi-Fi or power.

All areas use the same map, routing and transit pins. The app checks the
routing and transit build IDs, plans the existing polygons with their
selected feeds still serving them, and checks storage before switching.
A failed preparation leaves the existing areas usable. The new pins and
the replacement download jobs commit together. Unchanged files can be
reused. Interrupted downloads resume at startup.

While areas are unavailable, their rows show progress or offer **Retry**.
Maps and directions work during **Indexing for search**. A check mark
and **Ready** indicate that the area is ready to use.

## Search location

Place search favors results near the visible map and near you when location
access is already allowed and a recent position is available. Each result
gets the stronger of the two proximity boosts. Search never prompts for
permission or waits for a fix. Until it has one, it uses the map alone.

Online search sends the text as you type and your language. When both are
available, the app sends your approximate location as `focus` and the map
area as `viewport` together. The focus is the center of a 0.05° grid cell,
which can reveal a neighborhood. The viewport rounds outwards to the same
grid, or just the cell containing the center for a small view. The same
rules apply to **Search online** in offline mode. Directions searches still
use a trip endpoint, and incoming address lookups can use your location.

Offline searches and distance calculations keep the original coordinates on
the device. Route requests are separate and use the trip endpoints.

Shared `cardinal.place/address/` links use a separate forward search. Online,
the app sends the link's address and a precise box extending 100 m around
the shared pin to Airmail. It sends no device location or map viewport.
In offline mode only the downloaded search index is used. If no address
or POI within 100 m has exactly the supplied formatted address, or the
lookup fails, the link opens as a dropped pin.

## Live transit in offline mode

The "Live transit in offline mode" switch sits below Historical traffic on the
Offline tab and below Offline mode on the Settings page. It's off by default.
While it and offline mode are both on, the device's planner still plans every trip,
but the area's GTFS-RT messages
are fetched as they are without offline mode: from the public real-time cache, at most
once a minute per feed, only when a transit question asks. That keeps the privacy of
planning on the device (the cache sees the IP address and which feeds, so roughly
which region, but never an origin, a destination or a time) with the convenience of
live arrivals, delays and cancellations.

Its row is disabled while offline mode is off, when the hosted router applies real-time
itself, and keeps its value. Everything else in offline mode stays offline.
`AreaRealtimeFeeds` asks `OfflineMode.realtimeOff` before each fetch: true only with
offline mode on and live transit off. A change takes effect for the next fetch.

Out of offline mode, the first plan waits for the first fetch, so it has live data if
there's any. In offline mode, where there's likely no network, it waits at most 1.5 s
(`offlineFirstFetchWait`) and plans on the timetable; the fetch goes on, for the next
plan. Live transit has its own listenable (`OfflineMode.liveTransit`), so flipping it
doesn't notify what follows offline mode, and a setting that can't be read reads as
off.

## States

Axes: offline mode on/off; `premium` active, inactive (or still loading), or
unavailable (no store in this build); the network up or down.

Routing (street routes, reroutes, transit plans, Nearby and route pages, go mode) goes
to the hosted router (`valinor-server`, at `CARDINAL_ROUTING_URL` and
`CARDINAL_TRANSIT_URL`) while offline mode is off, and to the device's router while it's
on, chosen as each question starts (`ModeRouteSource`, `ModeTransitSource`,
`ModeNearbySource`). The server applies GTFS-RT itself, so online transit sends no
real-time messages. A build with either URL set empty routes that on the device
always.

### Offline mode on

| Surface | Does |
| --- | --- |
| Search | On the device only. When it finds nothing, the results say "Nothing offline. Try online?" with Search online, which searches that text online once (and, with the network down, fails as an online search does today: "Search failed: …"). The next text goes to the device again. |
| Place details | From the device. |
| Map tiles | Downloaded MBTiles, then tiles the HTTP tile cache already holds, never revalidated. Nothing is fetched, so a place in neither is blank exactly as an unreachable tile server leaves it today (the coarser tile stretched over it, or the background), with no error logged per tile. The TileJSON is read from the cache. |
| Directions | The device's router, over the downloaded areas, using `auto` for driving. Premium subscribers can use [historical traffic](#historical-traffic) in supported areas. Live traffic is unavailable. Outside downloaded areas, "This trip is outside the offline area", and with none, "Download an offline area to get directions offline". |
| Transit | On the device. With live transit off, timetables only: no GTFS-RT fetch, and messages already received are used until they expire, as when a fetch fails. With live transit on, the area's GTFS-RT is fetched from the public cache as it is without offline mode; with the network down, plans fall back to timetables as when a fetch fails. |
| Satellite | Its row in the style picker is disabled, "Needs internet", in every entitlement state, and its gate (`unlockPremium`) answers false without the paywall. If Satellite is the map's style, the map shows Streets until offline mode is off, then Satellite again; the stored choice stays Satellite (`MapLayers.offline`, `shownStyle`). |
| Speech synthesis's data | Not offered: the startup prompt (`lib/speech/speech_download.dart`) neither measures the download nor opens, and stays unasked, so it opens on the first launch with offline mode off. The encoder that cloning a voice needs isn't measured either (`speechEncoderToDownload` answers null without asking the network). Enhanced voices can be tested and switched on if already downloaded. A new download requires turning off offline mode. A download already started runs on, as downloads the user starts do. |
| Shared voices | Creating or deleting links, reporting voices and fetching shared voices or moderation notices require online access. Automatic notice checks pause in offline mode and resume when it is turned off. An open voice link waits for offline mode to turn off before fetching the voice. A voice already in memory on that page can still play locally with installed speech data. |

### Offline mode off

| Surface | Network up | Network down |
| --- | --- | --- |
| Search | Online geocoder; the try-online row never appears | Online geocoder fails: "Search failed: …" (no automatic switch to the device) |
| Place details | Online geocoder (the device for `local:` IDs) | fails; the page says it's missing, as today |
| Map tiles | As before: downloaded tiles first, then the tile server, cached and revalidated | As before: downloaded and cached tiles; the rest retried with backoff |
| Directions | The hosted router, anywhere; driving with live traffic (`docs/directions-picker.md`, "Traffic") | Fails: "Couldn't get directions. Try again." (no automatic switch to the device) |
| Transit | The hosted router, with its real-time data | Fails as directions do |
| Satellite | As `docs/premium.md`: active allows, else the paywall. Imagery comes straight from the provider as the view needs it, cached only as long as its HTTP headers allow | Imagery in the tile cache and not yet expired shows; the rest is the dark ground, retried quietly (one log line, not one per tile); roads and labels, from the vector tiles, stay |
| Speech synthesis's data | Offered once at startup, if the release has a model for the device's language: measured first, then the prompt opens with its size | Its size can't be read, so the prompt doesn't open; the next launch tries again |
| Shared voices | Opening a link fetches and validates the encrypted voice (at most 16 KiB) in memory. Downloading English speech still requires confirmation. Install opens the voice with the local speech engine before offering Premium. | A failed voice download offers Try again. Preview and Install stay hidden until the voice is available. |

## Historical traffic

Historical traffic is free outside offline mode. In offline mode it requires Premium.
It supplies typical speeds by road class, location, and local time of week,
derived from transit schedules. The hosted router also provides live traffic
for everyone. A build with no hosted router uses the local image for everyone
while offline mode is off.

The Offline tab shows **Historical traffic** directly below **Offline mode**.
Without Premium, tapping the row or switch first checks whether traffic is
available here. Cardinal reuses the verified image or fetches it with the
same offline consent rules as an area download. It then checks a recent
device location against that image on the phone. No coordinates go to the
bucket. The map center, destinations and saved areas have no bearing on
the offer.

The paywall opens only if the image supplies typical speeds for at least one
road class at that point. If the image or a recent location is unavailable,
or coverage is absent, the row explains why. Tap again to retry. This check
never prompts for location permission. Other ways to subscribe and restore
are unchanged.

With Premium the switch controls offline use in supported areas wherever the
subscriber is. Turning it off stops offline use immediately, remembers the
choice and keeps the file. A build without a release URL omits the feature.

Each new area starts a background check for the shared image, even for a
free account, unless the user turned it off. This runs independently of the
area download. A subscription or restore can use a saved image immediately.
While offline mode is off, Cardinal checks
`CARDINAL_RELEASES_URL/schedule-priors/latest.json` for updates on area
download and, for subscribers, on activation, launch, resume and leaving
offline mode. Only a missing or changed image needs a download.

In offline mode a valid local image needs no network request. If it is
missing or damaged, Cardinal asks before checking even the release pointer.
Download allows one attempt for all areas and leaves offline mode on.
Not now or dismissing the dialog skips traffic for that area on a free
account. For a subscriber it leaves the switch off until they enable it again.

The app verifies the size and SHA-256 from the release's `release.json`, then
Valinor checks the image before it replaces the previous one. The limits are
4 MiB packed and 32 MiB unpacked. Routes use the last checked profile available
when the search starts, or the usual speeds while none is ready. Losing access
clears the local profile for subsequent requests and keeps the file for a restore.
The bucket is public and the app enforces the entitlement.

## Satellite

The Satellite style (`assets/map/cardinal-satellite.json`, made from the dark streets
style by `tool/satellite_style.dart`) is a raster layer of imagery at the bottom, with
the streets style's roads (thin, translucent, no casings), names, POIs and transit
stops, shields and borders on top, its labels light on heavy dark halos. One look for
light and dark mode: saved places and routes over it are in their dark versions; the
app's chrome follows the theme.

The imagery comes straight from the imagery provider, Stadia Maps today; nothing of
ours is in between. The build's defines hold the provider's TileJSON URL, key included
(`CARDINAL_SATELLITE_TILEJSON`, for Stadia
`https://tiles.stadiamaps.com/data/imagery.json?api_key=…`), and the app passes it to
sparkle as is: `--tiles-on-demand satellite=<CARDINAL_SATELLITE_TILEJSON>`, so another
provider needs only another URL. Sparkle reads that TileJSON only once a layer draws
from the source, so Streets and Topo never ask the provider anything; the zoom range
and attribution come from it, and the tile size too when it says one. Stadia's doesn't,
and its tiles are 512 pixels, so the Satellite style's source says `"tileSize": 512`
(the style spec's default too, but the size decides how many tiles each view asks
for, so it's stated); a TileJSON's own size would win.

What that means:

- **The key is in the app.** It ships in every build that has Satellite and can be
  pulled out of the APK or IPA; that's accepted, and is Stadia's documented setup for
  mobile apps (their terms forbid proxying the imagery). Sparkle never logs it: every
  URL it logs or puts in an error has `api_key`, and any `key` or `token` parameter,
  redacted (`redact` in `sparkle_view/src/remote.rs`).
- **The Premium gate is the app's only.** The Satellite row and `unlockPremium` gate it
  as they do Topo, but no server checks the entitlement: anyone with the key could ask
  the provider for imagery.
- **The provider sees who looks where.** Each imagery request goes from the phone to
  the provider, with the user's IP address, the area and zoom viewed (the tiles asked
  for), and the User-Agent `Cardinal/<version>`.

While
Satellite is shown, the attribution control shows the TileJSON's attribution ("©
Stadia Maps © CNES, Distribution Airbus DS, …", as given, its "© Stadia Maps" linked
to their attribution page) beside OpenStreetMap's. It opens again when it arrives and
collapses to the ⓘ on the next touch, as on the other styles. A provider that can't be reached is tried again, backing off, without stopping
the map.

The imagery provider's terms forbid storing imagery for offline use and harvesting it:

- Offline regions are cut from our own `planet.pmtiles` (`lib/offline/downloads/`);
  nothing there reads style sources, so no download includes imagery.
- Sparkle never loads raster imagery ahead of the view (`looks_ahead` in
  `sparkle_view/src/map.rs`): no ancestors to stand in, no ring past the edges, no tiles
  where a fling comes to rest. Only the tiles the view covers are asked for. Vector and
  elevation tiles are still loaded ahead.
- Caching is on the device only, and no longer than the provider's HTTP caching
  headers allow, or 7 days when they say nothing, as Stadia's terms require. Sparkle's
  tile cache keeps a raster source's responses (tiles and the TileJSON) only that long
  (`Keeping::AsHttpAllows` in `sparkle_view/src/remote.rs`): the lifetime is
  `Cache-Control: max-age` less `Age`, else `Expires` less `Date`, else 7 days. A
  response marked `no-store`, `no-cache` or `max-age=0` isn't stored. A tile still
  fresh but cached more than a day ago is drawn and revalidated with its ETag; a 304
  sets its lifetime anew from the 304's headers. Once expired a response is never
  drawn, online or off: online it's fetched again, offline (or with the network down)
  that part of the map is the dark ground. Expired responses are deleted when they're
  next looked up, when the map starts, and at most a minute apart while tiles are
  stored. Vector and elevation tiles, ours, are kept until the cache evicts them, as
  before.
- Offline mode doesn't draw imagery at all: the map shows Streets instead (above).
