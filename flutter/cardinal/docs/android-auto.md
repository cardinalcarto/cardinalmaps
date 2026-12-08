# Android Auto: the phone's trip on the car's screen

A trip started on the phone shows on a connected car, as on CarPlay
(`docs/ios-native/carplay.md`): the app's map with the route and the chevron, the next
maneuver and the trip's distance, time and arrival in Android Auto's own panels, End,
mute, and a button for the rest of the trip. With no trip, the car shows where you are
(free drive) beside a Destinations panel, from which a trip to a saved or recent place
is started on the car.

It runs on the Desktop Head Unit with a Moto G Play (2026-11-28); "Checked" below says
what was seen there, and "Still to check" what wasn't. It hasn't been in a car.

## How it fits together

```
phone's engine (main)                    native                        car's engine (carMain)
─────────────────────                    ──────                        ──────────────────────
NavigationController
  └ CarLink ──── cardinal/car ────▶ CarBridge ──── cardinal/car/screen ────▶ CarScreen
      map, route, trip                 │  keeps the latest of each              └ CarMap
      ◀── connected, end, setMuted     ▼                                          (SparkleMap)
                                     CarSession (CardinalCarAppService)
                                       ├ CarTripScreen: NavigationTemplate, NavigationManager
                                       └ CarMapSurface: the car's engine, on the car's surface
```

The Dart is CarPlay's, in `lib/car/` (it was `lib/carplay/`; the channels are now
`cardinal/car` and `cardinal/car/screen`, and the entry point `carMain`). What's
Android's is in `android/app/src/main/kotlin/.../`:

- `CarBridge.kt` is `CarPlayBridge.swift`: it keeps the latest of what the phone's
  engine sends and passes it to the templates and to the car's map.
- `CardinalCarAppService.kt` is what Android Auto binds to, and the session of one
  connection.
- `CarTripScreen.kt` fills Android Auto's navigation template from the trip, and tells
  the car navigation is under way (`NavigationManager`), which is what feeds instrument
  clusters and has another app's navigation stop. `CarManeuvers.kt` names each maneuver
  in Android Auto's kinds for clusters that draw their own arrows; `car_trip.dart` now
  sends the maneuver's type, modifier and driving side for it.
- `CarMapSurface.kt` runs the car's map: a second Flutter engine, whose `FlutterView` is
  in a `Presentation` on a virtual display that outputs to the surface Android Auto
  gives navigation apps. It sends the map what the templates cover (the surface's
  visible area, as `covered`, which `car_screen.dart` keeps the trip clear of) and the
  car's light or dark theme. Pointing the engine straight at the car's surface, with no
  view, was tried first: it crashed in Impeller's GL setup
  (`BlitCopyBufferToTextureCommandGLES::Encode`, from `CreateRenderingSurface`), and a
  surface the app connects to itself stays taken after a crash, so the car showed black
  until it made a new one. The system lets go of a virtual display when the app dies.
- `AppEngine.kt` owns the app's engine (the one that runs `main`), which used to be
  `MainActivity`'s. See "The app's engine" below.
- `IconFont.kt` draws the maneuver icons from the app's icon font, for the car and for
  the notification, which had its own copy.
- `CarPlacesScreen.kt` is the saved places list that Destinations opens.

## With no trip: free drive and Destinations

**Free drive.** While a car is connected and there's no trip, the car's map shows the
chevron where you are, with the camera following it at the driving zoom for your speed:
nothing else (no route, maneuvers or speed limit). It lives in `NavigationController`
(`setFreeDrive`, `freeDrive`), not beside it, because it takes the same fixes as a trip
(`PlatformNavigationSource`) and the fixes channel serves one listener at a time
(Flutter's `EventChannel` drops the first listener's handler when a second listens): a
trip that starts cancels free drive's fixes before listening for its own, and free drive
listens again as the trip ends. Each fix is matched with the same `RoadMatcher` and
`MatchWindow` as a trip's, driving; the chevron is at the match, heading the matched
road's way, or at the fix, heading its course, when there's no match. `CarLink` turns
it on as a car connects and off as it goes, so with no car no fixes are taken for it.
It sends `here` (`{lat, lng, bearing, speed}` or null) to the car's map (`CarMap.here`),
which ignores it while a trip is shown. It doesn't start navigation's service or its
notification.

