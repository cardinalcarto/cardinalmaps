# Traffic priors from driving traces (proposal)

Status: proposal. Nothing described here is built, except where a section says so.

## Summary

A **traffic prior** is the speed we expect on a kind of road, in an area, at a time of week,
when we know nothing about the particular road.
Today our priors come from transit bus positions (the `valinor-traffic` pipeline).
Buses cover only the roads they run on, read motorways poorly, and report positions in few cities.

This proposal learns the priors from our own users' driving instead. It has four parts:

1. **The phone** measures each navigation session, reduces it to a small table of totals by district and road class,
   and uploads the table.
2. **The ingest endpoint** on the server checks each upload and stores its rows. It stores nothing else.
3. **The nightly job** reads all stored rows and computes the priors from them.
4. **The priors file** is what the nightly job writes. The routing server loads it and uses it in costing.
   We call it a sidecar because it sits beside the routing tiles and is not part of them.

Two requirements shape the design:

- **Learn fast.** A user must not have to drive a road at every hour before we know it is slow.
  A slow drive at 17:00 should change what we expect at 16:00, and what we expect on similar roads nearby.
- **Know little.** We store totals by district and road class.
  We never store a trace, a road, or a location finer than a district.

## Scope

In scope:

- Priors by area and road class: how fast a class of road runs in an area at a time of week,
  and how long its traffic signals and stop signs hold a car.
- Measurement during navigation sessions only.
- Routing on the server. Traffic is online only.

Out of scope, on purpose:

- **Speeds for individual roads.** These come later, with differential privacy.
  Until then, nothing that identifies a road leaves the phone.
- **Learning on the phone.** The phone only reports. It keeps no model of its own.
- **Live traffic.** The priors describe what usually happens at a time of week, not what is happening now.
- **Measurement outside navigation.**

## How the parts connect

```
phone                      ingest endpoint            storage (Tigris)         routing server
-----                      ---------------            ----------------         --------------
navigate and map-match
clean the measurements
total them by district  -> check the upload      ->   weekly Parquet files
upload once per session    store its rows                    |
                                                       nightly job reads
                                                       them all and writes
                                                             |
                                                       priors file (dated) ->  loads the file;
                                                                               costing reads it
```

## Part 1: the phone

Navigation already matches the phone's position to roads locally, because that gives the best navigation experience.
The measurement reuses that match.
Each time the car finishes driving along an edge (one stretch of road in the routing graph),
the phone adds the drive to a few running totals.
At the end of the session it uploads the totals.
Driving off the suggested route counts like any other driving.

### What the phone leaves out

The server cannot clean data after the fact, because it never sees a drive, only totals.
So the phone applies these rules before it totals anything.
The numbers in them are first guesses.

- **Speeds above the limit are recorded as the limit.**
  A drive along an edge faster than the edge's default speed counts as a drive at the default speed.
  One consequence is already applied to the bus-based priors:
  we never assume traffic flows faster than the default speed.
- **Only whole edges count,** and only where the match to the road is confident.
  The partly driven first and last edges are left out.
- **The start, the end, and waypoints are left out.**
  The first and last 300 m of a session are dropped (pulling out, looking for parking),
  and 300 m either side of each waypoint (pick-ups, errands).
- **A stop counts unless it cannot be traffic.**
  An edge is left out only if the car stands completely still on it for over 5 minutes, without creeping forward.
  Every other stop counts in full, wherever it happens.
  A signal cycle can last over two minutes, the queue behind a signal reaches back over edges that have no signal,
  and a jam is stop-and-go.
  Leaving those out would remove the slow drives and make the priors too fast.
  A short pick-up that gets through shows up as one very slow drive,
  and the nightly job is built not to be moved by a few of those.
- **A gap in positioning removes an edge only when the route across the gap is in doubt.**
  If the positions before and after a gap leave one plausible path between them, the edges on that path count,
  timed from the positions on either side.
  Gaps happen in tunnels and between tall buildings, which are often slow,
  so dropping every gap would lose slow drives.
  An edge is left out when the gap leaves more than one plausible path, or when the gap lasts over 5 minutes
  (the phone cannot tell whether the car stood still for that long).

