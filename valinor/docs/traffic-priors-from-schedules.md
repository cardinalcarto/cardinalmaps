# Traffic priors from transit schedules (proposal)

Status: proposal. Stage 1 (the survey) is built and has run on the planet's feeds.
Stages 2 to 4 are built and have run on the two cities with bus positions and on the planet's feeds;
see "What the two cities showed" and "What the planet run showed".
Stage 5 is built in the job: it writes the per-region files and the image, and checks them.
The script that publishes an image is built (`cardinal-publish schedule-priors`, in `publish/`); no image has been published.
The routing server reads an image as it starts, and the Kubernetes example can give it one (`k8s/README.md`, "Traffic priors");
no deployment serves one yet. The nightly job does not read or write an image yet.

## Summary

A **traffic prior** is the speed we expect on a kind of road, in an area, at a time of week,
when the only thing we know about a particular road is its class.
[Traffic priors from driving traces](traffic-priors-from-traces.md) describes the priors file,
how costing uses it, and how users' driving will refine it.
That design starts each region from bus-based priors, which so far exist only where
we collected months of bus positions (GTFS-realtime): two cities.

This proposal gets the starting priors from transit **schedules** (static GTFS) instead.
A schedule already says how much longer a bus takes at 17:00 than at 03:00,
and we hold schedules for the whole planet (2,146 feeds in the 2026-12-05 transit build).
So one batch job can give every region with a usable schedule its time-of-day priors, with no collection period.

The deliverable is that batch job:

- **In:** a planet's static feeds, and the planet's routing tiles.
- **Out:** priors files in the existing format (sidecars), one per region, packed in one squashfs image,
  and a report on every feed.

The existing bus pipeline (`valinor-traffic`) was built as a proof of concept, for studies.
This job is built to run in production, on every feed, unattended.

## What the evidence says

We compared King County Metro's schedule with what its buses did:
2.03 million timed stretches on 53 weekdays (2026-09-09 to 2026-11-20), measured from vehicle positions.
A **stretch** is the road between two consecutive timepoints of a trip.
A **timepoint** is a stop where the schedule gives a real time;
times at the stops between timepoints are interpolated.

- **The schedule varies with the hour.**
  257 of 270 shapes have run times that change across the day.
  The typical shape's slowest trip takes 1.38 times as long as its fastest.
- **Across the network, the schedule is right.**
  Measured time over scheduled time is between 0.96 and 1.02 in every hour of the day.
- **Per stretch, it is roughly right.**
  For a stretch and hour, the median measured time is within 10% of the schedule 58% of the time,
  and between 0.8 and 1.25 times the schedule 87% of the time.
- **Stretches are long.**
  The median stretch is 2.4 km, 5 stops, and 6.5 scheduled minutes.
  Half of all route length is in stretches over 4 km. A schedule holds nothing finer.
- **Class priors keep most of the value.**
  Predicting a stretch's measured time at an hour, the median error is
  20.6% with no time of day, 12.1% with one hourly curve for all stretches,
  and 8.4% with the stretch's own schedule.
  For the afternoon slowdown alone the last two are 12.0% and 10.3%.

So the job produces priors by area and road class, and nothing per road.
A value per road would be an average over a couple of kilometres, and would add little to the prior.

Limits of this evidence:

- It is one agency, which sets its run times from its own vehicle data. Many agencies do not.
- Buses running early wait at timepoints, which pulls measured times toward the schedule.
- The schedule compared is the 2026-11-23 publication, a little newer than the positions.
- It compares schedules with buses, not with cars.

## Scope

In scope:

- Time-of-day priors by area and road class, for every region where a schedule supports them.
- A batch job that runs on a planet's feeds and writes a priors file for each region that has evidence.
- A report that says, for each feed, what it contributed or why it contributed nothing.

Out of scope, on purpose:

- **Speeds for individual roads.** The evidence above says a schedule cannot give them.
- **Anything written into routing tiles.** The priors file is the only way priors reach the server.
- **How slow a road is in light traffic** (the "level" below). A schedule includes stops and dwell,
  so it cannot say how a car's free-flow speed compares with the default speed. The level is 1 for now.
- **Delays at signals and stop signs.** A schedule cannot separate them. The standard delay table applies.
- **Vehicle positions.** They stay a way to check this job, not an input to it.
- **Live traffic.**

## How the parts connect

```
transit build's feeds     routing tiles
        |                      |
        +----------+-----------+
                   |
           schedule-priors job
           1 survey each feed
           2 match shapes to roads
           3 time each stretch by hour of week
           4 fit priors by area and class
           5 write and check the files
                   |
        +----------+-----------+
        |                      |
   priors image           feed report
   (a file per region)
        |
        +--> routing server, at start, until users' driving covers a region
        +--> nightly trace-priors job (--seed), as each region's starting values
```

The job runs with each build of the routing tiles, on the feeds of the transit build that goes with it.
For now a person starts it; it is not yet a step of the build.
The files name no edges, so they also work with a later build of the tiles.

## The job

