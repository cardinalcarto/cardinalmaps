# Live traffic runbook

This is for an operator debugging live traffic without having built it:
what runs where, what healthy logs look like, and what to check when routes have no traffic,
closures are missing or wrong, or a process won't start.
How the router uses traffic (who gets it, fading, closures, shortcuts) is in
[routing.md](routing.md#live-traffic); this page doesn't repeat it except where a symptom
depends on it.

Log lines below are quoted from the code.
Where a line has values, they are shown as the code prints them,
and lines captured from real runs are marked as such.

## The pipeline

Three processes, each with one job:

| Process | Where it runs | Reads | Writes |
|---|---|---|---|
| `valinor-live-traffic-fetch` | One instance for the whole deployment (see `deploy/live-traffic-fetch/`). Never two: that doubles the requests to every provider. | The providers' APIs (WSDOT, ODOT), with credentials from the environment | `manifest.json` and one JSON document per feed, to a bucket or a directory (`--output-dir`) |
| `valinor-live-traffic-conflate` | Beside each router, on the same host or volume | The fetcher's documents (an http(s) URL prefix or a directory, `--source`), and the router's graph tiles (`--tiles`) | The traffic extract (`--traffic-extract`, a `traffic.tar` updated in place), a lock file beside it (`traffic.tar.lock`), and static match caches (`--cache-dir`) |
| `valinor-server` | Beside its conflator | The graph tiles, and the same traffic extract (`--traffic-extract`), read-only | Nothing for traffic |

The conflator and the router share the extract file: the router maps it read-only and sees
every write at once, without a restart.
The conflator never truncates or replaces the file while it runs;
it only makes one (`--create-extract`) when none exists.

### Timings that matter

| What | Value | Where it is set |
|---|---|---|
| Fetch intervals | WSDOT `flow` 90 s, `travel-times` 120 s, `alerts` 60 s; ODOT `detectors` 120 s, `incidents` 60 s | Each provider module in `valinor-live-traffic` |
| Fetch retries | Exponential backoff from 15 s to 5 minutes; a 403 or 429 waits 5 minutes at once | `valinor-live-traffic-fetch` |
| Conflator cycle | Every 30 s (`--interval-secs`) | Conflator flag |
| Conflator's manifest poll | Every 5 minutes; each document at most once per its `interval_s` | `valinor-live-traffic-conflate`'s `source` module |
| Readings document expiry | The longer of 5 minutes and twice the feed's interval (5 minutes for every current feed), from the document's `fetched_at` | `Staleness::document_max_age_s` |
| Events (closures) document expiry | The longer of 30 minutes and twice the feed's interval (30 minutes for every current feed), from `fetched_at`, so closures hold through a stalled feed | `Staleness::closure_document_max_age_s` |
| Reading expiry | A station reading older than 15 minutes (its own `observed_at`) writes unknown | `Staleness::reading_max_age_s` |
| Closure in force | From the event's start to its end, checked every cycle | The event's own times |
| Router's maximum age | A traffic tile stamped longer ago than this is ignored (off unless set) | `--traffic-max-age-secs`, or `mjolnir.valinor_traffic_max_age_secs` |
| Fade | Live speeds fade out over the hour after now along a route; a route leaving an hour or more from now uses none | The router (`routing.md`) |
| Closure window | Closures apply to requests whose time is within 24 hours of now | `LIVE_CLOSURE_WINDOW` in `valinor-sif` |
| Router's stamp check | Every 30 s, with a summary every 10 minutes (only with a maximum age) | `valinor-server`'s `traffic_watch` module |

The conflator's settings can be overridden with a JSON file (`--settings`, any subset of the
fields of the `settings` module), and the level fractions with flags.

### What the stamps mean

Each traffic tile's header has a `last_update` stamp.
Each cycle, the conflator stamps with the cycle's time exactly the tiles it writes:
those holding a record written in the cycle (a speed or a closure, on an edge or a shortcut),
and those with a record set back to unknown in the cycle.
A tile that has just lost its last record is stamped once more, then left alone.
Every other tile keeps its stamp, which is 0 in a newly made extract.
Resetting the extract at start sets records to unknown and every stamp to 0,
so that nothing reads as fresh from the run before.

So a router with a maximum age sees:

- the newest stamp moving every 30 s while the conflator has something to write;
- the newest stamp ageing, and then "stale", if the conflator stops,
  **or if it has nothing to write** (every document expired, or no manifest).
  Both mean the same to routes: there is no live traffic.
- tiles with stamp 0: tiles the conflator never wrote, which hold nothing.
  They are not counted as past the maximum age.

## Reading the logs