### What the phone uploads

Two small tables per session.

**Speed rows** say how much driving happened at what pace.
There is one row for each combination that occurred:

| Field | Meaning |
|---|---|
| Cell | The district the edge is in, or its tile (see "Cells") |
| Road class | The edge's class: motorway, primary, residential, and so on |
| Default speed | The edge's default speed, in whole km/h, as the routing tiles hold it |
| Hour of week | 0–167, in local time |
| Pace bin | How slow the drive was compared with the default speed: 1–1.1 times the default travel time, 1.1–1.25, 1.25–1.5, 1.5–2, 2–3, 3–5, or over 5 |
| Metres | Distance driven in this combination |
| Seconds | Time spent moving over that distance |

Three points about these rows:

- **The hour of week is always reported.**
  Coarser labels, such as "weekday afternoon", are worked out from it on the server.
  That lets us change those labels later without a new app release and without losing old rows.
- **Pace bins are kept separate, not summed into one average.**
  One bad session can drag an average a long way; with bins it only adds a little to the slowest bin.
  The bins also show how much drives vary, not only the typical drive.
  Each bin keeps its seconds, so an exact average can still be computed.
- **"Seconds" excludes time queued at a signal or stop sign,** which goes into the second table.
  Road speed and waiting time at controls are learned separately, as the bus-based priors already do.

**Control rows** say how long signals and stop signs held the car:

| Field | Meaning |
|---|---|
| Cell | As above |
| Control | Traffic signal or stop sign |
| Movement | Straight, right, or left |
| Hour of week | 0–167, in local time |
| Count | Times the car approached such a control |
| Queued seconds | Time spent below walking pace on the approach |

An upload also carries a schema version and the routing release the edges came from,
because road class and default speed are taken from that release's tiles.

An upload carries no user or device identifier, no date, no order between rows, and no start or end point.
Its rows are always sorted, so their order says nothing about the drive.
There is no limit on how much one device may contribute.
The payload is JSON, not a binary layout of our own.

Only ordinary roads are measured: roads and service roads, under their road class.
Motorway ramps, turn channels, and ferries are left out.
These are the same edges costing applies a road class's priors to.

Built: the upload's format, the phone's running totals,
and the checks the ingest endpoint runs (the `valinor-trace-report` crate).
Also built: the measurement on the phone (`crates/routing_flutter`'s `trace` module and
`api/trace_report.rs`, and the app's `navigation/trace_report.dart`).

### How the phone measures

- **One match serves both.** Each fix's match for navigation also asks for the path's edges
  and where along its edge each fix fell. The measurement reads that answer.
  It only matches again after a gap of over 10 s, which navigation's match starts over after.
- **Timing.** The time between two fixes is divided along the path between them
  in proportion to each part's default travel time.
  So the car is taken to keep the same pace relative to each road's default speed.
- **A confident match** is one that matched, or was interpolated between matches,
  within navigation's distance limit of the fix (30 m, or twice the fix's accuracy).
  An edge counts only if every fix along it was confident, the path was unbroken,
  every later match put the last fix on the same edge,
  and every later match whose window covers the edge, until the edge is final, still holds it.
  So an edge the matcher later moves to a parallel road is dropped.
  An edge is final 30 s after the car left it, once the trim is behind it:
  matches reach back further than that (300 s), but waiting them out would cost every drive its last five minutes.
- **Progress on an edge** counts only beyond the furthest point the car has been matched to on it,
  so a position wandering while the car stands adds no distance.