The job is a new crate, `valinor-schedule-priors`: a library and a command-line tool, with no service and no storage.
It reads a directory of feeds and a tile set, and writes to a local directory.
Copying the image to Tigris is a separate step.

Rules for the whole job:

- **Deterministic.** The same feeds and tiles give the same files.
- **A feed cannot fail the run.** Each feed's stages write a result file saying what happened.
  A feed that cannot be read, matched, or trusted is reported and left out.
- **Each stage keeps its output per feed,** keyed by the feed's hash and the tiles' build.
  A rerun does only the feeds that changed.
- **Every number below is a first guess,** kept as a named constant in one place.

### Stage 1: survey each feed

The survey reads a feed and decides, for each agency in it, whether its schedule can say anything about traffic.
It writes a profile of the feed, as `valinor-traffic profile-feed` does for vehicle positions.

The verdict is per **agency**, not per feed.
A national feed holds hundreds of agencies with different habits,
and one that sets run times by hour should not be lost because its neighbours do not.

For each feed the survey records:

- Its bus routes (route types 3, 11, and 700–800). Rail, ferries, and the rest are ignored.
- Its time zone, and the dates its calendars cover.
- Whether it has shapes, and whether stops can be placed along them.
- **How each agency marks timepoints** (next section), and how long its stretches are.
- **Whether each agency's run times vary** (below).

A feed with the same bytes as one already read is skipped, so its evidence is not counted twice.

**Does a pattern vary?**
A pattern is one stretch of one sequence of stops.
The survey compares its time at the peak with its time in light traffic:

- **Peak** is weekdays 07:00–09:00 and 16:00–18:00.
- **Light traffic** is the pattern's own fastest hours outside the peak, weekends included.
  Hours are taken fastest first until they hold a quarter of the pattern's off-peak service,
  and the light time is the median over the trips in them.
  Most systems do not run at night, so a fixed set of night hours would leave them untested.
- **An hour is ranked by its neighbours' times, not its own:**
  the nearest hours with service before and after it, each at most 3 hours away.
  Choosing the fastest-looking hours by their own times picks whichever hours rounding made fast,
  and then almost any schedule seems to vary. Ranked by neighbours, shuffled schedules do not.
- **A pattern can be tested** when it runs at the peak and at least 3 off-peak hours can be ranked.
- **A pattern varies** when its peak time is at least 5% above its light time.

**An agency passes** when it has bus trips with shapes,
and the patterns that vary carry at least 20% of the scheduled trip-kilometres of its testable patterns.

- **Weighted by trip-kilometres,** so a few infrequent routes with one run time all day
  do not outvote the trunk lines.
- **20% is low on purpose.** Rounding alone makes a few percent of a schedule's patterns seem to vary.
  The bar only needs to sit above that.
  Letting some noise through costs little, because noise averages out over a road class.

An agency whose run times are the same all day **contributes nothing**.
A flat schedule is missing information, not evidence that traffic is light.
Such an agency must not pull its area's priors toward zero.

Inside an agency that passes, every stretch counts, flat ones included.
Agencies put a route's extra peak time on some stretches and not others,
and across an area that evens out: this is why the network-wide comparison above is so close.

### Finding timepoints

Agencies mark timepoints in three ways. The survey takes the first that applies:

1. **The `timepoint` column.** Stops the column marks as exact are timepoints.
2. **Blank times.** Stops with a time are timepoints; the rest have none.
3. **Every stop has a time and nothing is marked.** The survey looks for interpolation:
   a run of stops whose times follow one constant pace along the route, to the second, is one stretch.
   Every other timed stop is taken as a timepoint.

No agency fails for its timepoints.
Taking an interpolated stop for a timepoint does no harm to a ratio:
the piece of road cut out keeps its stretch's time-of-day ratio exactly, because interpolation is proportional.
It only counts one stretch as several. Finding the runs avoids that where it can.

Short stretches are then merged until each is at least 4 scheduled minutes and 1 km.
A time rounded to the minute is off by up to 30 seconds at each end,
which is a quarter of a 4 minute stretch at worst, and averages out over trips.

`shape_dist_traveled` is in whatever unit the agency chose, and regional feeds mix units.
The survey infers the unit for each trip, and measures a stretch along the stops instead
where the two disagree badly.

### What the survey found

