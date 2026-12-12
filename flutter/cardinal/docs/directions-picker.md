# Directions as an alternate picker

Status: design agreed 2026-11-20. Being built on `directions-picker` in the order at the
end of this document; all seven steps are done, with step 7's data drawn in the rows. Mockups (invented trip and numbers):
https://claude.ai/artifact/LbDfkfMsy2JBsvkoBvJTk3

## Goal

The directions screen stops being "one route and its steps" and becomes the place to see
what the options are and pick one. Steps move to their own screen. Transit no longer
holds the sheet at full height.

Every option, in every mode, is the same kind of row. The selected row stays on screen at
every sheet height and can be scrubbed to explore the route on the map.

Swiping sideways to change mode was considered and dropped: horizontal drags belong to
scrubbing. It may be revisited.

## The screen

Top to bottom, in the sheet:

1. **Trip card.** From and To as two 44 px rows in one filled card. To its right,
   outside the card so neither reads as part of a field: X above, swap below. No
   "Directions" title.
   - X leaves directions for the place's card, as the close button does today. It does
     not clear the From field.
   - Tapping From or To opens the existing search for that end: sheet full, keyboard up,
     the field's text selected. That search field's own clear button empties the end.
   - Swap exchanges the ends.
2. **Mode tabs.** Four equal tabs (driving, transit, walking or wheelchair, cycling),
   each an icon over that mode's best time. Tapping one shows its options.
3. **Options.** The mode's rows. Transit has a line above its rows: live status on the
   left ("Live times"), how you reach stops on the right ("Walking to stops", a menu of
   walking, cycling and wheelchair), then the time axis.
4. **Buttons**, pinned to the bottom of the window at every sheet height: Steps and Start
   for street modes, Trip details for transit. They act on the selected row.

## Option rows

One row shape for all modes, and one row height for all modes. The height matters: the
docked row sits under the tabs at the header anchor, so rows of different heights would
move the tabs when one is tapped there.

| Line | Street modes | Transit |
|---|---|---|
| Headline | Duration, large. Arrival time on the right. | "Go in 4 min", large, the minutes in the live color when the first ride's times are live. Duration on the right. |
| Name | "via I-5 South" | The clock range, then transfers and the time on the streets: "3:42 PM – 4:28 PM · 1 transfer · 8 min walking". A mark at its end if a stop has moved |
| Graph | 32 px tall and as wide as the route's share of the slowest option's time. Driving: a speed profile. Cycling and walking: an elevation profile over a bar in three tones | The journey's timeline on the list's shared time axis, in the middle of the same 32 px |
| Caption | Distance, then how it differs from the best option | "or 4, 13": the other routes for a ride, as badges under it. Blank without any |

- **Shared axis.** Within a list, graph width is time. A slower option is visibly longer.
  Transit already works this way (`TimelineAxis.of`).
- **Tones**, dark to light, are the mode's best infrastructure to its worst.
  Driving: freeway, main roads, streets. Cycling: trail, bike lane, shared road. Walking:
  paths, sidewalks and streets, then stairs flagged in the caption. A legend follows the
  last row.
