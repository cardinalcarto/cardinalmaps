# Go mode for transit

Status: design agreed 2026-11-30, being built on `go-mode` in the order at the end.

## Goal

Go mode follows a transit trip as the rider takes it: where to walk or cycle for each
transfer, when the vehicle comes, and how many stops are left on board. It keeps running
while the rider does anything else in the app, and with the screen off.

Go mode does not combine itinerary and turn-by-turn into one screen. They stay separate:

- **Go mode's screen** is the live itinerary: trip details' itinerary, with the same
  detail, plus go mode's state (where the rider is, the countdown or stops left). A
  transfer's row has a button that opens turn-by-turn for that walk or ride (the
  existing navigation screen, walking or cycling). Its route stands on its own, not under
  the directions page, since the bubble opens it from anywhere.
- **No trip details for a journey go mode is following.** Two views of one journey drift
  apart (go mode re-times, trip details doesn't). Tapping Go replaces trip details with go
  mode's screen, and opening that journey's trip details from directions while go mode
  runs opens go mode's screen instead. Other journeys open trip details as usual.
- **The bubble** appears whenever go mode's screen isn't showing, turn-by-turn included,
  and leads back to go mode's screen.

## Starting

- **Go** on trip details and on the selected row of the itinerary list starts go mode
  for that journey. Where it starts is set by where the rider is (see *States*).
- **Auto-start** (`GoAutoStart`), only while trip details is open and on screen (no page
  over it, the app in front), with go mode idle: not while it follows another journey,
  which would need "End your current trip?", a question an auto prompt shouldn't raise.
  - **Trigger:** go mode's own boarding rule (`BoardingWatch`, from the signal functions
    go mode uses, `atStop` and `pastBoardingStop`). The rider was at a boarding stop of
    the journey, the first ride's or any later one's, and then is on that ride's line,
    within `offLineDistance`, more than 60 m past the stop along it (`boardedDistance`),
    in the vehicle's direction, at any speed. No time or real-time guard.
  - **Dialog:** "Looks like you boarded the 44", with **Go** and **Change line**
    (`showBoardedDialog`, mocks B1/B2). The line is the departure go mode would pick on
    boarding (`boardedDeparture`, *Which departure was boarded* below), from the
    journey without the clock, since trip details may already have moved the ride off
    a departure that has left.
  - **Go** starts go mode riding that departure, the rest re-timed, and its screen takes
    trip details' place, as Go does. No "On the 44?" card follows: the rider just said
    which line; Change line stays on the ride's row.
  - **Change line** opens the Change line sheet (`showChangeLine`) with every vehicle that
    left the stop around then (`GoController.linesAround`, `linesQuery`,
    `withStopLines`, as go mode lists them). Picking one of the ride's departures
    starts go mode riding it, whatever the departures chosen before it say of when
    the rider could be at its stop; any other starts riding the departure boarded and
    plans again from the line picked (`correctLine`), as a line correction does.
  - **Backing out** of the dialog or the sheet (dismiss, back, tap outside, Cancel) means
    it isn't shown again for the rest of the app session, for any journey
    (`GoController.autoStartDeclined`, in memory only). iOS alerts aren't dismissed by
    a tap outside, so there the dialog has **Not now**, a cancel action under Go and
    Change line, which backs out the same way; Android's has no button for it.
  - **Fixes:** the app's shared ones (`SharedFixes`), taken as walking (the activity that
    assumes least) and in the foreground only: not `background`, so no foreground
    service, and let go of as the app is hidden or a page covers trip details: one of
    the sheet's, or one over the sheet, such as Settings, which is told by trip details'
    tickers stopping (`TickerMode`). The stops the rider was at are forgotten then. With the
    screen off before boarding, there's no auto-start, and the rider taps Go.
- **Go on another journey while go mode runs** asks "End your current trip and start
  this one?" rather than switching silently.
- Go mode never starts without the rider's intent: no foreground service before Go is
  tapped. With the screen off before boarding, there's no auto-start, and the rider
  taps Go.

## States

One controller, `GoController`, independent of widgets like `NavigationController`, so
the screen, bubble, notification, Live Activity and later a car screen all show the same
trip.