On the 2,146 feeds of the 2026-12-05 transit build, 1,950 of which have bus service.
A run takes about a minute and 5 GB of memory.
These counts are from the survey before the last two rules (slow runs left out, hours in the stop's zone).
With them 1,051 agencies pass, with 57% of bus trips and 39% of trip-kilometres.

- **Coverage.** 1,050 of 6,345 agencies pass, in 577 feeds.
  They hold 57% of bus trips and 40% of scheduled trip-kilometres.
  160 of the 4° regions have at least 50 patterns from passing agencies, of 338 with any bus service.
- **The 20% bar sits above noise.**
  With each pattern's times shuffled among its hours, 118 agencies pass, with 0.7% of trip-kilometres.
  At a 10% bar the shuffled schedules would pass a fifth of trip-kilometres.
  Agencies that pass but look like noise (very small, or passing when shuffled too)
  are under 2% of passing trip-kilometres.
- **Many passes are narrow.** 239 passing agencies have 20–30% of their trip-kilometres varying,
  and carry 12% of the passing total. Madrid's interurban buses and Prague are among them.
- **Intercity coaches pass too** (about 2.6% of passing trip-kilometres).
  Their run times may vary for reasons other than city traffic. Most of their road is motorway.

- **Stretches everywhere look like King County Metro's.**
  After merging, the median stretch is 2.0 km and 6 minutes over all feeds,
  and 2.4 km, 6 stops, and 8 minutes in feeds whose schedules vary.
- **Most schedules are flat.**
  In half of the agencies tested, under 6% of trip-kilometres vary.
  2,175 agencies fail for being flat, and 2,115 for having no shapes.
  Without the shapes requirement 1,374 agencies would pass, with 71% of trips.
  Schedules are a start for transit-rich places, not a baseline for the planet.
- **The 5% bar separates schedules that vary from rounding.**
  With times shuffled, 5% of testable trip-kilometres vary, against 34% as scheduled.
- **Daytime-only routes are mostly flat.**
  Patterns with no weekday night service vary 12% of the time; those with it, 31%.
  This is why the verdict is weighted by trip-kilometres.
- **A quarter of service has no night to compare with:**
  23% of trip-kilometres are on patterns with no weekday service from 21:00 to 05:00.
- **Timepoints.** Of 6,345 agencies, 1,077 use the column and 222 blank times; the rest mark nothing.
  Coarse time grids are common and are not interpolation:
  Germany's largest agencies schedule on the half minute, Budapest on 5 second steps.
  Ignoring the runs found would add 1.7% to the planet's patterns, but triple those of Bogotá and New Jersey.
- **The dwell cap rarely binds:** on 1.6% of stretches.
- **Where nothing passes.** Feeds exist but none passes for São Paulo, Delhi, Mumbai, Cairo, Istanbul,
  Buenos Aires, Jakarta, Bangkok, and Seoul, among others.
  There is no feed at all for most of China, or for Lagos, Manila, Moscow, and Tehran.
- **Feeds with the same bytes under two names:** 11.

### Stage 2: match shapes to roads

Each bus shape is matched to the routing graph with `valinor-meili`, as `valinor-traffic match-shapes` does.
That code moves into a library this job and the old pipeline both use.

The match gives each stretch its edges, and from them:

- its default travel time,
- how that time divides among road classes, and among districts and tiles
  (the cells of the traces design: a 0.25° tile, and a district of one sixteenth of a tile).

A stretch is left out when its part of the shape did not match cleanly.
The rest of its shape still counts.
On King County Metro 361 of 412 shapes matched clean, and none failed; 95.8% of scheduled trip-kilometres were placed on roads.
On Metro Transit (Minneapolis) 337 of 487 matched clean, and none failed; 89.2% were placed.

Some of a stretch's road can hold no prior: ramps, turn channels, and roads no car may use.
A bus running freely on a busway beside a jam says nothing about the jam.
That time is recorded apart, by reason, and credits no cell. Bus-only roads are 4–5% of default time in both cities.

A stretch is placed once for each shape its trips use, so from here on a **pattern** is a stretch on one shape.

Trips without a shape are left out in the first version, and counted in the report.
Later, a shape can be guessed by map matching the trip's stops.
Routing from stop to stop is not a substitute: it finds the car's best way, not the bus's.

### Stage 3: time each stretch by hour of week

A **pattern** is one stretch of one shape: the same road, the same stops.
For each pattern and hour of the week, the job takes the scheduled time of every trip that runs it.

- **The hour** is the local hour the trip leaves the stretch's first timepoint.
  Stop times are in the agency's time zone. Where the first timepoint's stop gives a zone of its own, the hour is converted to it.
  (Long-distance coach feeds often declare UTC for the agency and give real zones only on stops.)
- **A run slower than 3 km/h is left out,** and counted in the report.
  Slower than a walk over a kilometre or more is a broken stop time or a layover, not traffic.
  Some feeds jump a whole day between two stops.
- **A trip counts once for each date it runs** in the feed's calendars, exceptions included.
  So a trip that runs on school days only counts for less than one that runs all year.
- **Trips given by frequency** are expanded to the trips they stand for.
- **The pattern's time for the hour** is the median over those trips.
- **Dwell is taken out:** 15 seconds for each stop between the stretch's two timepoints, the same at every hour.
  A stretch's time runs from leaving its first timepoint to reaching its last, so dwell at the ends is not in it.
  Where a trip is scheduled to wait at a timepoint inside a merged stretch, the wait is left out
  and counts as that stop's dwell, so the stop loses the wait or 15 seconds, whichever is longer, and never both.
  Real dwell is probably longer; 15 seconds is a low guess, and better than none.
  Taking a fixed time out of every hour makes the busy hours stand further from the quiet ones,
  so depths come out larger than from raw schedule times.
  On a typical King County Metro stretch (390 s, 4 stops between its timepoints) a slowdown of 1.38 becomes about 1.45.
  The dwell taken out is at most half the pattern's fastest scheduled time,
  so a stretch of many close stops keeps some time to compare.

The result is one small table per feed: pattern, hour of week, scheduled seconds with and without dwell,
and how many trips.

### Stage 4: fit the priors

The file's model is the traces design's:

```
travel time = default travel time × level × (1 + depth for t's period × curve at t)
```

A **depth** says how much worse a class of road gets in a period (weekday morning, weekday afternoon, weekend).
The **curve** says, for each hour of the week, how congested it is compared with the worst hour of its period.
There is one curve per region (a 4° square) and class group:

- **Motorway:** motorways only.
- **Arterial:** trunk, primary, secondary, and tertiary roads.
- **Local:** unclassified, residential, and service roads.

Motorways are apart because a bus cannot stop on one.
Its time there has no stops or dwell in it, and is nearer a car's than on any road a bus can stop on.
Most trunk roads have stops, signals, and crossings like a primary road, so trunk is an arterial class.
Trunk roads built as expressways have none, and are arterials all the same: the road class alone does not tell them apart.
(The traces design first put trunk with motorways. It changes with this work,
and the file format goes to version 4 so that older files are refused, not misread.)

A schedule gives each pattern's time by hour, in bus seconds.
Even with 15 seconds a stop taken out, bus seconds include slowing for stops, the rest of the dwell,
and waiting at timepoints, so they are not comparable with default travel times.
What is comparable is the **shape over the week**: how a pattern's time at one hour relates to its time at another.
So each pattern gets a number of its own that the file never holds:

```
pattern's time at t = pattern's baseline × (1 + depth × curve at t)
```

The **baseline** is the pattern's time where the curve is 0: its time with no traffic at all.
It absorbs everything about the bus.

The fit has two passes:

1. **Curves and baselines.**
   For each region and class group, the curve is fitted from patterns that run most of the day,
   each hour's time taken against the pattern's own light-traffic time, found as the survey finds it.
   The same patterns give a first depth for the group.

   A light time is not yet a baseline. It comes from a pattern's fastest off-peak hours,
   and those are rarely free of traffic: on the planet the curve at those hours is 0.72 for the median pattern.
   So a pattern's baseline is its light time divided by (1 + depth × curve) over the hours the light time came from,
   with the first depth. This is one step of correction and not a settled answer:
   the depths the second pass fits come out larger than the first depth it used.

   A pattern that runs only at the peak has no light-traffic time of its own.
   Its baseline is the one that makes its peak times agree with the region's curve and depth.
   So a peak-only route still says how its hours compare with each other, and is not dropped.
   (The proof of concept dropped such routes at first, which hid the afternoon motorway peak.)
2. **Depths.**
   Each pattern's times, divided by its baseline, become observations of `1 + depth × curve`.
   They are credited to cells and road classes in proportion to the default travel time the stretch spends in each.
   This is the phone's rule in the traces design: the same pace relative to each road's default speed.
   The fit then borrows as the nightly job does: region, then tile, then district; class group, then class.
   The amount of evidence is counted in **pattern-kilometres**:
   a pattern's length once, however many trips run it and however many shapes it is placed on,
   spread evenly over the hours it runs.
   A timetable is a plan. Forty trips an hour on one pattern are one planned time written forty times, not forty measurements.
   (Measured positions would be different: there every trip is its own measurement, and trip-kilometres would be right.)
   The borrowing constants keep the nightly job's values, 30 km for a tile and 10 km for a district, read in this unit.
   One does not: a region's curve borrows from the run's curve with a constant of 1.5 pattern-kilometres an hour,
   where the nightly job uses 50 km of driving. At 50, every region's curve came out as the planet's.

The borrowing, its robust weights, and the format's checks come from `valinor-trace-priors` and `valinor-sif`,
used as libraries. This job adds the first pass and the reading of schedules.

Details:

- **A stretch that mixes motorway and other roads is left out,**
  unless 90% of its default travel time is on one side, counting only roads that can hold a prior.
  A bus stops on one side and cannot on the other, and their depths do not move together.
- **Hours with almost no service** (most nights) take a curve value of 0.
  A region's curve is never fitted from fewer than 30 patterns.
- **A depth is at most 3.0** (four times the light-traffic time). A larger one is set to 3.0, not left out:
  traffic gets that bad in many places, and a very deep value still says the road is badly congested.
- **A region with too little evidence stays out of the file.**
  The file covers a region and class group with at least 50 patterns from agencies that passed.
  For this minimum, and the 30 a curve needs, a stretch counts once however many shapes it is placed on.
- **The level is 1** everywhere, so light traffic runs at the default speed.
  The position-based work found default speeds too fast on arterials, so this is known to be optimistic.
  Users' driving measures the level directly, and will correct it.
- **Motorways are fitted and shipped** like any other class group.

### Stage 5: write and check the files

The job writes **one priors file for each 4° region** that has evidence,
in the existing format (`valinor_speed_profile` version 4, a grid),
with the date and the feed set it came from as its source.
A file holds no polygon regions and no delay multipliers.
A region no schedule covers gets no file, and stays at default speeds.

**The first version's files hold region values only:** each region's curves, and its depths for each road class.
Tiles and districts are still fitted and reported, but not written.
Their depths barely agree with ones measured from bus positions,
and a file without them predicts measured bus times as well.

The files are split by region so that, later, a premium user can download historical traffic
for a local area and use it offline. The 4° region is the unit the curves already use.

**A region's file is enough on its own.**
Costing blends the values of the four district centres around a road,
and near a region's edge some of those centres are in the next region.
So each file also carries the districts and tiles of its neighbours that touch its edge,
a rim one district wide, with the neighbour's curve for them.
With region values only, the rim is the neighbouring regions' values and curves.
A server holding every file and a phone holding one give a road the same speed.

**The files are packed in one squashfs image,** with a small manifest listing the regions,
the format version, the date, and the feed set and tile build they came from.
The image holds `manifest.json` and one file per region, `regions/<region>.json`,
named by the region's number in the priors format (Valhalla's level 0 tile).
The manifest also says how wide the rim is, and a reader refuses a width other than its own.
The code that splits a grid into region files and puts them back together is in `valinor-sif`,
beside the format, for the server and the nightly job to share.
It refuses a grid with delay multipliers: those are blended between tile centres,
and would need a rim a tile wide, which is not designed.