- **Driving's speed profile.** Height is the router's expected speed along the route,
  and the fill takes the road type's tone, so there is no separate bar. It's drawn as
  steps with rounded corners and fillets (3 px, less where a step is smaller), and no
  turn ticks. A tolled stretch has "Toll" written on it (from step 7 on; see "Data the
  rows need"); if the stretch is too narrow for the word, the caption says "Tolls"
  instead. These are expected speeds, not
  traffic, and nothing on the row should suggest they're live.
- **Cycling and walking** draw the elevation profile along the route, with the tone bar
  under it.
- **"or" line.** A transit row's last line, under its timeline, there with or without
  alternatives. A label starts under its ride's left edge and may run as wide as it
  needs. It never goes inline in the timeline.
- **A transit row's second line.** One line, cut with an ellipsis, so what's last gives
  way first: the clock range; "1 transfer" or "2 transfers", one fewer than its rides,
  a ride that stays on as another trip being one, and nothing for none; then the
  minutes on the streets to, between and from stops, "8 min walking", "8 min cycling"
  or "8 min by wheelchair", and nothing under half a minute. The mark of a stop that
  has moved is beside it, not part of what's cut.
- **Caption.** One line, cut with an ellipsis, built in this order: distance; "Fastest"
  on the first row or "N min slower" on the others; "Shortest"; then mode facts.
  Driving: "Ferry", "No freeways" when another option has them, and "Tolls" only when
  the profile can't carry the label. Cycling and
  walking: climb, "Least climbing" on the row that has it, "Mostly trails" over half.
- **Selected row.** A tonal fill and the headline in the primary color. Nothing else
  changes, so selecting never moves anything.
- **Order.** As the router returns them: its best route first, which is usually but
  not always the quickest. "Fastest" goes on the one that takes the least time. A list
  never reorders while it shows.

### Naming a route

From Headway's `substantialRoadNames` (`services/frontend/www-app/src/models/Route.ts`),
with two changes.

1. Take each maneuver's first street name and its length. Sum the lengths of maneuvers
   that share a name.
2. Keep the names longer than a quarter of the route, at most three. If none qualify,
   keep the longest.
3. Changed: list them in the order they're driven, not by length.
4. Changed: while two routes in the list have the same name, add to each its longest
   road that the other doesn't use.
5. Join with the locale's list format: "via WA-99 South and WA-509".

A route with no named roads (a walk across a park) has no name line; the row keeps its
height.

### Large text

Text is never cut vertically. A row's height comes from the system text size, not a
fixed number of pixels: what the design needs is that every row, placeholder and message
box in every mode is the same height, and that still holds at any one text size. A
change of text size moves the anchors once, as a rotation does.

- Each line reserves one line at the current text size. The graph stays 32 px.
- At 1.5× and above every row takes a taller layout: the arrival time moves to its own
  line under the duration, and the name and the caption get two lines each. The switch
  depends only on the text size, never on what a row holds. A transit row does the
  same: its duration under "Go in", two lines for its clock range and the rest, and
  its "or" line in the caption's two, which also give the timeline what it needs
  beyond 32 px once its route names are taller than that (from about 1.9×).
- Truncation is horizontal only. The duration and arrival never truncate. The name and
  caption end in an ellipsis only after their lines, and the caption's order is its
  priority, so the least important fact goes first.
- Whatever is cut is still reachable: the Steps page wraps without limit, and screen
  readers get the full text.
- Tab labels stop growing at 1.3×, as the platforms' own bars do. A long press shows
  the enlarged label on iOS and the tooltip on Android.
- The buttons and the trip card's rows grow with the text. Place names stay one line.

At the largest sizes the docked row is tall, so the lowest height covers more of the
map and on a small phone the header anchor may reach full height.

Where even that doesn't leave room, no row is docked. If the trip card and tabs, a row
and the buttons don't all fit with the sheet at full height, the selected row is an
ordinary row of the list, still filled, and nothing is held: the lowest anchor shows
the handle and the buttons, the header anchor the trip card and tabs over them, and the
list scrolls at full height to show any row in turn. A docked row there would cover the
tabs at every height, which no amount of polish elsewhere makes up for. The bar is that
it stays usable, not that it looks as designed.

- The choice is made from the window and the text size alone: the heights the trip
  card, the tabs, a row and the buttons take at that size (each worked out from its
  text, as rows are, and tested against the laid-out height) and the room at full
  height without the keyboard. Never from what a row says or which mode shows, so it
  holds for every mode, placeholder and message, and the anchors still never move in
  use. It changes only with a rotation, a resize or a change of text size, in the
  frame the rest of the layout changes.
- On a 320×568 window that's from 2× (both platforms); a 390×844 window docks a row at
  every size up to 3.1×. A 400×800 one stops at 3.1× on iOS.
- Scrubbing works on the rows in the list as anywhere else; with nothing held, a row
  selected by a scrub or a callout stays where it is in the list.

A test builds the page at 1×, 1.3×, 1.5×, 2× and 3.1× in every mode, on a regular and a
small window, and fails on any overflow or any text taller than its box. Another taps
the trip card's fields, each tab and the buttons at the header anchor at each of those
sizes, and reads the selected row in full at full height.

## Mode tabs and loading

- All four modes are requested when the trip is set, in parallel. The screen never waits
  for any of them.
- Each tab reserves its time line. A time fades into its slot when its plan returns. A
  mode with no result shows a dash.
- A tab's time is the fastest route's duration, or for transit the time from now until
  the earliest arrival.
- The current mode shows placeholder rows of the real row height until its options
  arrive, then their content fades in. Nothing shifts.
- Each mode remembers its selection while the trip is unchanged. Changing an end, or
  swapping, plans again and selects each mode's first row.

## Selection

- Tapping a row selects it. Tapping a route's callout on the map selects it too.
- Street modes draw every option on the map, the selected one highlighted.
- Transit draws only the selected journey, which is why it takes a tap to select and
  then Trip details to open, rather than opening on the first tap.
- There is always a selection once a mode has options: its first row to begin with.

## The sheet

Not collapsible (as today). Lowest to highest:

| Rest | Shows |
|---|---|
| Lowest anchor | The handle directly on the selected row, the buttons under it |
| Header anchor | Handle, trip card and mode tabs, then the selected row directly under the tabs, then the buttons |
| Free range, header anchor to full | Rests wherever it's let go; at full the list scrolls |

Both anchors are measured to the top of the docked row. Between them the sheet springs to
the nearer one, so the trip card is never left half covered.

It opens in the free range showing the header and the first three rows, or all of them
if there are fewer, capped at about 60% of the window.

### Flings

The header anchor is a waypoint between "only the docked row" and the list, not a guard:

- A fling stops there only if it's slower than 2400 px/s by the time it arrives
  (`DirectionsPage.headerGravity`, tuned by feel on the phone). A harder one carries on
  in the same motion: down to the lowest anchor, or up into the free range, where it
  rests wherever its momentum runs out.
- The old directions page stopped every fling at its summary anchor, and the first build
  of this page inherited that, which made every trip between the lowest height and the
  list two swipes.
- The lowest anchor holds at the sheet library's default.

The sheet library can report what it did with each release: a build made with
`--dart-define=CARDINAL_SHEET_LOG=true` writes one `SHEET release …` line to the log per
release, with the speed it received, the finger's own speed, the anchors and their
gravities, the rule that decided, and where the sheet went (`adb logcat -s flutter`).
Real swipes on the dev phone were mostly 1000 to 2500 px/s at release and lost a third
or more of that before reaching an anchor.

### Docking

One rule: **the selected row is never below the top of the buttons.** (Except where
the text is too large for a docked row to leave the tabs any room: see "Large text".)

- While its place in the list is in view, it's an ordinary row.
- When the sheet lowers past that, the row stops above the buttons. Everything else
  keeps travelling with the sheet and passes behind it: lower rows, upper rows, the
  tabs, the trip card.
- Raising the sheet reverses it: the row holds still until its place in the list rises
  to meet it, then travels with the list.
- At full height the same rule holds at the top: scrolled past, the row stops at the top
  of the content and the list passes behind it.

A docked row has a soft shadow on the edge the list passes behind. The shadow fades in
over the first 8 px of docking, so it never pops.

### When the dock changes without a drag

The dock animates whenever the person needs to know its state changed. A drag needs no
animation, since the row is under their control. All durations 200 ms, ease out.

| State | Event | What happens |
|---|---|---|
| Selection in view, nothing docked | A callout is tapped for a route whose row is below the buttons | The new row slides up from behind the buttons and docks. The old row loses its fill. The list doesn't move. |
| Row docked | A visible row, or its callout, is selected | The docked row slides down behind the buttons. The newly selected row takes its fill in place. |
| Row docked | A callout is tapped for another route that's also out of view | The docked row's content cross-fades in place. |
| Lowest or header anchor | A callout is tapped | As above: cross-fade in place. The row is always docked here. |
| Free range | A row cut off by the buttons is tapped | It takes its fill at once and, when the finger lifts, rises into the dock to sit whole above the buttons, covering part of the row above it. The list doesn't move and the tabs keep their height. |
| Header anchor | Another mode's tab is tapped | The docked row cross-fades to that mode's selected row. Same height, so the tabs don't move. |
| Free range | Another mode's tab is tapped | The list cross-fades. If the new selection is out of view it's docked when the fade ends, without a slide. |
| Any | The mode's options are loading | A placeholder row holds the dock. Content fades in when they arrive. |
| Any | No route, or the plan failed | The message takes the row's place, the same height. The buttons are disabled. |
| Any | An end changes or the trip is swapped | Rows cross-fade to placeholders, then to the new options, first row selected. |
| Any | A field is tapped | Editing replaces the content as it does today. The docked row and buttons fade out, and back in when editing ends. Both ways it's a cross-fade, each side where it is: going in, the trip fades out where it was scrolled to as the search fades in; coming back, the search fades out as it was left, with nothing in it to tap, as the trip fades in where it was left and the sheet lowers to the header anchor. |
| Scrubbing a row cut off by the buttons | The scrub starts | The row stays where it is until the scrub ends, then rises as for a tap. |

## Scrubbing

- **Where.** The band and bar of any row, padded to at least 44 px tall. A drag that
  starts horizontally there scrubs. One that starts vertically moves the sheet or
  scrolls, as anywhere else.
- **Selects.** Scrubbing an unselected row selects it when the scrub starts.
- **Hairline.** A vertical line at the finger, across the band and bar. The graph's
  width is time, so the position is a time into the trip.
- **Readout.** While scrubbing it replaces the text on the right of the headline, which
  is above the finger; on a transit row, the second line, the clock range and the
  rest. It fades back on release.
  - Driving: distance so far, the road and the expected speed,
    "Mile 6.2 · I-5 South · 58 mph".
  - Cycling and walking: distance, elevation and grade, "Mile 4.1 · 330 ft · 6% uphill".
  - Transit: the clock time and what's happening then, "3:41 · on 1 Line",
    "3:31 · walking", "3:27 · waiting at Westlake".
- **Map.** A marker moves along the selected route. The camera holds still unless the
  marker leaves the visible map, clear of the sheet, and then pans gently to bring it
  back inside. It doesn't return on release.
- **After.** The marker fades one second after release.
- **Without the gesture.** The graph is a slider to screen readers: it steps along the
  route and speaks the readout.

As built (step 6), in `scrub.dart`, `scrub_track.dart` and `scrub_marker.dart`:

- **The zone** is the graph's drawn width (at least 44 px) and the 6 px gaps above and
  below a street row's 32 px graph, so 44 px tall with nothing laid out anew; a
  transit row's timeline with the gap above it and its "or" line under it, which is
  taller than that already, and the hairline crosses both.
  The drag is a horizontal drag recognizer in the gesture arena with the sheet's
  vertical one and the row's tap: whichever axis passes the slop first wins, and
  once the scrub has the finger the sheet doesn't move. A finger that goes down in
  the system's gesture insets, or on iOS within 20 px of the leading edge, where a
  back swipe starts, doesn't scrub.
- **Holding still.** A scrub selects its row as it starts, but the page keeps
  holding the slot it held until the scrub ends, then holds the new one, so a row cut
  off by the buttons rises as for a tap only once the finger lifts. A journey a
  scrub selects is drawn where the map is, not fitted: the camera only follows the
  marker.
- **Painting.** The hairline (2 px, primary) and the readout each paint in a layer
  of their own from the row's scrub; following the finger builds nothing and paints
  nothing else. The readout's cross-fade repaints the row's layers once as it starts
  and once as it ends.
- **The readout** is in the arrival's place, in its style, medium and in the primary
  color; at 1.5× and up, on the arrival's own line. Transit's takes the place of the
  row's second line, the journey's times and what follows them, in that line's style
  and the primary color; "Go in" and the duration stay as they are. Parts that don't
  fit are left off from the end, and the first is cut with an ellipsis if even it
  doesn't fit; at 1.5× and up transit's has the second line's two lines to wrap onto
  instead.
  - "Mile 6.2" or "km 6.2" (the kilometer post's lowercase symbol), in tenths, whole
    from 100. The road is the name of the step there by distance; the speed is the
    run's there, in mph or km/h. Without runs, distance is the share of the graph and
    there's no speed.
  - Heights to the nearest 10 ft or 5 m, as climbs are; the grade over 50 m either
    side, "level" under 1%.
  - Transit's time is the clock's ("3:41 PM"), and what's happening comes from the
    legs: "on" the route as its badge names it (a stay-seated ride's trip there),
    "walking", "cycling", "by wheelchair", "waiting at" the stop the next leg starts
    from. A point on the timeline is a time within the piece drawn there, as pieces
    are widened to be read.
- **The marker** is a 7 px dot in the selected route's casing color, ringed in
  white, over the lines and pins and under the callouts, in a GeoJSON source of its
  own that's written at most once a frame. A street route's is along its line by its
  share of the distance gone (through the runs, or straight from the graph's share);
  a journey's along a walk by its time, along a ride between stops by their times,
  each stop snapped onto the ride's line once (the line between stops with no
  shape), and at the stop where the next leg starts while waiting.
- **The camera** pans (300 ms, ease out, the zoom kept) by the least that brings the
  marker 32 px inside what the sheet and status bar leave of the map, and not while
  a finger is on the map or for 300 ms after the map last moved from one.
- **Screen readers.** The slider has ten steps; each step is a scrub there, which
  selects the row and shows the readout and marker, ending a second after the last.
  Keyboard and switch access reach it through the same actions. The row's own label
  and tap are as before.
- No haptics: `Haptics.selection` is for a choice that changes, and a scrub isn't
  one.

## Map

Unchanged except as said above: callouts sit at the visible point farthest from the
other routes' lines, route lines themselves aren't tappable yet, and the camera keeps
routes clear of the sheet.

## Steps and trip details

- **Steps** is a pushed sheet page: back arrow, the route's headline and name, distance
  and arrival, the maneuvers with their distances, and Start pinned at the bottom. Back
  returns to the picker at the height it was left.
- **Trip details** is today's journey view (itinerary, departures, connection
  alternatives) as a pushed sheet page like Steps, reached from the button instead of a
  tap on the row. It stops being a state of the directions page.

## Trip details at large text

Mockups on the canvas (normal and 2×). The aim is that it stays usable, not that it's
polished: nothing overflows, nothing is cut vertically, and the rest is taken as it
comes.

- Only two things keep a height set by the text size alone, because they change when a
  departure is chosen and sit above something tappable: the pinned header and the wait
  row. Everything else (stop names, headsigns, street legs, the ends) wraps freely.
- From 1.5× a row's clock time moves to its own line above its text, and a ride's title
  splits: badge and ride time on one line, headsign and operator below.
- The header stacks at large text. Only its title and duration stay pinned there; the
  "Go in", the times and the walking distance scroll away with the itinerary.
- Departure tiles grow with the text and scroll sideways.
- On a narrow phone at normal text, rows give way with an ellipsis rather than overflow.

As built (step 5): the header was never pinned in the app, and still isn't at any text
size. It scrolls away with the itinerary, whole. Pinning it needs an opaque backing,
which iOS's glass sheet doesn't allow; that's open. Its height is set by the text size
alone either way. A ride's title, which is above its departures, keeps the room of the
longest headsign among them, so it wraps freely and still doesn't move when another
departure is chosen.

### Trip details, redesigned

As built from the redesign boards (TripOpen, TripWhole, TripExpanded, TripLater,
TripNoConnection). The page does what it did; only how it looks changed.

- The header has no title. Back, then "Go in N min" with the journey's duration at the
  right in the primary color; under it the clock range, the transfers and the time on
  the streets in the picker row's words ("15 min walking", "8 min cycling", "12 min by
  wheelchair"). Then the timeline and a divider (none on iOS, as on Steps). With no
  connection the line starts "11:50 PM – no connection" in the error color and there's
  no duration. The line keeps the room the widest times or no connection would take,
  so the header is as tall whatever is chosen.
- The rail is a 6 px bar in the route's color with rounded ends, from the ride's title
  to where it's left. Boarding and alighting stops are white dots ringed in the route
  color, stops between small white dots on the bar. Walks are dotted, waits a thin grey
  line. The big vehicle icon at the title is gone; a stay-on-board row keeps a ringed
  seat marker where the color changes.
- Stop times sit at the row's end, in a slot as wide as any time, cross-fading. A live
  time is in the live color. Where it differs from the schedule, the scheduled time
  comes first, small, muted and struck through; a row above a ride's departures keeps
  room for one when any of its departures is live, so choosing one never re-wraps it.
- A ride's title is its badge, headsign, and "agency · kind". Its riding time moved to
  the stops toggle: "11 stops · 28 min", or "1 stop".
- Departure tiles are outlined, radius 12; the chosen one has a 2 px primary border and
  a tonal fill, drawn over the tile so nothing in it moves. Missed and canceled ones
  are flat and muted, and can't be chosen. Lines: the route badge when the departures
  are of several routes, the countdown (live mark and color when real-time) or the
  clock time, the clock time with " · 2 min late" or " · 1 min early", and the label.
  There's no "Departures" caption. The tiles scroll to the screen's edge.
- Under them, a wrapping row of chips: the live status first and tinted (live color,
  or the error container when late, canceled or skipped), "Scheduled" plain; then
  wheelchair access, occupancy, bikes when cycling to stops, and the day's last in the
  error tint. Vehicle numbers aren't shown. Alerts follow, a row each, at least 44 px,
  their descriptions a tap away.
- A walk is "Walk 6 min · 0.3 mi" with a chevron, its steps below; a moved stop's notice
  stays above it. Waits, changes, the ends and No connection keep what they say.

## Transit refresh

Nothing re-plans a trip by itself, and the recalculate button is gone, so:

- Transit re-plans every 30 seconds while its list or Trip details shows. The plan on
  screen stays until the new one arrives; nothing passes through a loading state.
- A journey in the new plan is the one that was open if it has the same trips (trip ID
  and service day) between the same stops in the same order. Then Trip details stays
  open, its times animate, and the chosen departures carry over.
- If the open journey isn't in the new plan, Trip details stays open on it as it was.
  Each ride's departures are asked for by its two stops (`POST /transit/departures`,
  or the same lookup on the device). Until the answer, they come from any journey in
  the new plan with a ride between the same boarding and alighting stops; where there
  is none, the last list stays. If a later plan has the journey again, Trip details
  moves onto it.
- Trip details closes only when the trip changes (ends, or how stops are reached), or
  the rider goes back.
- The first ride's departures are made by the clock: one can be made if it leaves once
  the rider, setting out now, can be at the stop after the walk to it. As time passes
  they turn Missed, and the journey re-times as it does when an earlier choice makes a
  later ride's departure unreachable. A departure the rider chose stays while it can be
  made.
- When every departure of the first ride is gone, the header says "No departures left"
  and when the last one left. The first ride's tiles are all Missed, with a notice
  under them: "No more departures today" if the last one was the day's last, "No
  departures left" otherwise. The rides after show no times or departures, and the
  start and end no times.

As built (step 5):

- The 30 seconds run from transit's last answer, while the transit tab or Trip details
  shows with the app in front. A plan older than that when the tab is shown again is
  refreshed at once. A refresh that fails leaves the plan and its status line as they
  are, and the next one asks again.
- A plan with the same journeys in the same order is shown at once: each row's times
  change in place, and its timeline and the axis ease to the new ones. If its
  minutes on the streets change, its second line cross-fades where it is.
- A plan that adds, drops or reorders journeys, and any plan while Trip details is
  open, waits until no finger is down and 400 ms after. Then rows grow in, shrink out
  and slide. The selected journey stays selected and held by its identity; if it's
  gone, the first is selected.
- A ride with no trip ID is told by its route and its scheduled departure instead.
  Two journeys of one plan with the same identity are told apart by their order.
- The leg fetched for a chosen departure stands in until it's fetched again for the
  new plan, so its stops and its line on the map don't go and come back.
- A departure turns Missed at the moment the rider can no longer make it, like a new
  plan: once no finger is down, and 400 ms after. The plan's own misses still count.
- Departures taken from another journey are restated for this ride: route, headsign
  and service day as this ride's list would give them, its own run marked suggested,
  and none marked missed, since that was the other journey's.
- While Trip details is open, the map draws its journey with the departures taken,
  whatever is selected in the list under it. Back on the list, the map shows the
  selected journey.
- Besides the 30 seconds, transit re-plans just after the soonest listed journey's
  time to leave passes, so no row says "Go now" for one that's gone. Rows have no
  clock of their own; the answer is shown like any other. The clock asks at most once
  every 5 seconds, never while a refresh is under way, and never twice for the same
  journey under one plan. A plan that arrives with a journey already gone is asked
  again once, 5 seconds after it arrived; if that answer still has a gone journey, it
  waits for the 30 seconds. This holds with Trip details open too.
- On a new plan, Trip details first looks for a journey made of exactly the
  departures now taken (same trips and service days, or route and scheduled time
  without a trip ID, between the same stops, in order), whether the rider or the clock
  chose them. It moves onto that journey and keeps it as the open one from then on.
  The choices carry over and are now that journey's own, so "Suggested" cross-fades
  onto their tiles. The list under the page selects it, so Back lands on it, and the
  map doesn't move. Failing that it looks for the journey it had, then borrows
  departures as above. While any ride has no connection, the first step is skipped.
- A ride's wait row stays where it is whatever happens. With no connection on the ride
  or one before it, the row is blank: no icon, no text, the rail running through.
  "Change at" stays where it's a change, without the wait. Going blank and back
  cross-fades. Whether the row exists is settled when the page first shows it: a plan
  wait of a minute or more, a change, or, for a ride after the first with a known walk
  to it, more than one listed departure that runs. It then holds for that opening, so
  a tile turning Missed or a borrowed list never adds or drops it.
- A ride's boarding and alighting stops keep the room for their times when they have
  none, so the tiles below don't move; the times fade out and in.
- At large text a ride's title keeps the room of the longest headsign any list has
  given it while the page is open. A newer list that drops one doesn't shrink it; one
  that brings a longer one grows it as that plan is shown, with no finger down, so
  choosing that departure later moves nothing.

As built (departures looked up):

- Lookups run only while the open journey is missing from the plan. Each new plan
  without it asks once per ride, and drops what the plan before was still waiting for.
- A ride is asked around the departure it takes: two before it, and seven from it on,
  which is that departure and the six after, as a plan lists them.
- A first ride with every departure gone is asked around the current time, so
  departures still to come show up and the journey can come back: "No departures
  left" cross-fades to when to go, the notice under the tiles to how the departure
  taken is running, and the rides after get their times back. The header and the
  tiles don't move; what's under the tiles moves by the difference between the notice
  and the status line, as it does when the departures run out.
- A later ride with no connection is asked around when the rider gets to its stop.
  The rides after it aren't asked: nothing says when the rider would be there.
- An answer is shown like a new plan: once no finger is down, and 400 ms after.
  Departures are restated for the ride as borrowed ones are, the chosen one stays
  while it's listed and can be made, and "missed" is worked out here, from the clock
  and the ride before, not asked for.
- Which list a ride shows, first that exists: the one looked up for this plan; the one
  last looked up; one borrowed from the plan; the one it had. So a ride that has been
  looked up never flips back to a borrowed list between answers.
- An answer with no departures changes nothing: the list showing stays, and a gone
  journey stays gone.
- A lookup that fails changes nothing, and the next plan asks again. A source that
  doesn't have the lookup at all is not asked again while the app runs; borrowing
  carries on as before.
- Everything looked up is dropped, and anything still being asked is abandoned, when a
  plan has the journey again (or one made of the departures taken), when Trip details
  closes, and when the trip changes.
- Wait rows and title room hold as above: a looked-up list never adds or drops a wait
  row, and can only grow a title.
- The header's top line no longer changes height when "No departures left" is shrunk
  to fit: it grew by 1.5 px going gone, and shrank coming back.
- A journey row that came back under Trip details and is dropped again before it
  ever grew in (the list under the page doesn't animate) now leaves after the frame.
  Before, that asserted while the rows were built.

## Sheet library: recommendation for the anchors

The problem: both anchors rest with a row and the buttons showing below the content the
anchor names, and that row is one that otherwise lives in the list.

What the library does today (`lib/sheet/src/`):

- `SheetAnchor.section(id)` resolves through `SheetGeometry.extentShowing(y)`: the
  extent that shows the content down to `y` above `bottomInset`.
- `bottomInset` is the navigation bar plus the scaffold's bottom bar, or the keyboard.
  A page opts into the bottom bar with `showsBottomBar`, which is how nav-bar pages get
  anchors that clear the bar.
- The viewport is as tall as the content shows at the highest rest and moves with the
  sheet, so a sliver pinned to the viewport's bottom is off screen whenever the sheet is
  lowered. A pinned sliver can't do this.
- The first rest must be an anchor (`initialAnchor`), and no anchor may lie inside a
  free range.

Built (step 1), as general additions to the library:

- **`SheetContent.footer`.** A widget the library keeps at the bottom of the window (or
  of the wide-window column), inside the page so it comes and goes with it. Its height
  joins that page's bottom inset, so section anchors and the end of the scroll clear it
  with no other change. The buttons go here.
- **`SheetSlot(id, child)` and `SheetContent.held`.** Every row sits in a slot, and the
  page says which slot is held. A held slot's child is painted over the content at the
  slot's position, kept between the content's top and the footer's top; the slot keeps
  its place and size in the list. The child stays the slot's child, so its state and a
  scrub in progress carry on. Following a drag or a scroll builds, lays out and paints
  nothing.
- **Changing which slot is held** animates (200 ms, ease out). Each hold has a strength:
  the outgoing child's eases to nothing, so a docked row slides back to its place, and
  the incoming child's eases to full, so a row below the buttons rises from behind
  them. When the incoming child would come to rest where the outgoing one is painted,
  they cross-fade in place instead.
- **`SheetSlot.displacementOf(context)`** tells the child how far it's painted from its
  slot, for the docked shadow.
- **Anchor rule.** A section anchor adds the held slot's height when that slot starts at
  or below the line the anchor shows down to, because the child is then docked at that
  rest. Both of this page's anchors qualify. An anchor below the slot doesn't.
- **`SheetAnchor.footer()`** rests with only the handle, the held child and the footer
  showing: the lowest anchor.
- **`initialSection` and `initialMaxFraction`** open the sheet inside a free range,
  showing down to a section but no higher than a fraction of the window.

This page declares: anchors `footer()` and `section(modes)`; one free range from
`section(modes)` to `full()`; the buttons as footer; every row in a slot, the selected
one held.

What the page has to respect:

- A slot must be built to be held, so rows can't sit in a lazily built list.
- A held child whose slot is removed in the same frame just vanishes. Rows that
  cross-fade between modes need slots that stay, or a fade of the page's own.
- `held` going to or from nothing moves the anchors by the row's height, so a
  placeholder row always holds the dock.
- The held child is painted outside any clip or opacity its list ancestors apply.

Not verified: screen-reader semantics for a child held at the top while its slot is
scrolled far out of view.

Naming: `SheetPlacement.docked` already means the wide-window column, so the library
says "footer", "slot" and "held", not "dock".

### When an anchor moves

Today (`SheetController._setAnchors`): a sheet resting at an anchor follows it at once
when it moves, with no animation, and a sheet resting in a free range keeps its fraction
of the range when the range's ends move.

Both anchors here sit on the header's height, the held row's height and the footer's
height. The design keeps all three constant, so the anchors don't move in use:

- Rows are one height in every mode, and so are the placeholder row and the "no route"
  message that take the row's place.
- Steps and Start, and Trip details, make a footer of the same height.
- The trip card and tabs don't change height with mode, loading or errors.

What the page must do: keep those heights constant, and never change one in a single
step. A test resolves the two anchors in every mode, while loading and with no route,
and expects the same extents each time.

What the library must do: nothing new. When an anchor does move (the window is resized
or rotated, or the system text size changes) following at once is right, since the
whole layout changes in that frame. The same goes for keeping the fraction of the free
range.

### In the wide-window column

At 600 px wide and up the sheet is a column on the start edge. It still rests at its
anchors and still lowers, so the rules are the same:

- The footer sits at the bottom of the column, as wide as the column.
- The held row stays between the content's top and the footer's top, as wide as the
  content.
- The anchor rule and both anchors apply unchanged.
- Scrubbing's "visible map" is whatever `SheetView.obscured` leaves, which in the
  column is everything beside it, so the camera rarely needs to pan.

## Data the rows need

All of it is built. The app parses Valinor's OSRM-format output (Ferrostar asks for
`"format": "osrm"`), on the server and on the device alike, and reads what Ferrostar
drops in a pass of its own (`crates/routing_flutter/src/route_details.rs`).

| Row needs | Where it comes from |
|---|---|
| Road names, and the route's name | Each step's `name` and `ref`; named in Rust across the routes returned together |
| Tolls, ferry, freeway | The step intersections' `classes`, or the runs below when present |
| Speed profile | Valinor's runs when present; otherwise the OSRM annotation joined to intersection classes |
| Road type, bike and foot infrastructure, the true tolled stretch | Valinor's `valinor_details.runs`, per edge |
| Elevation, climb and descent | Valinor's `valinor_details.elevation`, sampled every 30 m for cycling and walking |
| Each step's maneuver, for the Steps arrows | The OSRM step's `maneuver` |
| Transit position at a time | Each ride's stops with times and coordinates, snapped onto the leg's shape |

Valinor's part is an extension asked for by `valinor_leg_details: true` (schema in
`valinor/docs/osrm-leg-details.md`). Without the option the response is unchanged, and
Ferrostar parses it either way. A router that doesn't send it still works: the app reads
routes from the annotation and classes, with two tones, no elevation and no "Toll" label
on the profile.