**Destinations.** With no trip, the template is a `MapWithContentTemplate` with a list
on the left titled Destinations: first a row that opens the saved places
(`CarPlacesScreen`), then the recent searches, newest first, as many as the car's list
holds (`ConstraintManager`'s list limit, the saved places' row counted; the rest are cut
off). The row scrolls away with the recents: a list has no fixed rows. The saved places
keep Saved's lists: at the top the pinned places first, then the lists, then the places
in none that aren't pinned; in a list, its lists, then its places, each place once. Each list opens a
`CarPlacesScreen` of its own. Two levels of lists show under the saved places' row
(`carSavedDepth`, for CarPlay's five-template limit); what's deeper shows in the second
level's list, opened in Saved's order. Each list is cut off at the same limit, its lists
first; a list with no places in it isn't shown. With neither saved places nor recents, or on a car older than API 7, the car
shows the bare map with the app's icon, as before.

Choosing a place gets driving directions from where you are, as the phone's directions
do (`GeolocatorSource`: permission and location checked, never asked for), and the best
route is started with `NavigationController.start`, which the trip screen shows; the
list shows the car's own loading indicator meanwhile. It's all in `main()`'s objects
(`CarDestinations`, built in `main.dart` with the store, the route source and the
controller), since an engine started for a car builds no widgets. If it can't be done,
a toast says why in the trip screen's status words: "Location is turned off for
Cardinal", "Location is off", "Your location stopped updating", "No route from here",
"Outside the offline area", "No offline area to route in", or "Couldn't find a route".

Messages: phone to car `places` (`{title, saved: {title, pinned, lists, places},
recent: [...]}`, shown in that order, each list `{id, name, lists, places}`, each place
`{id, name, detail?}`, a saved place's ID being of where it's shown),
`directions` (`{status}` or null) and `here`; car to phone `go` (a place's `id`).
CarPlay's code takes the same messages (`docs/ios-native/carplay.md`).

## The app's engine

Android Auto can open the app in the car with the phone's screen never opened, and the
trip, the store and where the tiles come from all live in the engine that runs `main`.
So that engine belongs to the app, not the activity. Whoever needs it first starts it,
and it lasts while any of these holds:

| Held by | From | Until |
| --- | --- | --- |
| The phone's screen | `MainActivity` is created | it's destroyed |
| A car | Android Auto opens the app | the car lets go of it |
| A trip the car left behind | the car goes mid-trip with the phone's screen closed (a loose cable) | the trip ends, or the phone's screen takes it over |

With the phone alone nothing changes: the engine starts and ends with the activity, and
swiping the app away mid-trip ends the trip. With a car connected, swiping the app away
leaves the trip running on the car, and opening the app again shows it as it was.

Started for a car, the engine has no view. `main` runs, which is all the car needs. The
widgets don't build until the first activity comes: the engine waits for restoration
data, as an activity's own does, and `MaterialApp`'s restoration scope holds the tree
until it has it. An activity that comes to an engine already showing the app doesn't
restore into it (`MainActivity.shouldRestoreAndSaveState`).

## Running it on the Desktop Head Unit

1. Install the DHU: `sdkmanager "extras;google;auto"`
   (it lands in `~/Android/Sdk/extras/google/auto`).
2. On the phone, in Android Auto's settings, tap Version until developer settings are
   on; in their menu turn on "Unknown sources" (the app isn't from Play) and choose
   "Start head unit server".
3. `adb forward tcp:5277 tcp:5277`, then `~/Android/Sdk/extras/google/auto/desktop-head-unit`.
   On Fedora it wants a `libc++.so.1`; the NDK has one:
   `LD_LIBRARY_PATH=~/Android/Sdk/ndk/<version>/toolchains/llvm/prebuilt/linux-x86_64/lib/x86_64-unknown-linux-gnu`.
   The head unit server stops when the head unit disconnects, and is started again on
   the phone.
4. Cardinal Maps is in the car's launcher. Start a trip on the phone
   (`CARDINAL_SIMULATE_NAVIGATION=true` for a simulated one).

## Checked on the Desktop Head Unit

- Cardinal is in the car's launcher (with "Unknown sources" on) and opens.
- The car's engine draws, and Sparkle runs in two engines of one app at once.
- Opened in the car with the app not running on the phone, the car has its map; opening
  the app on the phone then shows it as a fresh launch, edge to edge.
- A simulated trip shows on both screens and they agree: the maneuver, its icon, the
  distances and the arrival time; the chevron sits clear of the panels.
- Mute and overview/recenter from the car; the car's night mode restyles the map (the
  head unit's `night` and `day` commands). The map follows the car's day or night, not
  the phone's theme.
- With the phone locked, the car's map keeps moving.
- The app swiped away on the phone mid-trip: the trip goes on, on the car.
- The car disconnected mid-trip with the phone's screen closed: the trip goes on, with
  its notification.
- Reinstalling or stopping the app while the car shows it: the car gets the map back.

- (2026-11-28, later) Free drive: the chevron follows the phone's fixes with no trip.
- Destinations on the left with the map beside it; the surface's visible area moves to
  the right of the panel (`covered`), and the chevron and camera stay clear of it.
- A recent, and a saved place, chosen from the car with the phone's screen never opened
  in that process: directions found, the trip started and shown. Navigation's service
  was started from the background and promoted to a location foreground service:
  Android allowed it (`Background started FGS: Allowed`, `uidState: BTOP`, because
  Android Auto's host is bound to the app).
- A place outside the offline area: the toast says so and Destinations stays.
- After End, and after the panel's ✕, the trip ends, the service stops, and
  Destinations and free drive come back.
- The head unit's list limit is 1000 (parked); the app sends at most 50 of each kind.
- In the dashboard (split-screen) layout the host folds Destinations into a list button.

A car's screen can be at one pixel a point (the head unit's is), where Sparkle looked
for a `sprites.json` the app doesn't ship; it now uses the `@2x` pair when that's all
there is (`crates/sparkle/src/sprite.rs`).

## Still to check

1. End from the car and the panel's ✕ both worked; End sometimes needed a second tap
   on the head unit (the first may only show the hidden action strip).
2. A reroute and the arrival on the car; the status messages (waiting for GPS, off
   route).
3. Reopening the app on the phone mid-trip after it was swiped away with the car
   connected: it shows the trip as it was, without rebuilding
   (`MainActivity.shouldRestoreAndSaveState`).
4. After the car left a trip behind: End from the notification ends the engine too.
5. With no car, swiping the app away mid-trip ends the trip, as before.
6. Starting navigation in another app while a trip is under way ends Cardinal's.
7. The camera as the panels come and go (the visible area changes), and the dashboard
   (split-screen) layout.
8. A real car: a denser screen, and speech through the car's speakers.
9. The time left can read a minute apart on the two screens: Android Auto rounds the
   seconds its own way.
10. Destinations' failure paths for location (no permission, location off, no fix) on
    a device: covered by tests only. While driving, how many rows the car allows.
11. Free drive's chevron on a real drive: the match on the right road, the bearing at
    low speed, the camera's zoom.
12. A trip started from the car while the phone's app is open: the phone doesn't open
    its navigation screen for it (the phone's screen opens it only from directions).
13. With the car connected but another app on the car's screen, free drive keeps
    taking fixes: it stops only when the car disconnects.
14. Free drive with the phone locked: the chevron keeps moving. Its fixes don't ask for
    `background` (no foreground service, no notification), relying on the host's
    binding keeping the app in the foreground (`uidState: BTOP`, seen as a trip was
    started from the car); the locked-phone check above was mid-trip, with the
    service running.

## What's different from CarPlay

- The car starts the app's engine if the phone's screen hasn't, so the car has its map
  with the app not open on the phone. On CarPlay that's still to do.
- With no trip, the car shows free drive and Destinations; with nothing to offer, the
  template must still have an action, so it shows the app's icon.
- The arrival time shows beside the time left, since Android Auto's estimate takes one.

## Not done

- Starting a trip from the car beyond saved places and recents: search, route preview,
  and the navigation intents (`androidx.car.app.action.NAVIGATE`, `geo:`) Google asks of
  a navigation app before it's listed on Play for cars.
- Destinations and free drive on CarPlay.
- Android Auto's own turn notification, shown while another app has the car's screen
  (`CarAppExtender` on the navigation notification).
- Lane guidance, the banner's secondary line and exit badges, the junction image; the
  speed limit.
- Panning and zooming the map from the car (`Action.PAN`, the surface's scroll and
  scale callbacks).
- Roundabout exit numbers in the maneuver's kind (clusters get "enter the roundabout").
- The map's attribution, which the phone shows and the car's screen doesn't.
- Android Automotive OS (cars that run the app themselves), which is a separate build.