The job also writes the feed report: each feed's survey, what share of its trips and stretches counted,
and each region's evidence.

Before the image is offered for publishing, the job checks:

- Every file reads and passes every check the routing server applies on load,
  and the files together are the fit, value for value.
- Each file is enough on its own: at points across its region, closest together near the edges,
  the file alone gives every road class the same speed as all the files together, to the bit.
- Against the previous image: regions gained and lost, and the largest changes in depth, are listed.
  A region whose depth moved by more than 0.3 is flagged for a person to read.
- Held-out patterns: one pattern in ten is kept out of the fit, and the files must predict
  their week's shape better than files with no time of day.
  Patterns are chosen by where they run, not by feed, so a timetable that two feeds both hold is kept out of both.

An image that fails is written under another name (`priors.refused.sqfs`, not `priors.sqfs`),
and so is its unpacked tree (`image.refused/`, not `image/`).
It never replaces a published one, as in the nightly job: the publishing script takes only a run that passed.
A flagged change in depth does not fail the image. It is for a person to read before publishing.

The command is `valinor-schedule-priors image`. It runs stages 2 to 4 first, keeping their stored results.

## How the files are used and rolled out

- **Until users' driving covers a region,** the routing server serves this job's files.
- **Once the nightly job runs,** this job's image is its `--seed`: each region starts from it,
  counting as 300 km of driving, and users' driving moves the region away from it.
  The nightly job's image is then the one the server serves.