| State | Bubble shows | Leaves to | When |
|---|---|---|---|
| idle | — | waitingToLeave | Go, the journey starting with a walk (or bike ride) to the first ride, rider away from its boarding stop, before the time to leave |
| | | transferring | Go, rider away from the next ride's boarding stop, otherwise |
| | | waiting | Go, rider at the next ride's boarding stop |
| | | riding | Go from the boarding dialog |
| waitingToLeave | min until the time to leave, over min until the first ride leaves | transferring | the clock reaches the time to leave, never movement: "Time to leave" alert; also when real-time data or planning again put it at now or before, with the alert; with none when picking a departure or Undo does; no alert once the vehicle has left (the app kept from running past the time) |
| | | waiting | rider reaches the boarding stop early: no alert |
| transferring(leg) | min until the next ride leaves (once it has left, the next of its line); for the last leg, min to arrival | waiting | rider reaches the boarding stop (turn-by-turn closes itself) |
| | | arrived | last leg reaches the destination |
| waiting(ride) | min until the vehicle comes; once it has left, min until the next of its line | riding | rider moves off from the stop along the line, more than 60 m past it |
| transferring to a ride, waitingToLeave, or waiting | as that state | riding | rider taps "I'm on board" (no GPS underground) |
| riding(ride) | stops left | transferring(next) | rider gets off at the alighting stop, or taps "I got off" |
| | | arrived | alighting stop is the destination |
| transferring, waiting or arrived, after a ride | as that state | riding(that ride) | rider confirms "Still on the 44?" |
| arrived | — | idle | End, or 5 min after arriving |
| any | — | idle | End |

**The time to leave** is for the first ride only: `departure − (walk + 2 min) / 0.85`,
the departure as go mode counts down to it (real-time when known, else scheduled) and
the walk the journey's first leg (`leaveTime`, `leaveMargin`, `leaveShare`). That leaves
2 min plus 15% of the time from leaving until the vehicle leaves to spare at the stop,
so the countdown runs at the clock's speed and moves only as the departure does.
Waiting to leave is entered only from Go, and kept by planning again from here while
in it (even if the new time to leave has passed, which ends it with the alert); never
entered from transferring or any later state; fixes and the activity are as
transferring's, and turn-by-turn for the walk is offered as it is then.

Events that change the trip without changing the kind of state:

- **A departure left** (transferring to a ride, waiting to leave, or waiting). Shown, never asked, and
  never re-timed by itself. When the time the rider saw for the ride's departure (the
  real-time one if there was one, otherwise the scheduled one) plus a minute
  (`missGrace`) has passed, the rider hasn't boarded, and the departure's own vehicle
  isn't reported, with a position from the last 2 minutes, at the boarding stop or
  before it along the line (a bus held at the stop hasn't left), the departure has
  left (`GoController.left`). No fix is needed, and how far the rider is from the stop
  doesn't matter: near and far behave the same.
  - The ride's row says **"Left 8:44"**, the time the rider saw, and its tile "Left".
    Go mode never says "Missed" anywhere the rider reads it.
  - The hero, the bubble, the notification and the Live Activity count down to the
    next departure of the same line from that stop that hasn't left too, labelled
    **"Next 44"**.
  - The legs after aren't planned again or re-timed until the rider picks a departure
    (with Undo), plans again from here, or boards (*Boarding* below).
  - No alert, sound or heads-up, on either platform: the ongoing notification and the
    Live Activity just update.
  - The next of the line is the ride's next listed, if its short list of departures
    has one. If not, the device's timetable is looked further ahead from the stop
    (stop departures, in spans of up to two hours, the router's limit), for one of the
    line that lets the rider off at the alighting stop, until the service day ends
    (`serviceDayLength`, 28 hours from its date's midnight at the stop). That's looked
    up once per departure that left, not on each 30 s refresh. While it's being looked
    up, the face stays as it was (no "Left", no "No more departures"), so nothing
    flashes. Once every one it found has left too, it's looked up on from the last
    (skipping those found before), and until that answers the face stays "Next 44"
    with the last found, never the countdown of the departure that left first; a
    retry after a failure keeps "[44] left". The face changes only when an answer
    comes.
  - One that fails (or can't be asked, without the stop's feed or the line) claims
    nothing about later service (`DepartureLeft.nextUnknown`): every surface says only
    that the departure left. The hero reads "[44] left" over "–" beside "Left 8:44",
    with what's next in the line under the bar; the bubble "Next [44] –"; the
    notification and the Live Activity "44 left at 8:44 AM", over the walk or the stop.
    Planning again is the rider's: they end go mode and plan anew. It's asked again quietly on each
    refresh, and the face changes only when an answer comes.
  - Only when a lookup succeeds and finds none for the rest of the service day does it
    say "No more departures today" (`DepartureLeft.noMoreToday`), with Re-plan in the
    line under the bar.

  This replaces "Did the 44 leave without you?" and the automatic re-timing after a
  miss: riders found the question upsetting, and when go mode guesses wrong it should
  be wrong in ways the rider can read, not prevented by guards. Without real-time data,
  a late bus is shown as left while the rider waits for it; they get on, and boarding
  sorts it out.
- **Tight connection** (transferring, or waiting to leave). When real-time data has the departure the rider
  is walking to leaving before they can be at its stop (the ride before's arrival plus
  the transfer), the data alone doesn't re-time the trip: the departure stays, and a
  notice says "Tight connection: the 40 may leave before you get there", with one tap
  to switch to the next departure they can make. It's posted once per departure, and
  withdrawn if the prediction recovers, the rider switches, or they reach the stop,
  where the clock says whether it left, as above. Go mode holds the departures of the rides
  taken and the one ahead (`ConnectionChain.holding`); trip details holds none, so it
  re-times as before.
- **Line correction.** On boarding, the selected departure is assumed. If other
  departures left that stop around then, go mode shows a prompt to correct it, because
  lines differ in their stops and the screen must show the vehicle the rider is on.
- **Rider changes the trip.** The itinerary can always be changed in go mode: choose
  another departure of a ride (re-timing what follows), or Change line. There's no
  "Re-plan from here": riders took "here" for where they were on the bus, planned
  again early it lost a trip that worked, and late it gave nothing over ending go mode
  and planning anew. Re-plan shows only where go mode knows the plan broke (no
  connection, no more departures today, a re-plan that failed). A
  re-timing the rider chose (another departure, a line correction onto one of the
  ride's departures, a tight connection's switch) says "Trip re-timed · arrive 9:35 AM ·
  Undo"; Undo puts the ride back on the departure it took before.
- **Notices in the line under the bar** (the rider's re-timing, the approach alert) stay until the next change of state (its kind or the ride; a
  journey planned again isn't one, so the notice that says why stays with it), or until
  the rider dismisses them.

Arrived ends by itself after 5 minutes: riders put the phone away on arrival, and the
trip home shouldn't start from a stale go mode screen.

- **Change line** lists every line that left that stop around the boarding time, not only
  the ride's alternatives: boarding the wrong bus is when correcting matters most.
  Picking one that doesn't serve the alighting stop re-plans from that ride.
  It's on the ride's row on go mode's screen for the whole ride, however the rider
  boarded, with the same sheet and the same Undo as the card below; boarding said
  rather than noticed lists the lines too, without the card. A journey planned from
  the ride has nothing to change on its rest.
- **After a manual Go**, when boarding is detected and other lines left that stop then,
  a non-modal card asks "On the 44? Change". It stays until the rider passes the first
  stop after boarding (by progress along the line; without fixes, by the vehicle's
  position, then the timetable), or gets off. The auto-start dialog covers the other
  path.
- **Rode past the alighting stop.** Getting off is assumed early (see *Signals*), so the
  ride's line is watched after it. If the rider keeps moving along it well past the stop,
  go mode asks "Still on the 44?" once for that ride, and changes nothing until they
  answer; the arrived timer keeps running meanwhile.
  - **I'm on it:** riding that ride again, and the rest of the trip planned from it. If that
    fails, the rider stays on the ride, with the failure shown, until they leave its
    line. A plan asked for before the answer, still coming, is dropped: the rider
    saying they're aboard wins.
  - **I got off** (dismissed): they got off; the line isn't watched any more.
  - The question is withdrawn unanswered when the rider leaves the line or boards the
    next ride, which also end the watch.

### Signals

- **At a stop:** within a radius of the stop (proposed 40 m, plus the fix's accuracy).
- **Boarded:** waiting (at the stop, or reached it on the way), then on the ride's line
  (within `offLineDistance` of it) more than 60 m past the boarding stop along it
  (`boardedDistance`), at any speed. Moving off sideways, or back the way the vehicle
  comes, never counts. No time or real-time guard: those fail without real-time data, or
  when it's wrong. A rider who walks on along the line is taken to have boarded; they'll
  see it, and can plan again from where they are.
- **Which departure was boarded,** on leaving the stop and on "I'm on board" alike: the
  departure taken if its own vehicle is reported at the stop or near it (before it
  along the line, or within 100 m past it); otherwise the departure of the planned line
  whose time (real-time if known, else scheduled) is closest to the moment of boarding
  (the last fix at the stop, or the tap), one already shown as left included, the
  earlier on a tie. It's taken whatever the rides before it say of when the rider
  could be at its stop (`ConnectionChain.board`), as the auto-start's dialog takes it
  too: the rider is on it. The rest of the journey is re-timed from it, without a
  notice: the rider didn't choose it, so there's no Undo, and Change line corrects it
  as ever, onto any of the ride's departures the same way.
  *This rule is the implementer's decision, not the user's.*
- **Got off:** assumed as soon as the rider is within 30 m of the alighting stop along
  the ride's line, or past it, while on the line. No speed or wait: a stoplight can't be
  told from a stop by speed, and one 40 m or more before the stop doesn't count. A wrong
  assumption is caught by riding past.
- **Rode past:** on the trip's line past the alighting stop, more than 200 m past it,
  faster than walking, for a few fixes. The trip's line on past the stop is looked up
  once as the ride is boarded (`/transit/ride` without an alighting stop), so a route
  that turns after the stop is followed round the turn; until that answers, or if it
  fails, the ride's line is carried on straight past its end. Walking on along the
  street never counts.
- **Stops left while riding:** from the rider's progress along the ride's shape. Without
  fixes (underground), from the vehicle's real-time position, then from the schedule.
  The number stays on screen either way.

## Go mode's screen

Built as the approved mocks' sections A and B (canvas
https://claude.ai/artifact/EVVQUtRMPVc8oiAmxsDXeR), at `/go` (`GoPage`):

- **The hero** (`GoHero`), held at the top as the itinerary scrolls, is one height in
  every state and for the prompts that take it over, from the text scale alone
  (`GoHeroMetrics`): what the rider is doing and End (Done once arrived); what the
  number counts down to; the bubble's number with its facts; the bar (`GoTrackBar`:
  the walk left and the time to spare, the vehicle coming, the ride's stops); its two
  labels; and the line under the bar (`GoLine`), where go mode speaks: "On the 44?
  Change", a tight connection with Switch, planning again, a re-timing with Undo, no
  more departures today with Re-plan; otherwise what's next. Once the ride's departure
  has left, what the number counts down to reads "Next [44] leaves in" (or "arrives
  in"), beside the next one's time; with none, "No more departures today" beside "Left
  8:44"; when that isn't known, "[44] left" beside "Left 8:44". Waiting to leave,
  it reads "Leave in", the number the minutes until the time to leave, beside "for the
  [44] at 8:44 AM · 6 min walk", with the bar and its labels as on the way (the time
  to spare as it would be setting off now). From the approach alert on, the hero takes the container tone. "Still on the
  44?" takes the hero over.
- **The itinerary** is trip details' (`JourneyItinerary` with `ItineraryProgress`):
  the legs done fold into one row that opens them; the rider's leg is marked; the walk
  or ride on the streets they're on has Directions, which opens the existing
  turn-by-turn over go mode's screen (`/go/navigate`), from where they are if a fix
  is fresh enough for go mode's rules, else from the leg's start. Later legs on the
  streets have none: from where the rider is, their way would skip the rides before
  them, and turn-by-turn from their start would only route from the rider again. Turn-by-turn closes itself,
  back to go mode's screen, as go mode takes the rider past that leg: at the next
  ride's boarding stop by go mode's own rule (*At a stop*), so the two never
  disagree, on board, at the destination, or as go mode ends (`GoDirections`); a
  journey planned again lets it carry on to where it was going; the ride ahead has "I'm on
  board", on the way to its stop as well as waiting at it; the ride being ridden its
  stops left, "I got off", and Change line while other lines left its stop around
  boarding (`GoController.lineChoices`), for the whole ride; departures gone say Left,
  the one taken "Left 8:44" on its row once it has (go mode's tiles never say Missed:
  one the rider can't make is muted, without a label). Arrived shows the journey taken
  (`JourneySummary`).
- **The lowered sheet** shows the hero alone. **The map** draws the journey with the
  rider's leg as ever and the rest dimmed, the camera on that leg; the rider's dot is
  the map's own.
- **Go** is on trip details' bottom bar and beside Trip details under the itinerary
  list, acting on the selected journey (`startGo`). From trip details, go mode's
  screen takes its place. Trip details for the journey go mode follows opens go
  mode's screen instead.
- **The boarding dialog** (`showBoardedDialog`) and the Change line sheet
  (`showChangeLine`) are shown over trip details by the auto-start (*Starting*).

## Approach alert

One alert per ride, about 3 minutes before the alighting stop: "Get off at Pine St in
3 min". There is no second alert. With tightly packed stops, the rider is already
getting ready by then.

It comes on whichever is first: the ride's estimated arrival is 3 minutes or less away,
or the rider is past the stop before the alighting stop by where they or their vehicle
are along the line, whatever the time says. The stop count catches a ride the timetable
gets wrong, as when go mode takes the rider to be on another run of the line. Either
reason must hold on two of go mode's estimates at least 5 s apart, so a moment's dip
doesn't bring it; checked on every fix and every 5 s, it comes within about 10 s of
being due. Rides with less than 3 minutes left at boarding get none.

- Android: a high-priority notification on its own channel.
- iOS: a Live Activity update with an alert, which expands the Dynamic Island and plays
  a sound. Without an activity showing (Live Activities turned off or unavailable, or
  the activity swiped away), a local notification in its place, in the same words
  (`goAlertsOf`), with a sound; tapping it shows go mode's screen (`showGoScreen`, as
  the activity's `cardinal:///go` does). The native code decides, since only it knows
  whether an activity shows (`GoLiveActivity.alert`).

While Cardinal is in front, no alert interrupts: go mode's screen and bubble say the
same. Its notifications still update, quietly: on Android the alert is posted silent
(`NavigationAlert.quiet`: no heads-up, sound or vibration); on iOS the Live Activity
is updated without an alert configuration, and go mode's notifications show no banner.
In the background they alert as above. An alert alerts once, as it's posted: one
posted quietly in front stays quiet as the app goes to the background, rather than
buzzing late for what the rider already saw, and one that alerted in the background
isn't posted again as the app comes to the front.

A ride shorter than 3 minutes gets no alert: the rider just boarded and is watching.

## Time to leave alert

One alert per departure, as the clock reaches the time to leave for the first ride
(waiting to leave ends): "Time to leave", over "Walk 6 min to Alder St & 12th Ave for
the 44 at 8:44 AM" (`LeaveAlert`, `goAlertsOf`). None when the rider reaches the stop
early or boards first, nor when the rider's own pick of a departure, or Undo, moves
the time to leave to now or before. Real-time data or a plan made while waiting that
does so alerts, as the clock does. None once the vehicle's time has passed, as when the
app was kept from running past the time to leave. It goes the same ways as the approach alert, with the same rule
in front: on Android a high-priority notification on the alerts channel, quiet while
Cardinal is in front; on iOS a Live Activity update with an alert (or the local
notification in its place), quiet in front. It stands until the state next changes,
as at the stop, where the Android alert is taken away.

## Bubble

Built as the approved mocks' section C (C1–C5), in `lib/go/go_bubble.dart`.

- **Where:** `GoBubbleLayer`, over the sheet scaffold and its pages in the app's shell
  route, so it's over every sheet page, the home map and turn-by-turn
  (`/go/navigate`), and under dialogs and Settings. Shown whenever go mode follows a
  trip, isn't arrived, and the page showing isn't go mode's screen (`/go`). It fades
  in and out.
- **Faces** (`GoBubbleView`), native per platform, light and dark:
  - waiting to leave: two lines, centred, as transferring's: "Leave" and the minutes
    until the time to leave, over the ride's badge and the minutes until it leaves;
  - transferring to a ride: two lines, centred: the walk glyph (the bike when
    cycling) and the minutes of it left, over the ride's badge and the minutes until it
    leaves, in the live color when real-time;
  - the last walk, to the destination: one line, the walk glyph, the minutes to
    arrival, a flag;
  - waiting: the badge and the minutes until it leaves, live when real-time;
  - once the ride's departure has left, transferring or waiting: "Next" before the
    badge, and the minutes until the next of its line ("–" with none);
  - riding: the badge and the stops left ("Next stop" for the last), or the minutes
    to the stop when the stops aren't known;
  - "Still on the 44?" pending: the badge and "Answer", filled in the primary color,
    with no ring;
  - arrived: none.
- **The ring** fills clockwise from the top toward the next state, from the bar on go
  mode's screen (`GoTrack.progress`, which the bar draws from too): while
  waiting to leave, how close the time to leave is, over its last 10 minutes; while
  transferring, how far the rider has come along the street leg's line
  (`streetDone`, which the Android notification's bar fills to as well), in the
  rider's color; waiting, the vehicle's way to the stop, live or muted as the departure is
  real-time or scheduled; riding, the rider's way along the ride, in the route's color.
- **Changes** ease: the size between one and two lines, the ring, and the values fade.
  The bubble keeps its anchor as its size changes (its side against a side, otherwise
  its middle), so it doesn't jump.
- **Text size:** it grows with the text up to 2×, as go mode's large number does; a
  value too wide for the window at that size ends in an ellipsis. Nothing is cut off
  vertically.
- **Tap** shows go mode's screen (`showGoScreen`, which the Android notification and
  the iOS Live Activity use too): back to the one in the stack of pages if there is
  one, the pages over it closed (turn-by-turn over it going on), else pushed over the
  page. It never stacks a second go screen.
- **Long-press** shows the peek: go mode's top (`GoHero`), with nothing to tap in it,
  above the bubble (under it with no room above), lined up with its side, over a light
  scrim, with a haptic tap; the bubble stays under the finger, a little larger. Lifting
  closes it. Go mode is held while it shows, as on its screen.
- **Drag** moves it under the finger. Let go, it carries on by its speed (iOS's fast
  deceleration: the speed times 0.099 s) and eases to rest on an ordinary spring:
  - if its edge would be within 76 of a side of the window, against that side, inset
    12;
  - otherwise where it comes to rest, so it can sit mid-screen; dropped still, that's
    where it was dropped.

  It's kept 12 inside the system bars, the keyboard and the app's navigation bar.
  Where it rests is remembered across trips (`goBubblePlace`), as fractions of that
  room: at first on the right, a little above the middle.
- **Tooltip** "Tap to return. Hold to peek." over the bubble, the first time it ever
  shows (`goBubbleTipShown`), once it's in. Any touch, or 8 seconds, dismisses it.

## Outside the app

- **Android:** go mode owns the foreground service (location type), which is today's
  `NavigationService` made general. Turn-by-turn for a transfer runs inside it rather
  than starting and stopping its own, so ending turn-by-turn doesn't end the service.
  The ongoing notification shows the bubble's value and the next step. Waiting to
  leave, it's "Leave in 12 min" over "44 leaves 8:44 AM · Walk 6 min to Alder St &
  12th Ave · 15 min to spare" (to spare if leaving now, as while transferring), its chip "in 12 min" with the walk's icon. Once the
  ride's departure has left, its title counts down to the next of the line ("Next 44
  leaves in 9 min"), or says "No more departures today" over "Alder St · Left 8:44
  AM", or, when whether more run that day isn't known, "44 left at 8:44 AM";
  quietly, never as an alert. Tapping it
  shows go mode's screen (`showGoScreen`). While the rider walks or cycles a leg, it
  has **Directions**, which opens turn-by-turn for that leg over go mode's screen, as
  Directions on the leg's row does (`openGoDirections`). On Android 16 and
  later, a Live Update (`ProgressStyle`, ride stops as points) puts a chip in the status
  bar.
- **iOS:** a Live Activity, kept updated by the app (`TripLiveActivity`), which
  background location keeps alive. It says what the Android notification says: both
  are worded once, in `lib/go/go_outside.dart` (`goNoticeOf`, `goAlertsOf`), and the
  activity's content is laid out from those words (`goActivityContentOf`). Tapping it
  opens go mode's screen: its `widgetURL` is `cardinal:///go`, which
  `GoLinkObserver` takes ahead of the router and shows with `showGoScreen`.
  - Compact Dynamic Island: route badge on the left, and on the right the bubble's value
    (minutes while transferring or waiting, stops while riding; waiting to leave, the
    minutes until the time to leave, "12 min").
  - Waiting to leave, the headline is a count, the number large: "Leave in" **12** min,
    beside "for the 44 at 8:44 AM · 6 min walk"; the minimal Dynamic Island the same
    number.
  - Expanded and Lock Screen: route, minutes, stops left, next stop.
  - Needs a widget extension target. See `docs/ios-native/go-mode-live-activity.md`.

## Structure

- **Fixes:** one owner of the platform subscription (`SharedFixes`) feeds go mode and
  turn-by-turn alike, and keeps going while either listens.
  Fixes run with the screen off only while a listener asked for `background` (go
  mode from Go, turn-by-turn): on Android that's the foreground service; on iOS it's
  passed to native (the `background` listen argument, then `setBackground` on
  `cardinal/navigation/background` as it changes), which allows background updates and
  the blue indicator only then. Trip details' and the auto-start's fixes stop as the
  app is hidden.
- **Location activity:** listeners ask for an activity (walking, cycling, transit,
  driving) rather than the routing library's `NavigationMode`. Go mode asks for the one
  its state needs: the leg's mode while waiting to leave or transferring, transit while waiting or riding
  (iOS's other-navigation type, Apple's category for trains and boats). The owner asks the
  platform for the activity that assumes least (walking, then cycling, then transit, then
  driving), restarting when it changes; only iOS uses it.
- **Plan data:** go mode holds its journey itself, from the parts trip details' holder
  (`FollowedJourney`) is built from, not the holder: that re-times by the clock, which
  would move the ride off a departure by the clock alone, and re-plans from the original
  start. It keeps a `ConnectionChain` made without the time, so the departure the rider
  saw stays the ride's until they pick another, plan again, or board.
  - **Live data, every 30 s, never a plan:** the legs of the departures taken of the
    rides not yet finished are looked up again (`DepartureLegs`, the plan's own
    departures too), with their real-time times and vehicles; and the departures between
    the stops of each ride still to board (`DepartureLists`), which the chain takes as
    its rides' lists (`ConnectionChain.relist`). The ride being ridden keeps the list it
    had at boarding, which line correction picks from; its newer arrival comes from its
    leg.
  - **Planning again** only on events: "Still on the
    44?" answered yes, a line correction to a vehicle that isn't one of the ride's
    departures (`stop_departures` says whether each vehicle serves the rider's stop), or
    the rider asking. From where the rider is, it's a plan with the trip's access mode,
    taking its best journey; from a ride, a plan with `from_ride`, from the next stop the
    vehicle reaches, taking its best journey, which starts with the rest of that ride.
    A plan lists its journeys by departure, so the best is chosen: the earliest
    arrival, then fewer transfers, then the later departure (less waiting).
  - **Holding:** a screen showing the trip holds go mode while a finger is down
    (`GoController.hold`). Live data and journeys planned again wait for the last
    release, the newest kept; what fixes do to the trip (getting on and off)
    doesn't wait.

## Build order

1. `GoController`: states, signals and events, with one test per transition (fake
   clock, fixes and real-time).
2. Go mode's screen, plus Go on trip details and the itinerary list.
3. Bubble, preview and tooltip.
4. Android service ownership, notification and Live Update.
5. iOS Live Activity.
6. Auto-start and the boarding dialog.
7. Approach alert.