### Traffic

The hosted router's `auto_traffic` costing is `auto` with live speeds and road closures.
`OnlineRouteSource` (`lib/directions/online_routing.dart`) asks for it for every
driving request, reroutes included (`onlineCosting`), in every entitlement state: it
isn't premium. The device's router (offline mode on, or a build with
`CARDINAL_ROUTING_URL` empty) is always asked for `auto`: it has no live traffic. Map
matching (`trace_attributes`, on the device) stays `auto`.

Every street route request, of either router and any costing, departs now
(`"date_time": {"type": 0}`, the moment the router gets it) with
`prioritize_bidirectional: true` (`DirectionsAdapter.valhalla` in
`crates/routing_flutter`): with a time, `auto` gets historical speeds and
`auto_traffic` live ones, and the bidirectional search keeps the alternates.

The route model keeps congestion and draws it (`TrafficTones` in
`lib/directions/route_tones.dart`) for routes whose answer has each leg's
`annotation.congestion`: the line's (`DirectionsRoute.congestion`) on the map, and
each run's `congestion` in the speed profile. A Valinor answer's runs come from its
`valinor_details`, which say nothing of traffic: they're placed on the annotated
segments they cover and split where the traffic changes (`router_profile` in
`crates/routing_flutter/src/route_details.rs`), so they carry it as the line does.