**Both jobs publish the same thing:** a dated squashfs image of per-region files in Tigris,
and a `latest` pointer to it, written by a repo script a person runs.
For this job the script is `cardinal-publish schedule-priors` (see `publish/README.md`):
it uploads an image only from a run whose checks passed, as `schedule-priors/DATE/priors.sqfs`,
and asks a person before publishing one with a flagged change in depth or one not compared with the latest.
A second step, `schedule-priors-latest`, moves the pointer (`schedule-priors/latest.json`), forward or back.

**A new image is rolled out by restarting the routing server.**
When the server starts, it downloads the image `latest` names, checks it, and only then serves.
There is no reload while running.
A restart in Kubernetes is clean and cheap, and it removes the reload timer, the swap of a file under
requests in flight, and the ways those could break.
If the download or a check fails at start, the server does not come up,
and the rolling restart stops with the old servers still serving the old image.

This changes what [the traces design](traffic-priors-from-traces.md) describes:

- The priors file becomes a file per region inside an image. The nightly job still writes one JSON file.
- `valinor-server --speed-profile` takes an image (a local path, or a URL of an image or a pointer),
  and `--speed-profile-reload-secs` goes away. (Built. The server still reads one JSON file too,
  which is what the nightly job writes until the next two are built.)
- The nightly job writes per-region files with the same rim, and its image. (Not built.)
- The seed reader in the nightly job reads an image. (Not built.)

**What the server does, as built.**
It reads the packed image in memory, so it mounts nothing and writes no file.
Every file gets every check a priors file gets, and the files must fit together into one grid:
each file must be exactly what splitting that grid gives its region, rim included.
A fetch has timeouts, a size limit, and no retries.
A pod that fails to start is started again by Kubernetes, which is the retry.

**What this costs.** Every start of a routing pod now needs the bucket, not only a rollout of new priors.
A pod that starts while the bucket cannot be reached does not come up.
During a rolling restart the old pods cover for it. After a node restart nothing does, and routing is down until the bucket answers.
A pod that starts for another reason also loads whatever the pointer names at that moment,
so two pods can serve different images until the next restart.