Every process logs to standard error, filtered by `RUST_LOG`
(the conflator and the fetcher log at `info` by default; the server logs only errors unless
`RUST_LOG=info` is set, so set it).
Under systemd, read a unit's log with `journalctl -u <unit> -f`
(or `journalctl --user -u <unit>` for a user unit); in a container, with its runtime's
`logs` command (`podman logs -f <container>`, `kubectl logs -f <pod>`, `fly logs -a <app>`).
To find one process's lines among others, filter by target:
`valinor_live_traffic_fetch`, `valinor_live_traffic_conflate`, and `valinor_server`
(the stamp check's lines are `valinor_server::traffic_watch`).

### The fetcher

One line per refresh. Captured from a real run:

```text
INFO valinor_live_traffic_fetch::run: refreshed provider="wsdot" feed="flow" fetched_at=1796797943 bytes_in=419097 bytes_out=376495 readings=1482 corridors=0 events=0 dropped=0 dropped_reasons=- skipped=0 skipped_reasons=- inputs_reused=0 download_ms=309 parse_ms=6 upload_ms=23
```

A failed refresh is a warning, `refresh failed; the last document stays in place`,
with `stage` (`request`, `download`, `parse`, `serialize`, `upload`, or `panic`: a bug,
whose message is the panic logged just before), `http_status`,
`refused` (true for a 403 or 429), `failures` (in a row), and `retry_in_s`.
`records dropped` (a warning) means a provider sent records this build doesn't understand.

Once a minute, a `status` line. Captured from a real run:

```text
INFO valinor_live_traffic_fetch::run: status feeds=5 never_refreshed=0 failing=0 oldest_age_s=117 oldest=wsdot/travel-times longest_interval_s=121 outcomes=success:3 cpu_s=0.03 cpu_total_s=0.87 peak_rss_kib=24184
```

- `feeds`: how many feeds the enabled providers have (5 with both).
- `never_refreshed`: feeds with no successful refresh since start. Above 0 after a few
  minutes means a provider has never answered.
- `failing`: feeds whose last refresh failed.
- `oldest_age_s` and `oldest`: the age of the oldest published document, and which it is.
  Healthy is at most about the slowest feed's interval (120 s);
  past 300 s the conflator has stopped using that feed.
- `longest_interval_s`: the longest time between two publishes of one feed.
- `outcomes`: refreshes since the last status line, by outcome (`success`, or the stage that
  failed).
- `cpu_s`, `cpu_total_s`, and `peak_rss_kib`: CPU since the last line and in all,
  and peak memory.

### The conflator

At start, each slow phase logs when it starts, at least every 30 s while it runs (how far
along, and for how long), and when it ends.
Captured from a run on a planet's tiles (one development machine):

```text
INFO valinor_live_traffic_conflate::progress: surveying the tiles: started, 209958 tiles
INFO valinor_live_traffic_conflate::progress: surveying the tiles: 144207 of 209958 tiles (68.7%) after 30.0 s
INFO valinor_live_traffic_conflate::progress: surveying the tiles: done, 209958 tiles in 39.1 s
INFO valinor_live_traffic_conflate: 209958 road tiles, 1160087622 directed edges
INFO valinor_live_traffic_conflate::progress: checking the traffic extract <path> against the tiles: started, 209958 tiles
INFO valinor_live_traffic_conflate::progress: checking the traffic extract <path> against the tiles: done, 209958 tiles in 0.2 s
INFO valinor_live_traffic_conflate::progress: resetting the traffic extract <path> to unknown: started, 209958 tiles
INFO valinor_live_traffic_conflate::progress: resetting the traffic extract <path> to unknown: 137737 of 209958 tiles (65.6%) after 30.0 s, 730623952 records
INFO valinor_live_traffic_conflate::progress: resetting the traffic extract <path> to unknown: done, 209958 tiles in 48.5 s, 1160087622 records
INFO valinor_live_traffic_conflate: reset <path> to unknown
```

With `--create-extract` and no extract yet, `making the traffic extract <path>` runs between
the survey and the check, followed by `made <path>`.

The first cycle then makes the static match of each readings feed
([how stations are placed](#how-stations-are-placed)), or reads it from the cache:

```text
static match of wsdot/flow: found in the cache in 0.4 s (key 0123456789ab)
static match of wsdot/flow: not found in the cache in 0.0 s (key 0123456789ab)
static match of wsdot/flow: finding the shortcuts over governed edges: started, 4583 edges
static match of wsdot/flow: finding the shortcuts over governed edges: done, 4583 edges in 0.0 s, 756 shortcuts
static match of wsdot/flow: expanding shortcuts into their edges: started, 756 shortcuts
static match of wsdot/flow: expanding shortcuts into their edges: done, 756 shortcuts in 0.0 s, 0 not expanded
static match of wsdot/flow: cached in 0.3 s
```

(These show the format; the numbers are illustrative.)
Building and placing the lines takes about half a second for WSDOT's feed on a planet's
tiles, and logs nothing of its own.

Then every cycle logs one line per feed, and one for the cycle.
The formats, from `log_cycle` in the conflator's `main.rs`:

```text
<provider>/<feed>: used=<bool> stations level=<n> speed=<n> silent=<n> stale=<n> missing=<n>; edges by kind {..}; <km> km with a speed (<km> km because neighbors agree); <n> simplified[; static match <s> s[ (from the cache)]][; not used: <why>]
<provider>/<feed>: used=<bool> closures in force=<n> placed=<n> skipped=<n>[; not used: <why>]
  closure <event id>[ (off-ramp)| (on-ramp)] on <road> <direction> skipped: <reason>
cycle at <unix time>: <n> edges written (<n> closed; <n> shortcuts with a speed, <n> shortcuts closed for an edge under them), <n> cleared, <n> tiles stamped, <s> s
```

`<why>` is one of `nothing is known about this provider's roads`, `no document fetched yet`
(with `, and the last request failed`), or `expired: fetched <n> s ago, expiry <n> s`.
In the readings line, `stale` counts stations whose reading is older than 15 minutes,
`silent` stations with no value, and `missing` stations absent from the document.

When no document at all is usable, the cycle line is a warning instead:

```text
WARN valinor_live_traffic_conflate: cycle at <unix time>: no usable documents (none of <n> feeds is usable; see their lines above), so no live traffic was written; <n> edges cleared, <n> tiles stamped, <s> s
WARN valinor_live_traffic_conflate: cycle at <unix time>: no usable documents (no manifest yet, or one that lists no documents), so no live traffic was written; <n> edges cleared, <n> tiles stamped, <s> s
```

This is a conflator with nothing it may write, not an idle one.
It stamps only the tiles it clears, so its router goes stale once the maximum age passes.

Other warnings: `no manifest yet: failed to ...`, `keeping the last manifest: failed to ...`,
`keeping the last <provider>/<feed> until it expires: failed to ...`,
`skipping <provider>/<feed>: nothing is known about this provider's roads`
(logged every cycle for a readings feed whose provider has no `RoadKnowledge`),
`static match of <provider>/<feed> failed: the feed is unused until its stations change: failed to ...`,
and `skipping a closure of event <id>: failed to ...`.

A tile that can't be read (it is corrupt, or its storage failed; a tile missing from the set
is a dead end, not an error) costs only what needs it. A readings feed whose static match
fails is unused, and its feed line says `not used: its static match failed to ...`, until its
stations change: the match isn't tried again with the same stations, which would fail the same
way. A closure that needs such a tile is skipped (`a tile could not be read`). The other feeds
are written as usual. Only an extract that can't be written fails a cycle, and that ends the
process with an error; run it under a supervisor that restarts it. A restart runs the start
phases again, and the static match comes from the cache if `--cache-dir` is set.

### The router

At start:

```text
INFO valinor_server: live traffic from <path> (ignoring tiles updated more than 300 s ago)
INFO valinor_server: opened 209958 tiles of build 37754 from <tiles>
INFO valinor_server: listening on <addr> with <n> workers
```

Without an extract it says `no live traffic`; without a maximum age, `(however old its tiles
are)`, and nothing more about traffic is ever logged.

With a maximum age, the stamp check logs only changes.
The first check after start says which state the extract is in.
Captured from a run on a planet:

```text
INFO valinor_server::traffic_watch: live traffic at start: fresh: newest tile stamp 194 s old (max age 300 s); 525 of 209958 tiles stamped, 0 of them past the max age
```

or, for an extract the conflator hasn't written yet (a new one, or one it has just reset as it
starts) or that is stale:

```text
INFO valinor_server::traffic_watch: live traffic at start: no stamps yet: none of <n> tiles has been stamped, so routes get no live traffic until the conflator writes its first records
INFO valinor_server::traffic_watch: live traffic at start: stale: newest tile stamp <n> s old, past the <n> s max age (<n> of <n> tiles stamped), so routes get no live traffic until the conflator writes the extract again
```

Then, once each time it happens:

```text
WARN valinor_server::traffic_watch: live traffic went stale: the newest tile stamp is 331 s old, past the 300 s max age, so routes get no live traffic; has the conflator stopped, or are all of its documents stale?
INFO valinor_server::traffic_watch: live traffic is fresh again: newest tile stamp 5 s old (max age 300 s)
INFO valinor_server::traffic_watch: live traffic is fresh (the conflator's first stamps): newest tile stamp 5 s old (max age 300 s)
INFO valinor_server::traffic_watch: live traffic has no stamps: none of <n> tiles has a stamp now, as after the conflator resets the extract when it starts, so routes get no live traffic until it writes records again
```

`has no stamps` is what a conflator restart looks like: the reset zeroes the stamps,
and its first cycle about a minute later stamps the tiles it writes.

A router and conflator started together are briefly not fresh, so neither that nor a restart
is warned about. But if live traffic still isn't fresh 5 minutes after the router started,
or after the conflator reset the extract, it warns once:

```text
WARN valinor_server::traffic_watch: live traffic isn't fresh 300 s after the router started: stale: newest tile stamp <n> s old, past the <n> s max age (<n> of <n> tiles stamped), so routes get no live traffic until the conflator writes the extract again; is the conflator running, and writing this extract?
WARN valinor_server::traffic_watch: live traffic isn't fresh 300 s after the conflator reset the extract: no stamps yet: none of <n> tiles has been stamped, so routes get no live traffic until the conflator writes its first records; is the conflator running, and writing this extract?
```

And every 10 minutes a heartbeat:

```text
INFO valinor_server::traffic_watch: live traffic: fresh: newest tile stamp 12 s old (max age 300 s); 412 of 209958 tiles stamped, 3 of them past the max age; oldest stamp 12 s old; checked in 0.4 ms
```

A few stamped tiles past the maximum age while the newest is fresh are normal:
tiles that lost their last record are stamped once more and then left.
They hold nothing, so ignoring them changes nothing.

## Symptoms

### No traffic on routes

| Cause | Check | Fix |
|---|---|---|
| The client doesn't ask for it | Only `"costing": "auto_traffic"` reads live traffic; `auto`, `bicycle`, `pedestrian`, and others never do, with or without an extract. The app asks for it for every driving route from the hosted router, for every user (never from the device's router: offline mode on, or a build with `CARDINAL_ROUTING_URL` empty): check that the request it sends says `auto_traffic` | Send `auto_traffic` |
| The router has no extract | Start-up says `no live traffic`, or `the config's mjolnir.traffic_extract (<path>) doesn't exist: no live traffic`. Such a router takes `auto_traffic` as `auto`: no implied departure, and a request without `date_time` gets the plain `auto` route | Start it with `--traffic-extract` |
| The request's time is an hour or more from now | Speeds fade out over the hour after now; closures still apply within 24 hours | None: that is the rule |
| The extract is stale | The router logged `live traffic went stale` or `live traffic isn't fresh`, or the heartbeat says `stale` | See the next rows: the conflator stopped, or has nothing to write |
| The conflator stopped | Its unit or container isn't running, or its last line is an error | Restart it; read the error first |
| The conflator hasn't finished starting | The router says `no stamps yet` or `has no stamps`; the conflator's last lines are its `surveying`, `resetting`, or `static match of ...` progress lines | Wait: on a planet it takes about a minute (see [On a planet](#on-a-planet)). Keep `--cache-dir` on a persistent volume so restarts skip the static match. If the router warns `isn't fresh 300 s after`, the conflator is stuck or dead: read its last lines |
| Every document is stale | The conflator's cycle line is the `no usable documents` warning, and its feed lines say `not used: expired: fetched <n> s ago` | Look at the fetcher: is it running, and does its `status` line show `failing` or a large `oldest_age_s`? Is the conflator's `--source` the fetcher's bucket prefix or directory? |
| The provider refuses the fetcher | The fetcher's `refresh failed` lines say `http_status=403` or `429`, `refused=true` | 403: check the credential (a WSDOT access code, an ODOT subscription key). 429: something else is calling with the same credential, or two fetchers run; keep one |
| A feed's static match failed | Its feed line says `not used: its static match failed to read the graph: ...`, after a `static match of <provider>/<feed> failed` warning | The tiles are corrupt or their storage is failing, and the router reads the same tiles: check the volume and the download. Once they are fixed, restart the conflator: a feed isn't matched again until its stations change |
| The provider has no road knowledge | Feed lines say `not used: nothing is known about this provider's roads`, and `skipping <provider>/<feed>` warnings. In this build WSDOT and ODOT have a `RoadKnowledge`; any other provider's documents are fetched but not conflated | Add the provider's knowledge (see [Adding a provider](#adding-a-provider)) |
| Stations are dropped | The feed line shows few edges for many stations. Run `--match-report` and read the stations' drop reasons: before placement (`no single direction`, `unknown road designation`, `not known to measure general lanes`, `placed at a ramp meter, off its carriageway`, `its name gives another milepost`, `its name places it on another road or carriageway`, `only station of its road and direction`, and so on), and of placement (see [drop reasons](#drop-reasons)). On ODOT's feed most drops are expected: see [ODOT](#odot) | A dropped station is left unknown on purpose: the costly error is a speed on the wrong carriageway. Fix the provider's knowledge or the settings only when a report shows a rule is wrong |
| Readings are old | The feed line's `stale` count is high: stations report readings older than 15 minutes in fresh documents | The provider's stations, not the pipeline. `fetched_at` says the fetcher is alive, not that the data is new |

### How stations are placed

A readings feed's stations are placed once per tile build (the *static match*, cached in
`--cache-dir`), from the graph and the stations' documented fields, never from their readings.
Each road and signed direction a provider's stations name (a *chain*: `005 northbound`) gets
one *line*, and each station is placed on its line. The rules are in the conflator's
`carriageway` and `line_placement` modules; their settings are under `match.lines` and
`match.placement` in `--settings`, and every number below is a default.
The aim throughout is that a speed lands only on the carriageway it was measured on:
where a rule can't tell, the station is dropped and its edges stay unknown.

#### Lines

A line is a run of directed edges along the road in its direction, with the distance along it.
Its *road edges* are those that are a general carriageway of the road in that direction:
they carry one of the road's route numbers, aren't signed for the opposite direction
(`I 5 South` on a northbound line), and are drivable, not a ramp, not a shortcut, and not
HOV-only. From one road edge to the next, a line never takes the edge's own opposing edge and
never turns more than 135°.

A line is built in *pieces*, from station to station, by milepost:
from the edges within 100 m of a station (on either carriageway) to those near a later one,
the cheapest path over road edges (and bridges, below) whose length agrees with the two
stations' mileposts, within 20 % or 1 km. A piece joins its first station to the *latest*
station it can so join, so stations in between have no say in the path: a station with wrong
coordinates can't bend the line. The order of travel, from the mileposts and the provider's
rule for which way they rise, is what picks the right carriageway: only it leads from an
earlier station to a later one without a U-turn.

Consecutive pieces are *stitched* into one where the road leads from one to the next, with a
*seam* where they meet (a milepost equation, or a station with a wrong milepost); a seam breaks
calibration (below). Pieces that can't be stitched stay separate, and the report shows the
gap as `line broken (different pieces)`. Each piece is extended at its ends along the road,
never over a bridge, a fork, or a dead end, by up to 5 km, to reach stations beyond its ends.

#### Bridges

Where a road edge leads to no other road edge (the map drops the route number for a stretch,
or a tunnel or interchange is mapped with other names), a *bridge* is looked for: the shortest
drivable path over other edges (ramps and streets included; never a shortcut, an HOV-only
roadway, or an edge signed for the opposite direction), at most 2 km, to the next road edge.
A bridge is refused if it turns more than 110° (a U-turn onto the other carriageway), or is
longer than 2.5 times the straight line across the gap plus 200 m.
Bridge edges are part of the line, so distance along it stays right, but they never get a speed.
On the December 2026 WSDOT feed, 1.2 km of 2,541 km of line is bridged.

#### No-claim stretches

Some edges of a line take no speed, and a station placed on one is dropped:

- bridge edges (`placed on a bridge edge, not its road`);
- *parallel stretches*, where the road splits into two roadways in its direction that both
  carry its number and rejoin within 5 km, such as a collector-distributor road, or I-90 eastbound
  through the Mount Baker tunnel, which the map has as two side-by-side roadways: nothing in the graph says which of
  the two a station measures (`placed along a parallel stretch`);
- edges that the line of the same road in the opposite direction also uses
  (an undivided junction, a roundabout): a speed there would be both directions' at once
  (`placed on an edge shared with the other direction's line`).

#### Calibration

Each piece is calibrated on its own, from its *anchors*: stations whose coordinates lie within
100 m of the piece (`anchor_radius_m`), placed at their nearest point on it. Two consecutive
anchors *agree* when the line's length between them is within 150 m plus 10 % of what their
mileposts imply (`calibration_tolerance_m`, `calibration_tolerance_fraction`), and the second
is no more than 25 m behind the first (`order_slack_m`).

- An *outlier* is an anchor that disagrees with both its neighbors while they agree with each
  other: one station whose coordinates or milepost are wrong. It stops being an anchor and is
  placed by milepost like any other station (below), or dropped.
- A *step* is where two consecutive anchors still disagree once outliers are set aside:
  the mileposts jump (a milepost equation, or a bad pair of stations). An anchor at either end
  of a piece has no second neighbor to tell an outlier from a step, so it is always a step.
  Calibration breaks at steps and at seams.

What is left are *stretches*: runs of consecutive anchors that agree.
The report lists each piece's stretches, outliers, and breaks.

#### Placement

An anchor is placed at its nearest point on the line. Any other station is placed *by
milepost*: its milepost is interpolated between the anchors before and after it in the same
stretch. Nothing is extrapolated. WSDOT's stations in the SR 99 tunnel are the case this is
for: their coordinates are on the surface streets above it, and their mileposts are right.
A station placed by milepost is refused if:

- its coordinates are more than 300 m from where it was placed (`milepost_max_offset_m`):
  the coordinates and the milepost disagree too much to say which is wrong
  (ODOT's I-84 station at 67th, whose coordinates are on NE Halsey Street, is about 570 m off);
- the provider's own words cast doubt on its milepost (`milepost_doubt`): ODOT's names that
  name a ramp meter in brackets after the station's own code (`Macadam (2DS199) @ NB I-5
  MP299.48 [2R301]`), or that call the station a ramp with the word `Ramp`
  (`Powell Ramp (2DS153) @ NB I-205`). Such a station is placed only as an anchor.

Then, for every placed station: one placed on an edge that takes no claims is dropped; and one
more than 25 m behind the one before it along the line is dropped together with that one
(within 25 m, the two are taken to be at the same place).

The placed stations of a piece then govern it: each from halfway to the station before it to
halfway to the one after it, capped at a reach each way so that long gaps stay unknown, and the
middle of a longer gap too where the two stations agree when speeds are written
(the `extent` module). Two consecutive stations on one piece are always joined, since the line
was built and calibrated from their mileposts; stations on different pieces never are.
An edge claimed by two lines, or twice by one, goes to no one.

#### Drop reasons

`--match-report` gives each dropped station its reason. Those decided before placement are in
[Stations are dropped](#no-traffic-on-routes) and [ODOT](#odot); those of placement are:

| Shown as | Meaning |
|---|---|
| `its road and direction have no line` | No piece could be built: no two of its stations are joined by a path that agrees with their mileposts |
| `no piece of its line covers it` | Its line has pieces, but none reaches it |
| `beyond its piece's end anchors (nothing is extrapolated)` | Not an anchor, and before the first anchor of its piece or after the last |
| `between two calibration stretches` | Not an anchor, and between a step or seam's two sides: the report names the two anchors |
| `coordinates far from where its milepost places it` | Placed by milepost more than 300 m from its coordinates |
| `not an anchor, and its name casts doubt on its milepost` | See `milepost_doubt` above |
| `placed on a bridge edge, not its road`, `placed along a parallel stretch ...`, `placed on an edge shared with the other direction's line` | See [no-claim stretches](#no-claim-stretches) |
| `placed out of order along its line` | More than 25 m behind the station before it, or ahead of the one after it; the report names the other |
| `the only station placed on its piece of line` | It would govern a piece alone, with no neighbor to confirm it |

A dropped station is left unknown on purpose: the costly error is a speed on the wrong
carriageway. Change the provider's knowledge or the settings only when a report shows a rule is
wrong.

#### Station class is trusted

Whether a station measures the general lanes is the provider's word, through its knowledge
(`measures_general_lanes`: ODOT's class `MAINLINE`; every WSDOT station, as WSDOT gives no
class, with its reversible lanes told apart by their road designation): such a station is placed on its line by the rules above wherever
its coordinates are. Coordinates beside a ramp are not a reason to drop a station. Many
stations' coordinates are by a ramp (a cabinet at an interchange, or a provider's rounding),
and placing them by their line and mileposts is what these rules are for. Ramp and connector
stations are told by the provider's own words, not by where they sit: ODOT's ramp-meter
stations and its `DS` designation, WSDOT's reversible lanes.

A station that disagrees with its neighbors in congestion is not dropped by any rule here.
If one is suspected of measuring a ramp, compare its readings with its neighbors' in saved
documents taken during congestion, and fix the provider's knowledge if its class is wrong.

### Closures missing or wrong

| Cause | Check | Fix |
|---|---|---|
| The provider's category isn't a closure | Only WSDOT's `Pass Closure` (closed from start to end) and `Closure` (closed at the start point) close roads; every other category (`Bridge Closed` and `Ramp Closure` included) closes nothing, and no WSDOT alert closes a ramp (nothing structured in an alert names the ramp or says exit or entrance). ODOT's `Seasonal Closure` (impact 5) and `Closure` (impact 4) are mapped the same way, except that ODOT gives impact 4 to ramp closures too: an impact 4 closure closes the highway only in a direction whose every through lane its `travel-lanes` list. Its `off-hwy-lanes` of type `off-ramp` or `on-ramp` are closed ramps instead (see the next rows); one that lists no lane at all closes nothing, and `frontage-road` and `rest-area` lanes, and ramps listed by any other impact, close nothing. Headlines are never read | None: a closure is never inferred from free text |
| A ramp closure closed nothing, or was skipped | Only off-ramps are placed, never with the highway, and only by exit number. The highway's line in the ramp's signed direction at the event's point is found as for a point closure in one direction (next rows: a feed's line where one covers the point, else a line through the point). It is followed each way for 3 km (`closure_exit_search_m`) as long as it is the one way on along the carriageway: the walk stops where the carriageway forks or merges, at a bridge of the line, or where the line goes on along another edge. Past the line's end (a feed's line ends a little past its last station, at a state line, say) the carriageway alone is followed, by the same rule. Every link leaving the walk that the map signs with an exit number (OSM's `motorway_junction` `ref`, on the ramp's first edge) is noted. The exit whose number is within one of the event's milepost, strictly, is closed: its first edge, and the shortcut over it, if any. The letter of an exit is ignored (`9A` and `9B` are 9), and milepost 9.00 matches exit 9 only, while 8.6 matches 8 and 9. The nearest ramp is never taken without a number. Skip reasons: `on-ramp closures aren't placed`; `no milepost to find the exit by`; `no exit near the point is signed with an exit number` (an expressway without numbered exits, or a map without the refs); `no exit near the point is signed with the milepost's number`; `several exits near the point are signed with the milepost's number` (`9A` and `9B`, or exits 301 and 302A for milepost 301.99); `unknown direction` (a ramp without one signed direction); a line reason (next rows), or `lands on a bridge edge of its line` or `lands on a parallel stretch` at the point. `--match-report` writes each ramp as its own closure (`kind` `off_ramp` or `on_ramp`), with `exit` (the closed exit's numbers) and `exits` (every numbered exit seen: its first edge, numbers, and `along_m`, meters along the carriageway from the point, negative before it) | None: closing an open ramp sends drivers on detours, so an exit that can't be named by its number is skipped |
| A ramp closure closed the wrong ramp | The exit closed is the one the map signs with the milepost's number. If the map's `ref` on the exit is wrong, or the provider's milepost is more than a mile from the exit's number, the wrong exit may be closed, or none | Fix the map's exit `ref`; report a provider milepost that disagrees with its own exit numbers |
| A point closure closed less than expected | A `Closure` (and a `Pass Closure` without an end) closes one edge per closed direction: the edge of the direction's line where the event's point falls on it, within 50 m (`closure_search_radius_m`). One edge, from junction to junction, not a stretch. In both directions, the two lines are a feed's lines of the road's two directions where both cover the point; otherwise the nearest line of the road through the point, and the nearest one through it whose course (100 m each way of the point) runs at least 135° from it | None, by design; a stretch needs an end |
| A point closure in one direction closed the wrong carriageway | A closure is placed on a carriageway line, a run of the road's edges in one direction of travel, and closes that line's direction by construction. The line is, in this order: (1) a line of a readings feed of the same provider (WSDOT flow, ODOT detectors), of the same road and direction, within 50 m of the point; (2) where the event has an end with a position, and both ends have mileposts and the provider's rules say which way they rise, a line built between the two points in that order, as between two stations; (3) otherwise, each line of the road through the point, extended 3 km each way along the road, that carries the direction there: its edge at the point signed with the direction in the map (`I 5 South` for southbound), or else its course over 100 m each way of the point within about 73° of the direction's compass heading (`min_direction_cosine`, 0.3). An edge signed for the other direction is never on such a line. The `line` of each closed path in `--match-report` says which: `feed` or `event`. On a feed's line, the record's `milepost_offset_m` is the distance along the line from where the event's milepost falls, by the feed's anchors either side, to the event's point: for checking by hand, since it decides nothing (WSDOT's alert mileposts are often whole numbers). `--edges-near LAT,LON` shows each edge's signing and heading | If the map signs a carriageway wrongly, fix the map. If a feed's station is on the wrong carriageway, fix its line first (see [how stations are placed](#how-stations-are-placed)) |
| The closure was skipped | The conflator logs `closure <id> on <road> <direction> skipped: <reason>` every cycle (`unknown direction`, `one signed direction, and nothing to tell which way it runs`, `no edge of the road near the point`, `no line along the road between start and end`, `line length contradicts the mileposts`, and others). `--match-report` writes every closure with its reason and a `GeoJSON` file | The event lacks what a confident placement needs; nothing is guessed |
| A point closure, or a stretch, was skipped for its line | `no line of the road through the point runs in the signed direction`: no feed's line covers the point, and of the road's lines through it, none is signed for the direction or runs that way (a road crossing its signed axis at the point, say). `several lines of the road through the point run in the signed direction`: two carriageways carry it there, such as a collector-distributor road beside the main carriageway, or a fork. `the other carriageway was not found`: in both directions, no line through the point runs the other way. `lands on a bridge edge of its line, not the road`, `lands on a parallel stretch (two roadways carry the road)`, and `lands on an edge the other direction's line uses too` (in one direction only): the edge to close takes no claims on its line, as for stations (see [no-claim stretches](#no-claim-stretches)); for a stretch, any of its edges. `one signed direction, and nothing to tell which way it runs` is used only for a stretch in one direction, with no feed's line covering both ends, and without mileposts it can use | None: closing the wrong carriageway is worse than closing nothing |
| A stretch closed more or less than expected | A `Pass Closure` with an end closes, in each closed direction, the edges of a line from the start point to the end point (each within 50 m of it): a feed's line covering both in order, else a line built between them. An end within 50 m of the junction on the stretch's outer side is put at that junction, so the edge beyond, however long, stays open. The line's length between the points must agree with the event's own line, if it has one, or else its mileposts, within 400 m or 25% (`gap_length_tolerance_m`, `closure_length_tolerance_fraction`): `line length contradicts the event's line` or `... the mileposts`. Where the event has its own line, every closed edge must lie within 400 m of it (`line strays from the event's line`), and the stretch must be no longer than 4 times the straight line, or the straight line plus 800 m (`closure_max_detour_factor`): `line far longer than the straight line` | None: the stretch is what the event's two points and its mileposts say |
| The closure ended | The event's end time has passed | None |
| The alerts document expired | Closures last 30 minutes past the last successful fetch of their document, then go | Fix the fetcher |
| The request is more than 24 hours from now | Closures apply only to requests within 24 hours of now | None |
| The request ignores closures | `ignore_closures: true` routes through closed edges at the speed without live traffic | Leave it out |
| A location sits on the closed road | Loki doesn't snap a location to a closed edge unless the location sets `search_filter.exclude_closures: false` | Expected |

### The router won't start

| Message | Cause | Fix |
|---|---|---|
| `open <path>: traffic tile <id> has <n> directed edges, but the graph tile has <n>; the traffic extract must be made for these tiles` | The extract was made for another tile build | Make a new extract for these tiles (see [A new tile release](#a-new-tile-release)) |
| `open the tiles` with an I/O error naming the extract | `--traffic-extract` names a file that doesn't exist (yet) | Start the conflator with `--create-extract` first, or fix the path |

The conflator refuses an extract for other tiles too:
`use the traffic extract <path>: it doesn't match the graph tiles (<detail>); make a new one for
these tiles`. And a second conflator on the same extract:
`use the traffic extract <path>: another conflator is writing it (its lock file is held)`.

### A new tile release

An extract belongs to one tile build, and so does a static match.

- Automatic: the static match cache key includes a fingerprint of the tiles, so new tiles
  never read an old cache; the first cycle matches again (and writes a new cache file).
  Old cache files are never deleted.
- By hand:
  1. Stop the conflator and the router (or start new ones beside the old, on new paths).
  2. Remove the old extract (or point `--traffic-extract` at a new path).
     The conflator with `--create-extract` makes a new one only where none exists;
     an old one for other tiles stops it with the mismatch error above.
  3. Start the conflator with the new tiles and `--create-extract`.
     Wait for `made <path>` before starting the router.
  4. Start the router with the new tiles and the new extract.
     A router keeps the file it opened: one left running over a replaced extract
     reads the old file, which nobody writes, and goes stale.
  5. Expect `no stamps yet` from the router until the conflator's first cycle
     (about a minute on a planet).
  6. Delete old `static-match-*.json` files from the cache directory when you like.

### On a planet

Observed on one development machine (32 threads), on a planet's tiles
(209,958 road tiles, 1,160,087,622 directed edges, a 108 GB tile extract):

| Phase | Time |
|---|---|
| Surveying the tiles | 0.4 s with the tiles in the page cache, 24 to 55 s from disk |
| Making the extract (9.5 GB) | 6 to 10 s |
| Checking the extract | 0.2 to 1.7 s |
| Resetting it to unknown | 46 to 52 s |
| First static match of `wsdot/flow` (1,489 stations), no cache | 0.5 s |
| The first cycle after it (4,767 edges written, 6 tiles stamped) | 3.5 s |

Memory: the process's resident set peaked at 18.7 GB, almost all of it the mapped tiles
(file-backed, reclaimable). Give it room: a run in a 16 GB cgroup sat at the limit, evicting
tile pages and reading them again.

(Before tiles read from a tarball stopped checking every record on each read, the same static
match didn't finish in 29 minutes and 8 h 37 min of CPU.)
The router's memory is that of routing. The stamp check reads all 210,000 tile headers, a
page each (45 to 100 ms with the pages in memory, 180 to 385 ms without), at start, every
10 minutes, and every 30 s while the extract isn't fresh (stale, or not stamped yet: beside a
stopped conflator, that is every check until it is back). Between those, while the extract is
fresh, it reads only the tiles the conflator stamps (microseconds).

### Inspecting the extract for one road

The conflator has three modes for checking by hand, none of which writes the extract:

- `--edges-near LAT,LON` lists the edges within 60 m of a point (with `--tiles`), one per line:
  distance, edge ID, position along the edge, heading, class, flags, speed and free-flow speed,
  length, route numbers, and names. Use it to find the edge IDs of a road.
- `--match-report <dir>` (with `--tiles` and `--source`) fetches the documents once, places
  the stations, and writes per readings feed:
  `<provider>-<feed>-match.txt`, a report for reading: per chain its line, governed edges, and
  every dropped station or one placed by milepost, with why; totals and drop reasons; then per
  line its pieces (joins, bridges, parallel stretches, seams) and its calibration (stretches,
  outliers, breaks) with each station's outcome;
  `-match.geojson` (for a GIS: stations with their status and reason, and the governed
  stretches); `-match.json` (the match itself); `-lines.geojson` (the lines, by piece, with
  bridge and no-claim edges marked); and `-lines.json` (each line's pieces and calibration).
  For events feeds it writes `-closures.json` and `-closures.geojson`. It needs no extract.
- `--verify`, beside a normal run (or with `--once`), reads the whole extract back after each
  cycle with a plain reader and compares every record and every tile's stamp with what the
  conflator has written since it started (each edge's last record, unknown if cleared,
  and each tile's last stamp, zero if never stamped):
  `read back ...`, then `the extract holds exactly what was written`,
  or an error with the first differences, by edge or tile. On a planet it reads 1.16 billion
  records each cycle (some 45 s), so use it with `--once` or a scratch extract, not in service.

`--now <unix seconds>` replays saved documents at their own time.
A second conflator can't open an extract one already writes (its lock file),
so run these against a copy, or with `--match-report`, which needs none.

## Adding a provider

The fetcher side (a provider module in `valinor-live-traffic`, a registry entry,
and a credential) is in [the fetcher's README](../../deploy/live-traffic-fetch/README.md#add-a-provider).
The manifest lists every document, so the conflator finds a new provider's feeds by itself.

To conflate them, the conflator needs a `RoadKnowledge` for the provider
(`valinor-live-traffic-conflate`'s `knowledge` module), returned by `knowledge_for` under the
provider's name in documents. It answers these questions, and everything else is common:

- `road`: which route numbers in the map a road designation means
  (or that the designation isn't covered, or names special lanes: those are dropped and
  counted, never guessed);
- `mileposts_rise`: whether mileposts rise in a signed direction on a road
  (`None` where that isn't known for sure: such stations, and closures in one direction,
  are dropped);
- `milepost_unit_m`: the length of a milepost unit;
- `measures_general_lanes`: whether a station's name and class mean general lanes
  (answer true only for those known to be);
- `doubt`: whether the provider's own words for a station (its name, say) contradict its
  position, milepost, road, or direction. It may only drop a station;
- `milepost_doubt` (optional, none by default): whether the provider's own words keep a
  station from being [placed by milepost](#placement). It never stops a station from being
  an anchor.

Check a new provider with `--match-report` before it runs in service.

### ODOT

ODOT's knowledge (the `Odot` type in the `knowledge` module) reads both of its spellings
of a signed route: detector stations' `highway-name` (`I-5`, `OR-217`, `US26`, `R3 I-5`,
and the named `Mt. Hood` and `R2 Beltline Hwy`) and incidents' `route-id` (`I5`, `OR99W`).
ODOT's internal highway numbers aren't in the documents, and aren't needed:
a closure's mileposts are only compared with each other.
Not covered, so dropped as `unknown road designation`: `DS` (ODOT's ramp and connector
stations), highways without a route number (`R2 Delta Hwy`), and suffixed routes
(`US30BY`, `OR126B`). Stations without a direction (`Construction`, which are test stations,
`R2 Staleys`, and `R4 Century`) are dropped as `no single direction` before that.

Whether mileposts rise in a direction is known only for the routes listed with
`ODOT_RISING` in the code (I-5, I-84, I-205, I-405, US 26, US 97, OR 62, OR 217, and OR 569),
because a route runs over several of ODOT's highways and their mileposts don't all run the
same way. A closed stretch in one direction on any other route is skipped with
`one signed direction, and nothing to tell which way it runs`.
Most of ODOT's closures in one direction are at a point and give no end. They are placed on
the detector feed's line of the road and direction where it covers the point, and otherwise
on a line through the point that the map signs for the direction or that runs that way, as
described in [closures missing or wrong](#closures-missing-or-wrong).

ODOT gives its `Closure` impact to ramp closures too, and lists the closed ramp in
`off-hwy-lanes`, as `on-ramp` or `off-ramp` with its direction (`SB`), and no through lane.
Such an incident doesn't close the highway; its document carries the ramp in the event's
`closed_ramps` (`{"kind": "off_ramp", "direction": "southbound"}`). The conflator closes an
off-ramp alone, finding it by the exit number of the incident's milepost (Oregon numbers
exits by milepost), and places no on-ramp. ODOT's point is the interchange's milepost,
which can be nearer another interchange's ramp: the December 2026 closure of I-205's exit 9
southbound (milepost 9.00) sat 14 m from exit 8's ramp and 914 m after exit 9's.
ODOT's type for a ramp can also disagree with its headline (`Exit 301 closed SB` with an
`on-ramp`); the type is what counts. Incidents that list no lane (`the on ramp closed SB`
with empty lane lists) close nothing.

On a match report of the December 2026 feed, 193 of ODOT's 396 stations are placed, all as
anchors.
The usual drops, and why they are expected:

| Drop reason | What it is on ODOT's feed |
|---|---|
| `placed at a ramp meter, off its carriageway` | Stations whose own code in their name is a ramp meter's (`Denney (2R342) to NB OR217`). Their positions are the meters', on the ramps. Nor do they measure the carriageway: on the December 2026 feed, where one of them read under 70 km/h, its mainline neighbors on either side were mostly flowing, and it read a median 32 km/h slower than them; so they are dropped before placement, wherever their milepost would put them. A meter's code in brackets after a data station's own (`[2R301]`) names a neighbor, not the station: those are placed as any other when they are anchors, but [not placed by milepost](#placement) |
| `coordinates far from where its milepost places it` | ODOT's position for a data station is sometimes on a street or frontage road well away from the carriageway (I-84 at 67th, on NE Halsey Street) |
| `not an anchor, and its name casts doubt on its milepost` | A station more than 100 m from its line whose name names a ramp meter or calls it a ramp |
| `no road, milepost, or position` | ODOT's placeholders (`-1, -1` and milepoint 0) |
| `milepost order contradicts the signed direction` | OR 62, which ODOT calls eastbound and westbound and which runs north from Medford |
| `its name gives another milepost` | A milepost in the name (`MP306.6`) more than a mile from the station's own (206.6): one is a slip, so its order is unknown |
| `its name places it on another road or carriageway` | A name whose carriageway after `@` (`@ EB OR35`) is another route's: the Mount Hood Highway carries OR 35 past Government Camp, under the same designation as US 26 |
| `its road and direction have no line` | US 97 northbound near Bend: its two stations aren't joined by a path that agrees with their mileposts |
| `beyond its piece's end anchors (nothing is extrapolated)` | Stations at the end of a short run whose position is off the road: I-405's stations at the I-5 junction, positioned on the connector their names describe |