What the response gives for names, and its limits:

- A freeway is `I 5 North` with no street name; a state route is `SR 99` with no
  direction. In the United States an Interstate is written `I-5 North`. `WA-99` isn't
  possible: the response carries the country, not the state.
- A road with a name and a number is called by its name. Only a road with no name,
  usually a freeway, goes by its number.
- Valinor's standard output marks a whole maneuver as tolled if any part of it is, as
  Valhalla does. The runs carry the true stretch, and "Toll" is written on the profile
  only from those.
- Sidewalks mapped as their own ways arrive as footways, the same as park paths, so a
  walk's share of "path" can't be trusted. Captions make no share-based claim for
  walking.

Not yet checked against real planet tiles: the routing tiles are no longer on the build
machine, so this was tested on Valhalla's captured Seattle trips and on Andorra test
tiles with elevation.

## iOS

Native per platform, as elsewhere in the app. iOS has edge-case mockups only (on the
canvas linked above), drawn to settle these points before it's built:

- **Trip card:** one grouped inset card, with X and swap as round buttons beside it.
- **Tabs:** a segmented control whose segments are two lines tall, the icon over the
  time, about 44 pt. Icon and time side by side don't fit four segments.
- **Rows:** separate cards with a gap between them, not one grouped list, so a row
  looks the same in place and docked.