Costing itself does not change: it sees the same grid, assembled from the regions' files.

## Checking it against buses and cars

The job's own check only says that schedules agree with each other.
Whether schedule priors describe roads is checked outside the job, before the first file is published:

1. **Against measured bus times, in two cities.**
   King County Metro and Metro Transit (Minneapolis) both have months of positions on disk.
   Run the job on each feed alone, and compare its depths and curves with the ones
   the position-based pipeline gives, on the existing holdout yardstick (`valinor-traffic/eval/bus`).
   The stretch comparison in "What the evidence says" is repeated for Minneapolis.
2. **Dwell.** The job takes a fixed 15 seconds a stop out of every hour, which raises depth.
   That is right if dwell is a smaller share of a bus's time at the peak than at night,
   and wrong if boarding grows faster than congestion does.
   The position-based priors have measured dwell removed. Comparing depths with them, in both cities,
   says which it is and how far off 15 seconds is. The constant changes only if both cities agree.
3. **Motorways.** Buses in bus or carpool lanes do not see the jam beside them.
   The Seattle freeway loop archive says how far schedule depths are from car speeds there.
4. **A provider's traffic, as a sanity check only.** Never tuned to.

More agencies can be checked the same way wherever positions are archived publicly.

### What the two cities showed

Stages 2 to 4 ran on King County Metro and Metro Transit, each alone and both together.
These are the numbers after the code was reviewed and its faults fixed.
The position-based priors were refitted with trunk among the arterials, so both sides group roads the same way.
Everything here compares schedules with measured buses. It says nothing new about cars.

There are two yardsticks, and they do not always agree:

- **Depths beside depths.** The schedule file's region depths beside the ones fitted from positions.
  Both are fitted numbers.
- **Predicting measured times.** Each road segment's time in held-out weeks is predicted from its own time
  in light hours in the other weeks, times a file's factor for the hour.
  The error is the log of predicted over measured. This is the more direct test.

**Curves.** The schedule's arterial curve and the position curve correlate at 0.93 (King County Metro) and 0.87 (Metro Transit).
The peaks fall at the same hours. The schedule's curve is higher at midday, by about 0.3 between 10:00 and 12:00 on weekdays.

**Depths beside depths.** Afternoon depths for the region:

| | From positions | From schedules | From schedules, evidence in trip-kilometres |
| --- | --- | --- | --- |
| King County Metro, primary | 0.45 | 0.31 | 0.45 |
| King County Metro, secondary | 0.34 | 0.30 | 0.42 |
| King County Metro, tertiary | 0.23 | 0.29 | 0.39 |
| Metro Transit, primary | 0.41 | 0.23 | 0.36 |
| Metro Transit, secondary | 0.30 | 0.19 | 0.25 |
| Metro Transit, tertiary | 0.21 | 0.15 | 0.21 |

The schedule's depths are below position's, most of all in Minneapolis, and nearly the same for every class.
With evidence in trip-kilometres they are nearer position's on primary roads and in Minneapolis.
(Trunk roads have too little position data in Minneapolis to compare.)

**Predicting measured times,** on arterials:

| | Median error | Median error, weekday 15–18 | Bias, weekday 15–18 |
| --- | --- | --- | --- |
| **King County Metro** | | | |
| No time of day | 0.142 | 0.184 | −0.171 |
| Schedule file | 0.138 | 0.166 | +0.019 |
| Schedule file, evidence in trip-kilometres | 0.145 | 0.187 | +0.077 |
| Position priors | 0.137 | 0.169 | +0.049 |
| **Metro Transit** | | | |
| No time of day | 0.169 | 0.209 | −0.131 |
| Schedule file | 0.158 | 0.179 | −0.030 |
| Schedule file, evidence in trip-kilometres | 0.158 | 0.178 | −0.001 |
| Position priors | 0.158 | 0.181 | +0.020 |

The schedule file predicts measured bus times as well as priors from months of positions, in both cities.
In Seattle, evidence in trip-kilometres overshoots the afternoon and does no better than no time of day.
In Minneapolis the two ways of counting predict equally well.

The two yardsticks pull apart: depths below position's, and predictions as good as position's.
The position priors themselves run high in the afternoon on this test (+0.05 and +0.02),
so their depths may be somewhat high. This is not settled.

**Other findings.**

- **Tiles and districts say little.** Their depths correlate with position's at 0.2 to 0.4.
  A schedule says how bad a region's arterials get by hour. It does not say which neighbourhoods are worse.
- **Local roads.** King County Metro alone has 29 local patterns that run all day, one short of the 30 a curve needs,
  so its file holds no local values. Metro Transit's local curve does not agree with position's (0.13),
  and the position curve for local roads is itself noisy.
- **Neither city gets a motorway curve.** Only 13 and 11 patterns are at least 90% motorway.
  Most motorway running is in mixed stretches (94 and 118 patterns), which are left out.
  Where King County Metro's schedules do run on motorways, their weekday peaks (1.24 and 1.35 times the light time)
  are close to the motorway work's (1.22 and 1.32). Metro Transit's are flat.