- **Fixes from before the session** (free drive's, still in the match window) help the match
  but aren't measured.
- **Trims** at the start and end are measured in distance driven.
  Across a break the phone takes the straight line, which is never more than was driven.
  An edge only partly inside a trim is dropped whole.
- **Stops along the trip** are the waypoints of the route the trip started with, its ends included.
  No edge any part of which is within 300 m of one, in a straight line, counts:
  at least 300 m driven either side, and more on a winding road.
  This doesn't wait for navigation to say a stop was passed,
  which comes late or not at all for a stop a reroute passes through mid-step.
- **The hour** is the phone's local time when the car entered the edge,
  in the time zone the phone was in at that fix.
- **Cells** are chosen at the end of the session, from counts the phone makes of its own tiles.
  It counts the 0.25° tile and the 1° and 4° tiles over it, and caches the counts per tile
  and routing release in one file per release.
  Each road is counted once, by its forward edge, and placed by its start node.
  A road is named by its first name that isn't a route number, or else its first route number.
  An intersection with a signal or a stop sign counts once, however many levels it is on.
  If a tile the count needs isn't on the phone, nothing in that tile is reported.
- **When the upload is sent.** Once, when the trip arrives or the user ends it, whichever comes first.
  A session that counted nothing sends nothing; a short one is usually all trims.
  It goes to `POST <CARDINAL_TRACE_REPORT_URL>/v1/trace-report`. A build without that URL measures nothing.
  A failed upload is kept and tried again at the next session's end and when the app starts.
  It is dropped after 7 days, when more than 10 are waiting, or when the server refuses it (400, 413).
  Old uploads are dropped in offline mode too.
- **A row past its bounds** (more than 2 hours in one key, say, when daylight saving time's last hour
  repeats) keeps what fits; the drives that would take it past are left out, and the rest uploads.
- **Offline mode** is the only way to stop it. In offline mode a session isn't measured,
  turning offline mode on stops the session's measuring and drops what it measured,
  and waiting uploads aren't retried until it is off again.
- **Only driving navigation sessions** are measured: not walking, cycling, or free drive.

### Cells

A cell is the area a row is reported under. There are two sizes:

- A **tile** is a 0.25° square of the routing tile grid.
- A **district** is one sixteenth of a tile (the tile split 4 × 4).
  Near Seattle a district is about 4.7 km by 6.9 km, which is larger than a neighbourhood.

Rows are reported by district. Nothing finer is reported or stored.

The routing graph stores motorways and arterials in much larger tiles (4° and 1°).
Those are too large to be an area, so the 0.25° grid is used for every road class,
taking the tile that contains the edge's position.

**A district with too little road of a class is reported by tile.**
If a district has one tertiary road, a row for "tertiary, this district" names that road.
The phone knows from its map how much road of each class a district holds.
When a district has under 10 km of a class, or fewer than five distinct named roads of it,
rows for that class are reported under the whole tile.
When the whole tile fails the same test, the rows are not reported at all.
The test depends only on the map, so which size of cell a row uses reveals nothing about the driver.

**Controls have the same test.**
A district with one signal would make "signals, this district" a row about that signal.
When a district has fewer than five signals, its signal rows are reported under the tile,
and likewise for stop signs.
When the tile has fewer than five as well, the rows are not reported.

Built: the cells, and both tests, given what the map holds (`valinor-trace-report`).

## Part 2: the ingest endpoint and storage

The ingest endpoint is a small service that checks uploads and stores their rows.

- **It checks** the schema version and that values are in range
  (hour of week, bins, plausible metres and seconds), and rejects anything else.
- **It records no arrival time** for a row.
  Request logging is switched off for this endpoint, at the proxy as well,
  because logs are where timestamps and network addresses would otherwise be kept.
- **It files rows by week.**
  The week a row arrived in is the only time information stored with it.
  The nightly job needs it so that old data can count for less.

Rows are stored as Parquet files in Tigris, one set per week and schema version. There is no database.
The rows are small and only ever added, and the nightly job reads them whole,
with the tools the bus pipeline already uses.

Everything that is stored:

- For a cell, road class, default speed, hour of week, and pace bin: metres and seconds.
- For a cell, control, movement, and hour of week: a count and queued seconds.
- With each row: the week it arrived in, and the routing release of its upload.

Each Parquet file must hold the rows of many uploads, sorted.
A file of one upload's rows would keep which rows came from one drive,
and the time the file was written would say when that drive ended.

Built: the checks, the tables' columns, reading and writing their Parquet files,
and the files' names (`valinor-trace-report`, with its `arrow` feature).
Also built: the endpoint, `trace_ingest`, a Cardinal service of its own (it isn't part of Valinor).
It keeps uploads on local disk and writes them out once a day, at a fixed time,
in files that each hold the rows of at least 20 uploads (a first guess) of one routing release.
Files are written only at fixed times, so a file's time of writing says nothing about a drive.
When a week ends, it writes the week's leftovers, however few.
It stores nothing about a request but the week.
Each stored row also keeps the routing release of its upload, so a file may mix releases.
Its README describes the rest.

## Part 3: the nightly job

Once a night, a batch job reads every stored row inside a retention window and computes the priors.
Older weeks count for less.
The computation is deterministic: the same stored files always give the same priors file.

The job estimates a small set of numbers for each cell and road class, described next.
It does not keep a separate speed for each of the 168 hours, because that would need drives at every hour.

### The numbers the job estimates

For each cell and road class, the job estimates four numbers:

- A **level**: how slow this class of road is here when traffic is light, compared with its default speed.
  1.0 means it runs at the default speed; 1.1 means it takes 10% longer.
  Every drive, at any hour, tells us something about the level.
- Three **depths**: how much worse it gets when traffic is heavy,
  one each for weekday mornings, weekday afternoons, and weekends.
  A depth of 0.6 means the worst hour of that period takes 60% longer than light traffic.

For each region and group of road classes, the job estimates one more thing:

- A **weekly curve**: a value from 0 to 1 for each hour of the week,
  saying how congested that hour is compared with the worst hour of its period.
  The curve is shared by the whole region, so all the region's drives go into it.

Together these give the expected travel time for any hour `t`:

```
travel time = default travel time × level × (1 + depth for t's period × curve at t)
```

An example, with a level of 1.10 and a weekday-afternoon depth of 0.6:

| Hour (weekday) | Curve | Travel time over default |
|---|---|---|
| 03:00 | 0.0 | 1.10 × 1.00 = 1.10 |
| 15:00 | 0.5 | 1.10 × 1.30 = 1.43 |
| 17:00 | 1.0 | 1.10 × 1.60 = 1.76 |

This is how one drive informs many hours.
A slow drive at 17:00 raises the afternoon depth, and the curve carries that to 15:00, 16:00, and 18:00.

One limit: a drive at the peak cannot tell a road that is always slow (a high level)
from a road with a bad peak (a high depth).
Telling them apart takes a drive outside the peak as well.

Waiting time at signals and stop signs is handled the same way.
For each cell, control, and movement, the job estimates a multiplier on the standard delay table,
with the same three periods.

### Borrowing from larger areas

A district with a few kilometres of driving cannot support four numbers on its own.
So every number starts from the value of something larger, its **parent**,
and moves toward what was observed as driving accumulates:

```
value = (kilometres observed × observed value + k × parent's value) / (kilometres observed + k)
```

`k` is a number of kilometres.
It says how much driving it takes before a cell's own data counts as much as its parent.
With `k` at 30 km, a tile with 10 km of driving takes a quarter of its value from its own data
and three quarters from its parent.

The parents:

| What | Parent, then child |
|---|---|
| Area | region, then tile, then district |
| Road class | class group (motorway, arterial, local), then class |
| Time | the level (all week), then a period's depth, then a single hour |

Details:

- **Driving is counted in kilometres,** because there are no sessions or devices to count.
  For a depth, an hour's kilometres count in proportion to the curve at that hour,
  so driving in light traffic says little about a peak.
- **A single hour gets its own value only with a great deal of driving.**
- **A district does not wait for its tile.**
  Districts differ from their tile enough that a few kilometres already help.
- **Depths are shared within a class group, not between groups.**
  Arterial and motorway depths do not move together.
- **The groups are motorway (motorways alone), arterial (trunk, primary, secondary, and tertiary roads), and local (the rest).**
  Motorways are apart because a bus cannot stop on one:
  bus times there need no stop or dwell correction, and behave differently from those on every road a bus can stop on.
  Most trunk roads have stops, signals, and crossings like a primary road, so trunk is an arterial class.
  Trunk roads built as expressways have none, and take the arterial curve all the same: the road class alone does not tell them apart.
- **`k` is estimated from the data, not fixed by this design.**
  The right value depends on how noisy one session is.
  The job estimates it by holding data out, and estimates it again as the data changes.

### Where the first values come from

At the start there is no user driving, so the region's values are the current bus-based priors.
Bus data then stays in the job as one more source.
It gets its own corrections for what makes buses differ from cars (stops, bus lanes) and a lower weight,
and matters less as user driving arrives.

### What is built

Built: the job (`valinor-trace-priors`). Its README has the details and every constant, all first guesses.
It is a computation only: it reads the stored files from a local copy of the bucket and writes to a local directory.
Copying files between those directories and Tigris is a separate step.

- It reads 52 weeks of rows. A week's rows count half as much every 12 weeks.
- It takes an hour's typical pace from the pace bins, not an average:
  drives up to twice the hour's median count in full, slower ones less,
  and drives over five times the median not at all.
  The fit of a cell's numbers treats its hours the same way,
  because in a sparse cell one hour often holds one drive.
- The parents are as above, with one addition for classes:
  a class's parent moves by half of how the area's other classes of its group differ from theirs.
  The trial measured about that much.
- It estimates `k` for tiles and for districts every night, by learning from weeks of one parity
  and scoring on the other. A week keeps a session's rows together, and rows have no session.
- Bus-based priors (a file of polygon regions, or a grid) are the parent of a region, counting as 300 km of driving.
  Classes a polygon keeps at their default speed are not taken from it.
- Signals and stop signs: a tile's queued time per approach over that of all driving,
  for the same control, movement, and period, as a multiplier on the standard table.
  It is shrunk toward the region's, and the region's toward 1, with 20 approaches as `k`.
- The file covers a region and class group when bus priors cover it or users drove 50 km of it there.
  It holds a tile's or a district's numbers only where they change some hour's travel time by 2% or more.
- The check holds out one day of this week and one of last week, a different day each week.
  A day runs from 04:00 to 04:00 local time, so only a drive under way at 04:00 is split.
  A file that fails the check is written under another name, and never replaces a published one.

Not built: bus data as a source alongside user driving, with its own corrections. The bus priors are a parent only.

## Part 4: the priors file

The nightly job writes one small file.
It holds:

- For each tile and road class: the level and the three depths.
  The same for a district that has enough driving to differ from its tile.
- For each region and class group: the weekly curve.
- For each tile, control, and movement: the delay multipliers.
- A schema version and the date the job ran.

The file names no edges, so it works with any build of the routing tiles.
It is the only way priors reach the routing server.
Nothing is written into the routing tiles, for the bus-based priors as well,
which are published as a file of this kind wherever a city's buses report positions.

**Format.**
The routing server already loads a file like this:
the regional speed profile (`valinor-server --speed-profile`, described in [routing.md](routing.md)).
It describes a region as a polygon, with a speed ratio for each road class and hour.
The priors file is the same JSON format, version 4, which adds a grid:

- Each tile, and each district that differs from its tile, holds a level and three depths for a road class.
- Each curve region holds a weekly curve for each group of road classes,
  and a level and depths for each class, which its cells without their own take.
  For now a curve region is a 4° square of the routing tile grid.
- Each tile holds delay multipliers for each control and movement.
- The file names the date the job ran.

A file may hold polygon regions, a grid, or both.
Where the grid has a curve for a road's curve region and class group, the grid's values apply, and no polygon region does.
Elsewhere polygon regions apply as before, and outside them the default speeds.
One exception: a motorway in a built-up place (road density 6 or more), in a curve region with an arterial curve and no motorway curve,
takes the worst of the four arterial classes' values there, which a polygon region's motorway row takes over from by its weight.
The job's check before publishing leaves these stand-in values out, since a held-out row has no road density:
it scores a motorway row on the file's own numbers for motorways.
The `valinor_sif::speed_profile` module documentation has the rule in full ("Motorways without values").
Motorway ramps never take the grid, and speeds stored on an edge in the tiles always win.

Between hours, a time factor is interpolated so that each hour's mean time is the hour's own,
as the bus-based priors are, so a route doesn't see a step on the hour.
A factor is never below 1: we never assume traffic faster than the default speed.
Free flow takes the level.
A route without a time takes the mean of weekday hours from 07:00 to 19:00.

At a signal or stop sign, the delay is the standard table's times the tile's multiplier for the period,
at most 300 seconds, in place of a polygon region's table.
A U-turn counts as a left.

Built: reading, checking, and writing the file, and costing with it (`valinor-sif`'s `speed_profile` module),
and the cells, bins, and rows the phone and the server share (the `valinor-trace-report` crate).
Path search in every direction, recosting, and map matching all use the grid.

There is one format for both uses, and no binary layout of our own.

**No jumps at cell borders.**
Costing blends the values of neighbouring cells by distance from their centres,
so a route does not meet a sudden change of speed at the line between two cells.
The existing profile already fades out at the edge of its polygon in the same spirit.

Built: a road takes the four district centres around it, each with its district's values, else its tile's,
else its curve region's, and blends their travel times at the requested time.
A centre in a curve region the grid doesn't cover takes what applies there without the grid:
a polygon region's values, or the default speed.
So across the edge of the grid's curve regions, speed blends from the grid's into the rest, without a jump.
Control delays blend the same way over tile centres, since multipliers are per tile.

**Publishing.**
The nightly job writes a dated file to Tigris and updates a `latest` pointer to it.
The routing server reloads the file on a schedule.

Built: the pointer is a small file naming the dated file beside it,
`{"format": "valinor_speed_profile_pointer", "version": 1, "file": "2026-11-29.json"}`
(`valinor-sif`'s `SpeedProfilePointer`, which the nightly job writes).
`valinor-server --speed-profile` takes a local path or a URL, of a file or a pointer.

Changed since, by [the schedules design](traffic-priors-from-schedules.md): the server no longer reloads.
It reads the file once as it starts, does not come up if that fails, and a new file is rolled out by restarting it.
It also reads an image of one file per region, which is what the schedules job publishes;
this job still writes one file, which the server still reads.

**A check before publishing.**
Each night the job sets aside a share of the newest rows and does not learn from them.
It scores the new file and the file in service against those rows,
and does not publish a new file that scores worse.

## What a trial with bus data showed

No user data exists yet, so we ran the nightly job's method on bus data,
treating one bus trip as one navigation session
(`valinor-traffic/eval/trace_priors`; arterial road classes only, bus lanes left out).

How to read the numbers:
"error" is the typical gap between predicted and actual travel time across the hours of the week,
on weeks the method had not seen, after removing the part that is only noise in the bus measurements.
Buses are noisier than cars will be, so the session counts below are upper limits.

- **A district is worth reporting from the first session.**
  Using its tile's values, a district has 19% error.
  With its own data the error falls by 1.3 points after one session (0.6 km of the class),
  4 points after five, and 8 after twenty.
  With all the data, a district's own values reach 5% error where its tile's values give 22%.
  About half of that difference is how many signals the district has, which the phone reports separately.
- **A tile needs about twenty sessions.**
  Using the region's values, a tile and class has 13% error.
  Its own data is reliably better from about 20 sessions, or 40–50 km of the class.
  With half the noise, about 10 sessions.
- **Borrowing beats separate hours at every amount of data.**
  A separate value per hour, built from a few sessions, is worse than the region's values alone.
- **Driving only at the peak stops improving.**
  With drives only at 16:00–18:00, the other hours do improve, because the level moves.
  But they stop at about 9.5% error, where drives at random hours reach 6.6%.
- **`k` from bus data:** 30 km for a tile's numbers, 10 km for a district's.
  Being wrong by a factor of three either way costs little.
  The best value falls as data grows, which suggests a few sessions are far noisier than the rest.
  That is a reason to take the typical pace from the pace bins and not an average.
- **Road classes.**
  Depths of neighbouring arterial classes move together (correlation 0.4–0.55).
  Arterial and motorway depths do not (about 0).
  The trial's arterials were primary, secondary, and tertiary roads; trunk roads were left out of it.
- **One curve per region is enough.**
  Making a tile use the region's curve leaves about 3% error in the daytime.
  Seattle's curve fits Minneapolis with no measurable loss; the reverse loses a little, on a quarter of the data.
  Where the morning ends and the afternoon begins does not matter,
  and a fourth period for midday gains 0.2 points.
  The hours from 01:00 to 04:00 fit worst (10–16%), probably because few buses run then.
- **A cell's own value for a single hour added almost nothing.**
  The first version of the job could leave that step out. The phone reports the hour of week either way.

The built job, run on the same bus rows stored as phones would store them
(pace bins in place of exact times, learning from one half of the weeks and scored on the other as above),
gives about the same errors with all the data.
A tile's own values reach 5.6% error, a district's 5.6% where its tile's give 21%.
A tile scored with the region's values has 15% error, not 13%:
the region's values run about 5% slow for the tiles scored.
Part of that is that the busiest tiles are the slowest, and the region's values follow the kilometres;
why the trial's scored better isn't found.
With default speeds in 10 km/h bins, as first reported, the same errors were up to a point worse.

The trial also showed a limit of priors.
After an area's values are learned, what is left of a road's error has little to do with its neighbours'
(correlation 0 to 0.2).
Priors find an area's general slowness quickly.
They do not find one road's jam; that is the later work on individual roads.

## Not yet decided

On the phone:

- **Long stops.** The 5 minute limit for a stop that cannot be traffic is a guess.
  First guess, built: still means the car moved no more than 5 m in that time.
- **Gaps.** What counts as one plausible path across a gap in positioning,
  and how the time is divided among the edges it spans.
  First guess, built: a gap is over 5 s between fixes.
  Its path is the matched path, and it is the one plausible path when the gap is at most 5 minutes
  and the path is at most 1.2 times the straight line between its ends, plus 50 m.
  A path close to the straight line has no rival of about its length; a corner on a grid does.
  The time is divided by default travel time, as for any two fixes.
- **Queuing.** "Below walking pace on the approach" needs a distance and a speed.
  Where the line is drawn decides what counts as moving time.
  First guess, built: below 1.4 m/s, within 150 m before the control, along the path.
  The queued seconds, and the metres crept meanwhile, are taken out of the edges they were on.
  An edge left with under a metre has no speed row.
  Each second is queued for one control at most.
  An approach counts with its edge, and only when the 150 m before it were driven without a break.
  The movement is costing's, from the node's headings. U-turns are not reported.
- **Bins.** The pace bins above are a first guess.
  The default speed was first binned in 10 km/h steps.
  It is now exact: costing applies a prior to an edge's own default speed,
  and a bin left the nightly job guessing the default travel time by up to 12%.
  A default speed is a map attribute, the same for everyone who drives the road.
- **Holidays.** In the bus data a public holiday looked like a weekday with lighter peaks.
  The phone could mark them or ignore them.

In the nightly job:

- **Region for the shared curve.** A metro area, a state, or a fixed coarse grid.
  The curve carried over between two cities, so coarse is probably fine.
  Built as a first guess: the 4° tiles of the routing grid's level 0.
  A region's curve borrows from the bus priors' curve, or the curve of all driving, hour by hour.
- **Level from peak-only driving.** Whether kilometres outside the peak should count for more toward the level,
  or whether the limit above is acceptable.
- **Night hours.** Whether they need their own handling or a lower weight.
- **Retention.** How long rows are kept, how fast old weeks lose weight, and whether seasons need more than that.
  Built as a first guess: the job reads 52 weeks, and a week counts half as much every 12 weeks.
  Seasons get nothing more yet.
- **Routing releases.** Rows from an older routing release use that release's classes and default speeds.
  When to stop accepting them.
  For now the job accepts every release and counts the rows of each in the file.
- **Queued time and delay.** The phone reports time below walking pace, which is less than the delay a control costs.
  For now the job's multipliers are relative to the average queue of all driving,
  so the standard table keeps its scale and users' driving only moves it up or down from place to place.
  Calibrating queued time against delay would let users' driving set the table's scale too.

In operation:

- **Running the job.** Who runs it, and with what credentials.
- **Consent.** The privacy policy's wording for what is stored.