- **Buttons:** capsules in the footer, over the home indicator.
- **Glass:** the sheet is translucent while it's low, which is where the row docks.
  The selected row, the cards and the Steps button are translucent tints there, and
  nothing paints an opaque backing; the library clips the list out from behind them.
- **Dark mode:** the profile's freeway tone is the lighter, more prominent one.

The docking and scrubbing rules are the same as Android's.

Not designed yet: transit and cycling rows on iOS, and right-to-left layout.

## Build order

1. Sheet library: the footer, slots and the held slot, the lowest anchor, opening inside
   a free range. Done.
2. Route data already in the response: road names, the route's name, toll, ferry and
   freeway, speed runs. Done.
3. The picker for street modes: trip card, tabs with parallel planning, rows, selection
   and docking, large text. Done. Transit keeps its old list under the new header.
4. Steps restyled, and Trip details as a pushed page. Done.
5. Transit rows in the new shape: tap selects, a docked row, a Trip details button;
   transit that refreshes itself; Trip details at large text. Done.
6. Scrubbing and the map marker. Done.
7. Valinor's added route fields: road-type runs and elevation, for the cycling and
   walking bands, driving's third tone and the "Toll" label. Done, and drawn in the
   rows, with the legend and the arrows on Steps.

## Still open

1. The new fields haven't been checked against real planet tiles (see "Data the rows
   need").
2. iOS has never been run with any of this.