- **No depth came near the limit of 3.0.** The largest in either file is 0.47.

**Dwell.** By depths, 30 seconds a stop is nearest position's in most classes.
By prediction, King County Metro does best with none (0.154 at the afternoon peak, against 0.166 with 15 seconds)
and Metro Transit with 30, by a hair (0.177 against 0.179).
The cities do not agree, so the constant stays.

**Flat routes.** By depths, giving flat patterns no weight lands nearer position's
(Metro Transit's primary roads in the afternoon 0.34, against 0.23 with them counted and 0.41 from positions).
By prediction, counting them is better in both cities (0.166 against 0.184, and 0.179 against 0.184):
without them the file overshoots the afternoon. They stay counted.

### What the planet run showed

Stages 1 to 4 ran on all 2,146 feeds of the 2026-12-05 transit build.
The first run showed four faults in the job, listed further down.
These are the numbers from the last run, with those fixed and the rules as decided.

- **The run.** No feed failed and nothing crashed. The whole job takes about 25 minutes, 19 of them matching.
  It holds at most 17 GB of memory of its own, beside the memory-mapped tiles.
- **The survey.** 1,051 of 6,345 agencies pass, in 577 feeds, with 57% of bus trips and 39% of trip-kilometres.
- **Matching.** 85.9% of passing trip-kilometres are placed on roads. 32 feeds place under half (2.4% of trip-kilometres);
  several have every shape flagged, which has not been looked into. Milan's feed places nothing: its shapes are broken at the source.
- **Coverage.** 146 regions get arterial values, 106 local values, and 2 motorway values (Taiwan and the Canary Islands).
  On the first run, 29 regions would have reached a motorway curve if mixed stretches counted toward one.
- **Depths.** The median region's afternoon arterial depth is about 0.23, and the largest anywhere is 0.91.
  Bogotá, New England, Miami, Santiago, and Atlanta are highest.
- **The job's own check.** On 110,000 held-out patterns the file's error is 0.125, against 0.163 for no time of day.
- **Size.** The planet's file is 1.6 MB.

**The two cities.** The planet file predicting measured bus times on arterials, as in "What the two cities showed":

| | Median error | Median error, weekday 15–18 | Bias, weekday 15–18 |
| --- | --- | --- | --- |
| **King County Metro** | | | |
| No time of day | 0.142 | 0.184 | −0.171 |
| Planet file | 0.144 | 0.172 | +0.040 |
| Position priors | 0.137 | 0.169 | +0.049 |
| **Metro Transit** | | | |
| No time of day | 0.169 | 0.209 | −0.131 |
| Planet file | 0.156 | 0.177 | +0.004 |
| Position priors | 0.158 | 0.181 | +0.020 |

In Minneapolis the planet file does as well as priors from months of positions.
In Seattle it is better than no time of day at the afternoon peak and no better over the whole week:
it runs high at midday (+0.06) and on weekends (+0.06).
Seattle's region is not only Seattle. King County Metro gives 26% of its arterial patterns, and Vancouver's TransLink 27%.
Region depths in the planet file, for primary roads in the afternoon, are 0.45 in Seattle's region (0.45 from positions)
and 0.30 in Minneapolis's (0.41 from positions).

**Four faults the first run showed,** and what was done:

- **Broken stop times.** Two Romanian feeds, 0.1% of the weight, gave 81% of the held-out error, which was 0.35.
  Runs slower than 3 km/h are now left out.
- **Hours in the wrong zone.** Coach feeds that declare UTC for the agency had their peaks at the wrong hours.
  Hours are now converted to the stop's zone.
- **Every region's curve was the planet's curve.** A region's curve is pulled toward the run's curve by a constant,
  and 50 was sized for kilometres of real driving. Evidence in pattern-kilometres is about 16 an hour, so the pull won everywhere.
  With the constant at 0.5, 1.5, 5, 15, and 50 the held-out error was 0.1341, 0.1346, 0.1354, 0.1363, and 0.1375.
  It is now 1.5. The regions that then differ most look like real habit: Adelaide's evening falls away early,
  and Luxembourg and northern Taiwan have sharp commuter peaks with a deep midday trough.
- **A pattern's light time is not its free-flow time.** The fit took a pattern's light-traffic time as its baseline,
  the time at a curve value of 0. But the hours a light time comes from have a curve value of 0.72 for the median pattern
  (0.44 in Seattle, 0.68 in Minneapolis), so the baseline already held congestion and depths came out low.
  The light time is now divided by (1 + depth × that curve value), once.
  With the constant still at 50, this took the held-out error from 0.1375 to 0.1285. With both changes it is 0.1254.

**What the two changes to the fit cost in Seattle.**
Both improve the job's own check, and Minneapolis's score on measured bus times improves a little
(afternoon median error 0.180 to 0.177, bias −0.042 to +0.004).
Seattle's gets worse with each, the baseline correction more than the curve constant.
Its afternoon median error on arterials:

| Baseline | Curve constant | Median error, weekday 15–18 | Bias, weekday 15–18 |
| --- | --- | --- | --- |
| Light time | 50 | 0.150 | −0.041 |
| Light time | 1.5 | 0.155 | −0.026 |
| Corrected | 50 | 0.166 | +0.020 |
| Corrected | 1.5 (as decided) | 0.172 | +0.040 |

This is one city, on bus times and not car times, and its position priors score 0.169 with a bias of +0.049 on the same test.
The constants were not tuned to it.

**What is still wrong.**

- **Norway's depths are zero.** Entur's patterns each cover a median of 5 hours a week, against 85 in Seattle.
  Each is flat within its few hours, so none shows any congestion, and no rule that works pattern by pattern can find it.
  A depth of zero means default speeds, as if the region had no schedule at all.
- **Tiles and districts help the job's own check, and not measured bus times.**
  With them the held-out error was 0.1340, against 0.1375 for region values alone (before the two changes to the fit).
  In the two cities a file with them predicts measured bus times no better.
  They may hold something real that two cities cannot show.

## Decided

- **The level is 1** for now.
- **Trunk roads are arterials.** The motorway group is motorways alone, because a bus cannot stop there.
- **Motorway depths ship.** The motorway check above is a measure of how good they are, not a gate.
- **Regions no schedule covers stay at default speeds.** No country or planet-wide fallback.
- **One file per 4° region, in a squashfs image,** for this job and the nightly job alike.
- **Rollout is a restart of the routing server,** which downloads the latest image as it starts.
  In the Kubernetes example the command is `k8s/release.sh priors DATE`.
- **Feeds without shapes are left out of the first version.**
  The later answer is map matching the stops, not routing between them.
- **Overlapping feeds count double.** An agency in its own feed and in a national one is counted twice.
  It should be rare enough not to move a region's values much.
  Only a feed with the same bytes as another is skipped.
- **No agency fails for its timepoints.** Where nothing is marked, every timed stop counts.
- **Light traffic is a pattern's own fastest off-peak hours,** not a fixed set of night hours.
- **The verdict is per agency, weighted by trip-kilometres, with the bar at 20%.**
- **Evidence in the fit is counted in pattern-kilometres,** not trip-kilometres: a schedule repeats one plan, it does not measure each trip.
  The survey's verdict stays weighted by trip-kilometres.
- **The first version's file holds region values only.** Tiles and districts are fitted and reported, not written.
- **A light time is corrected before it is a baseline,** for the congestion of the hours it came from.
- **A region's curve borrows with a constant of 1.5,** in pattern-kilometres an hour.
- **Flat routes inside a passing agency count,** and **dwell stays at 15 seconds a stop.**
  Both were checked on the two cities, and neither check was clean; see "What the two cities showed".
- **Holidays and school terms are not handled.** Trips are weighted by the dates they run, and nothing more.
- **The job runs with each build of the routing tiles,** started by a person for now.

## Not yet decided

- **Whether to repeat the baseline correction until it settles.** It is applied once.
  The depths fitted after it are a median 1.36 times the depth it used, so repeating it would raise depths further.
  Seattle already runs slightly high with one step, and Minneapolis is level, so it has been left at one.
- **Feeds that write local times under the wrong agency zone.** Converting to the stop's zone is right by the specification
  and fixes the coach feeds that declare UTC. It moves a few feeds the wrong way:
  one college shuttle feed declares New York for stops in Oregon. They are small, and are not handled.
- **Trunk roads built as expressways.** They have no stops or signals,
  but the road class cannot tell them from other trunk roads, so they are arterials and take the arterial curve.
  Telling them apart needs more than the class.
- **Motorways.** They ship when fitted, but only two regions reach the 30 patterns a curve needs,
  and their depths are small. Whether mixed stretches should count toward a motorway curve is open.
- **Fragmented feeds.** Where an agency's stop sequences change hour by hour, as Norway's do,
  patterns could be keyed by their end timepoints instead of every stop between. Not tried.
- **The rim.** One district wide is what costing's blend needs today.
  If the blend changes, the rim changes with it. The manifest says how wide it is.
- **The edge of a region with no file.** A region no schedule covers gets no file.
  A server holding every file still fades a neighbour's values in over the last half district
  (about 3 km) inside such a region. A phone holding only the files of the regions it downloaded
  would see that only if it also takes the neighbours' files. Which files a downloaded area needs is part of offline use, below.
- **How the server opens the image:** mounted beside the routing image, or read directly.
- **Offline use on the phone.** Which regions a downloaded area needs, and how the app gets them.
  Not part of this job; the split by region is what makes it possible.

## Order of work

1. **The survey, on the planet's feeds.** Built; see "What the survey found".
2. **Stages 2 to 4 on the two cities with positions,** and the checks above. Built; see "What the two cities showed".
3. **Per-region files and the image:** writing them here (built), reading them in the server at start,
   and the same in the nightly job (not built). The reload machinery is removed.
4. **The planet run.** Stages 1 to 4 have run; see "What the planet run showed".
   The image's checks and the first published image wait on step 3.
5. **The image as the nightly job's seed.**
