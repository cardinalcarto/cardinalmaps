# Routing architecture

This document describes the Valhalla-compatible router we are building on Valinor
for Cardinal Maps.
It is the shared contract for everyone (human or agent) working on a stage,
so changes to it should be deliberate and discussed.

## Goals and constraints

- **Valhalla-compatible API.**
  Requests and responses (Valhalla JSON and OSRM format with banner and voice instructions)
  match mainline closely enough that existing clients, Ferrostar in particular, work unchanged.
- **Pinned to Valhalla 3.9.1.**
  Tile format, protobuf definitions, microservice protocol, narrative locales,
  and the reference oracle all follow 3.9.1.
  Tiles are built by mainline's own tools; we do not write a tile builder.
- **The same router on the server and offline.**
  Both run the stage chain in process through `valinor-router`:
  the server behind an HTTP service (axum),
  and the app through flutter_rust_bridge (see [flutter-api.md](flutter-api.md)).
  There is no HTTP server or ZeroMQ on the device.
- **No panics on decoding paths.**
  Corrupt, truncated, or unexpected tile data is an error, never a crash.
  This matters most offline, where a bad download must not take the app down.
- **Live traffic is read, not written.**
  The router reads a mainline traffic extract that another process keeps up to date
  (see [Live traffic](#live-traffic)); static predicted speeds are in scope too.
  Incidents are out of scope.
  Transit is separate from these stages; see [transit.md](transit.md).

## Stages

Each stage mirrors a mainline Valhalla service,
so its boundaries are the `valhalla.Api` messages that mainline passes between services.

```text
request ──► front ──► Loki ──► Thor ──► Odin ──► Tyr ──► Valhalla JSON / OSRM format
                        └──── Sif (costing library) ───┘
```

| Stage | Crate | Input | Output |
|---|---|---|---|
| Front | `valinor-tyr` | HTTP request (action + JSON) | `Api` with `options` |
| Loki | `valinor-loki` | `Api` with `options` | `Api` with correlated locations |
| Thor | `valinor-thor` | `Api` with correlated locations | `Api` with `trip` (for `trace_attributes`, the serialized response) |
| Odin | `illuvatar` | `Api` with `trip` | `Api` with `directions` |
| Tyr | `valinor-tyr` | `Api` with `directions` | serialized response |
| Sif | `valinor-sif` | edges, nodes, and costing options | costs, access, and filters |

`valinor-router` chains the stages in process, for both the server and the app.
`illuvatar-service`, `valinor-loki-service`, and `valinor-thor-service` wrap the same stages
as ZeroMQ workers (via `valhalla-microservice`),
so they can be spliced into mainline's staged chain for the oracle.

Front and Loki share a worker, as in mainline:
the HTTP server hands Loki's worker the raw HTTP request,
which it parses into `options` (front) before correlating locations (Loki).
So the front stage has no ZeroMQ boundary of its own,
and the Loki worker needs its own entry point rather than `WorkerResult::from_stage`.
The front stage's reference output is the `options` in the Loki→Thor capture.

### Stage contract

- A stage is a synchronous function that updates the request in place:
  `fn(&mut Api) -> Result<(), ValhallaError>`.
  This is what mainline's workers do,
  and it means an error is serialized from the same request it happened in:
  its format picks the error body,
  and any warnings or statistics the stage added before failing are kept.
  `WorkerResult::from_stage` adapts a stage to a ZeroMQ worker.
  Stages never use tokio or ZeroMQ; transports live in the wrappers.
- `ValhallaError` carries mainline's numeric error code (for example 171,
  "No suitable edges near location"), the HTTP status, and the message.
  Tyr serializes it exactly as mainline does for the requested format,
  so clients see the same error JSON:
  `error_code`, `error`, `status_code`, and `status` for Valhalla JSON,
  but OSRM-style `code` and `message` (for example `NoSegment`) for OSRM format,
  which is what Ferrostar sees.
- Stages must accept everything mainline's equivalent stage accepts at that boundary,
  including fields they do not use, and pass unknown data through untouched.

## Costing (Sif)

`valinor-sif` is mainline's Sif: the costing options parser (which the front calls)
and the cost model that Loki and Thor call on their hot paths.

- `Costing` is the interface (mainline's `DynamicCost` virtual methods):
  `allowed` and `allowed_reverse` (access, U-turns, simple turn restrictions,
  exclusions, and access restrictions at a time), `edge_cost` and `partial_edge_cost`,
  `transition_cost` and `transition_cost_reverse`, `edge_filter` and `node_allowed`
  (Loki's filters), and the A* factor.
  `DynamicCost` holds what every costing shares, including complex restrictions
  (`restricted`), hierarchy limits, and user avoid edges.
- `AutoCost`, `PedestrianCost` (with hiking, wheelchair, and blind pedestrians),
  and `BicycleCost` implement it; `AnyCosting` picks one from the request's options
  and dispatches with a `match`.
  Other costings return `CostingError::NotImplemented` until they are added;
  each is a new type implementing `Costing` and a new `AnyCosting` variant.
- `Label` is what costing reads about the predecessor edge.
  Thor implements it over its own edge labels, or embeds `EdgeLabel`;
  the `label` module documents where each value comes from.
- `TimeInfo` is mainline's time along a route, and `recost_forward` recosts a known path
  (as Thor does for bidirectional searches).
  Mainline's times are 27 seconds late (it counts leap seconds and then reads the count
  as Unix time); `TimeInfo` reproduces that, since it shifts every time-dependent cost.
- Edge costs take a `TimeInfo` (the time of week, and how far from now the edge is passed),
  and with the edge's ID read the tile's live traffic record (`GraphTile::live_speed`):
  see [Live traffic](#live-traffic) for the speed rule and for closures.
  A tile without live traffic has no records, and costs are what they are without it.
- Conditional speed limits aren't costed (mainline 3.9.1 only reports them).

Results match mainline bit for bit: see `tools/oracle/README.md` for the oracles
(a C++ helper that runs mainline's costings, and the captured trips).

## Location correlation (Loki)

`valinor-loki` is mainline's Loki: the search for the edges near each location
(`loki::Search`, with mainline's reach expansions) and the actions that check a request
against the service limits before they search (route and centroid, locate,
the matrix actions, the trace actions, and status).

- `Loki` holds the configuration (`LokiConfig`, the Loki part of `valhalla.json`),
  the tile provider, and the tile set's `ConnectivityMap` (for error 170).
  Each action is a stage, `fn(&mut Api) -> Result<_, ValhallaError>`;
  `/locate` returns its response body (serialized by `valinor_tyr::tyr::serialize_locate`).
- `handle_http_request` is the worker's entry point: front and Loki share a worker,
  so it parses the server's raw HTTP request (with `valinor-tyr`'s front) and then runs Loki.
  `valinor-loki-service` wraps it as a ZeroMQ worker (with `valhalla-microservice`'s
  `build_http`); an offline router can call it directly.
- Thor gets each location's `correlation`: the candidate `edges` and the `filtered_edges`
  (ruled out by heading, preferred side, or layer) as `PathEdge`s, with graph ID,
  `percent_along` in the edge's direction, the correlated point, its distance,
  side of street, `begin_node` and `end_node`, reach in both directions, heading, names,
  and bounding circle. Exclude locations and polygons become the costing's `exclude_edges`.
- Tiles are shared through `valhalla_graphtile::tile_provider::CachingTileProvider`,
  a bounded, thread-safe cache of parsed tiles (no async runtime, so it runs on device),
  which Thor can use too.
- Costings Sif doesn't have yet, linear cost features (`cost_factor_lines`), isochrones,
  expansion, heights, transit availability, tiles, and verbose status are error 107.

Results are equivalent to mainline's, within the tolerances below,
not byte for byte: where mainline's order is a container's (equal candidates after its
`std::sort`, snapped nodes, excluded edges, its reach queue), ours is a deterministic one.
What is reproduced on purpose is what decides the result
(see the module docs of `search`, `reach`, and `worker`):
the float and double arithmetic of `midgard` (a node snap is an exact comparison),
the reach counts, and the double bucket queue of the exact reach expansion.
Bounding circles skip edges only when a circle grown by 1 cm is out of reach,
so that a different `cosf` can never make us skip an edge that mainline keeps.

## Path search (Thor)

`valinor-thor` is mainline's Thor for `route` requests, up to trip building
(`thor_worker_t::route` and `route_action.cc`), and for map matching (see "Map matching (Thor)").

- `Thor::route` scores Loki's candidates (`adjust_locations`: filtered candidates are used
  only if nothing else is, with warning 215, and every distance becomes a score),
  then routes each pair of locations with the algorithm mainline picks:
  bidirectional A* by default; time-dependent forward A* when the origin has a time
  (`depart_at`, `current`) and is within `max_timedep_distance` of the destination,
  or when any origin and destination candidates are the same or connected edges;
  time-dependent reverse A* when the destination has a time (`arrive_by`);
  warnings 402 and 214 when a time is dropped for distance.
  A failed search is retried with relaxed hierarchy limits, the filtered candidates,
  destination-only edges, and no not-thru pruning (warning 401),
  and so is a pedestrian route with a ferry.
  A route that fails at a through location on a small island of the graph
  is retried with only highly reachable candidates; then error 442.
- Segments are joined into legs at through and via locations
  (through locations continue on the edge they arrived on, without a U-turn),
  with mainline's edge trimming and `leg_shape_index`es, and each location gets the time
  the route reaches it (`DateTime::offset_date`, which is 27 seconds late and cut to the minute).
  Thor picks each search's time zone from its location's candidate edges, as mainline does,
  and passes it to Sif's `TimeInfo`.
- The result is `Paths`: per route (the best, then alternates) and per leg, mainline's
  `PathInfo` for each edge (elapsed and transition costs, mode, restriction),
  the algorithms, the edge trimming, and the leg's locations as trip building sees them.
  Trip building (mainline's `TripLegBuilder`) turns them into `TripLeg`s.
- A `Workspace` keeps the searches' storage (labels, queues, edge status) between requests,
  so the searches don't allocate as they go; a search can be interrupted
  (`route_interruptible`, checked every 5000 iterations as in mainline).
- `valinor-thor-service` wraps it as a ZeroMQ worker.

The searches follow mainline step by step, because what decides between nearly equal paths
is part of the result: the double bucket queue (unit buckets, last in first out within one),
single precision costs and heuristics, the hierarchy limits used up in step by both directions,
shortcuts taken in sync, the connection threshold (`threshold_delta`) and reach-based pruning,
complex restrictions across the meeting point, and the recost of bidirectional paths.
What isn't reproduced is container order that can't change a result
(the alternates' sort among equal costs, hash tables).
On the oracle corpora (see `tools/oracle/README.md`), every path, cost, error, warning,
and location time matches mainline exactly.
`optimized_route` (which needs mainline's `CostMatrix` and its `Optimizer`) is not here yet.

## Trip building (Thor)

`Thor::build_trip` is mainline's `TripLegBuilder` and the parts of `route_action.cc` that assemble
the `trip`: a route per path (the best, then each alternate) and a `TripLeg` per leg.

- Which attributes are written follows mainline's `AttributesController`
  (`valinor_tyr::AttributesController`, shared with Tyr's serializers as in mainline):
  its defaults, the request's `filters` (`include` and `exclude`; unknown names are ignored),
  and `elevation_interval` for elevation. Routes and `trace_route` use a non-strict filter
  (listed attributes change, the rest keep their defaults); `trace_attributes` uses a strict one
  (`include` turns everything else off, `exclude` turns everything else on).
  Ferrostar's `shape_attributes` filter gives per-point times, lengths, speeds, and speed limits.
- Each leg gets its locations (each keeping only the candidate edge the path uses,
  with the projected point and side of street at the ends, and each intermediate location's
  `leg_shape_index` and `distance_from_leg_origin`), a node per edge with the edge's attributes
  and the edges that meet the path there (on every level the node connects to),
  the shape with the partial edges at the ends and at intermediate locations trimmed,
  level changes, admins, the bounding box, `osm_changeset`, the summary flags,
  and `recostings`.
- Trip building asks the costing only for edge speeds and travel types.
  Edge speeds by source (`speeds_non_faded`, and `speeds_faded` for an edge with a time
  and a valid live record) come from `select_speed_live`, one source at a time.
- When the costing's flow mask has current flow, the shape gets a point wherever a
  sub-segment of an edge's live record ends, and each part has that sub-segment's congestion
  and closure (`shape_attributes.congestion`, and the leg's `closures`, which
  `shape_attributes.closure` asks for); see [Live traffic](#live-traffic).
- Where an edge's live record cuts nothing, a timed auto request's congestion is the costing's
  own: what its speeds by time and its control delays take off the edge's default speed
  (Valinor's; see [Modelled congestion](#modelled-congestion)).
  It is the one more thing trip building asks the costing for.
- Not here: landmarks (Valinor's tile builds have none), transit and bike share nodes,
  and incidents.

Mainline's arithmetic is followed step by step where it decides a value
(single precision trim distances and lengths, the polyline's rounding, headings),
and so are a few results that look odd but that Odin or clients see:
a destination without intermediate locations before it gets the `leg_shape_index` and distance
of the end of the leg's first edge (it is compared with each edge index, as intermediate
locations are); an `arrive_by` intermediate location at a node gets the start of its edge;
`edge.speed_type` is on by default (mainline's table lists it twice, and the first wins);
a message mainline creates is created even when every field in it is filtered out
(a sign, the cost of a node); and a shape point's time over the part of an edge
with no length is 0 (mainline converts an infinite time to an integer, which gives 0 on x86-64;
Ferrostar sums these into its annotations).
On the oracle corpora (see `tools/oracle/README.md`), every trip matches mainline's exactly,
apart from paths that tie at equal cost.

## Map matching (Meili)

`valinor-meili` is mainline's Meili, the map matching library that Thor calls for
`trace_route` and `trace_attributes` (with `shape_match` `map_snap`, or `walk_or_snap` when the
edge walk fails), as mainline's Thor does.

- `MapMatcherFactory` holds the `meili` section of `valhalla.json` (`MeiliConfig`, mainline's
  `meili::Config`): `default` (the parameters), `customizable`, and `grid`.
  3.9.1 ignores the per-mode sections, `mode`, and `verbose` that `valhalla_build_config`
  writes, and so does Valinor; nor does its front parse `trace_options.max_route_distance_factor`
  or `max_route_time_factor`.
  `create` merges the request's customizable `trace_options` (`MergeConfig`) and builds the
  request's costing, giving a `MapMatcher`; `Measurement::from_shape` makes the measurements
  as Thor's `parse_measurements` does.
- `MapMatcher::offline_match` is mainline's `OfflineMatch`: candidate search over a grid of each
  local tile's bins (`CandidateGridQuery`), measurements closer than `interpolation_distance`
  set aside, emission and transition costs (Meili's own one-to-many routing, with Sif's access
  checks and edge times and Meili's turn cost table), the Viterbi search with breakages,
  top-k paths by cloning (`TopKSearch`), match results, interpolation, discontinuities,
  `RemoveRedundancies`, and the matched path's edge segments (`match_route.cc`).
  It returns `MatchResults` (in `match_result`), the contract with Thor and Tyr.
- A `Workspace` holds the candidate grids (kept between requests, as mainline keeps them in
  its factory) and the search state, whose storage is reused;
  `Workspace::candidate` gives a matched state's candidate (OSRM's `alternatives_count`).
  The interrupt callback is checked where mainline checks its interrupt.
- `MeiliError` documents how mainline's Thor reports each error (443, 424, 499, or 442;
  `trace_attributes` reports every matching failure as 444).

What decides the matched edges follows mainline step by step: the float and double arithmetic
of the projections, distances, and costs, the double bucket queue of the routing, the routes
searched once per state from the incoming label (so U-turns and turn restrictions see the edge
the trace arrived on), and the top-k layers' emission caches (which keep a removed state's
clones usable where an upper layer already cached them).
What isn't reproduced is mainline's hash order: the order of each column's candidates, and so
which of a node's edges stands for a candidate at a node, and the order of equal costs in the
Viterbi queue (a Fibonacci heap). The oracle test replays mainline's candidates to check that
those orders alone account for every difference (see `tools/oracle/README.md`).
On the oracle corpora, every match is the same as mainline's but for ties and that order:
see the counts in `tools/oracle/README.md`.

## Map matching (Thor)

`Thor::trace_route` and `Thor::trace_attributes` (and their interruptible variants, which take
the time and an interrupt) are mainline's `thor_worker_t` actions of the same names, with
`trace_route_action.cc`, `trace_attributes_action.cc`, `map_matcher.cc`, and `route_matcher.cc`.
Each takes a `valinor_meili::Workspace` (pooled in the router as path search's workspaces are);
`Thor` holds the matcher factory, made once from the config's `meili` section
(`ThorConfig::meili`).

- Both start as mainline's do: Loki's candidates are scored (`adjust_locations`), the costing
  is made, and so are the matcher and the measurements (`parse_measurements`: a negative
  accuracy or radius is 424, a negative turn penalty factor 499), even for an edge walk.
  Then `shape_match` decides; an unknown one is 400.
- `edge_walk` walks the shape along the graph (`RouteMatcher::FormPath`, from Loki's
  correlation of the shape's first and last points), and builds a leg from the first shape
  point to the first break after it. A walk that fails is 443. Where mainline's walk fails,
  it runs again with lenient shape checks (see "Known divergences").
- `map_snap` runs Meili's `OfflineMatch` (k is `alternates` + 1 for `trace_attributes`,
  1 for `trace_route`) and turns each match into paths (`MapMatcher::FormPath`): a path per
  discontinuity and break point, with the elapsed cost from each segment's partial edge cost
  and the transition onto it, or, with `use_timestamps` on a trace without discontinuities,
  from the trace's times interpolated along the path. Each path after the first gets its first
  point's `date_time`.
  - `trace_route` makes a leg per path and a route per discontinuity (`build_route`): each
    shape point gets its `route_index` and `waypoint_index`, the leg's ends get the edge they
    use (`add_path_edge`), and edges are trimmed where the path turns around on them.
    For OSRM, every matched point also gets its edge, with the edge's names, and an empty edge
    for each other edge of its candidate (OSRM's `alternatives_count`).
  - `trace_attributes` makes one leg of every path of a match (`build_trace`), the edge after a
    discontinuity disconnected (`PathEdge::is_disconnected`: trip building starts it at its own
    start node), trimmed at the matched points around the gap, and each match result gets the
    index of its edge (`edge_index`).
  - A match with no path is 442 for `trace_route` (Meili's own 443 for a trace without
    candidates passes through) and 444 for `trace_attributes`, which reports every failure so.
- `walk_or_snap` walks, and if the walk fails, map matches the request as it was before the
  walk (`request.Clear()`: without the trip, warnings, and statistics it had).
- `trace_route` leaves the trip for Odin, built with the non-strict attribute filter.
  `trace_attributes` builds its trip with the strict one (a route per match, the scores of
  each, or 1 and 0 for an edge walk) and answers with Tyr's `serialize_trace_attributes`.
- Interrupts are checked where Meili checks them and before each leg is built.
  An interrupted request is error 499, which callers drop.

What decides the paths follows mainline step by step: the edge walk's comparisons
(`LL_EPSILON`, `length_comparison`, `check_shape`, the 5 meter end check, the order it tries
edges and transitions, its `followed_edges`, which a node resumes at while taking its edges
from its first, and its shared predecessor label), the float
arithmetic of the elapsed costs, edge trimming keyed as mainline keys it (by segment for
`trace_route`, by `edge_index` for `trace_attributes`), and the x86-64 conversion of negative
shape attribute times (which `trace_attributes` legs have after a break point, where the elapsed
time restarts) to integers. Mainline's recursion is an explicit stack, so a long walk can't
overflow a thread's stack. Where mainline reads out of bounds (a matched path that ends without
a match), Thor fails with 499.

On the oracle runs (see `tools/oracle/README.md`), every map matching response, Thor→Odin
message, and error is mainline's, apart from the documented Meili divergence, one Meili tie,
and the route shapes mainline's walk fails on and Valinor's lenient walk walks (1 in Andorra and
6 in Seattle, each with map matching's edges).

## Map matching responses (Tyr)

`valinor_tyr::tyr::serialize_trace_attributes` is mainline's `tyr::serializeTraceAttributes`,
which Thor's `trace_attributes` action calls itself, as in mainline (there is no Odin step):
it takes the `Api` (Thor's `trip`, a route per match, and the options),
the strict `AttributesController` the trip was built with
(`AttributesController::new(options, true)`), and, per match (the best, then each alternate),
a `MapMatchResult`: the confidence score, the raw score,
and the `valinor_meili::MatchResult` of every trace point
(an edge walk is one match with scores 1 and 0 and no results).
It adds the scores and matched points to each `TripRoute`, then answers with the request as PBF
(the `trip`) or with Valhalla JSON: `id`, `units`, the best match's attributes at the top level
(edges with every attribute the filter allows and their end nodes, admins, the shape,
`osm_changeset`, elevation, `matched_points`, and `shape_attributes`),
the alternates' in `alternate_paths`, and the warnings.
Errors (inputs that disagree, where mainline would read out of bounds) are Thor's 499.

- rapidjson's precision is state that later numbers inherit, and mainline sets it as it goes
  (the matched points leave it at six places for the next alternate);
  the serializer follows its calls exactly, and a limit of 0 (an edge's whole levels) keeps
  one decimal, as rapidjson does.
- What mainline writes whatever the filter says is written too: names, lane connectivity,
  traffic segments, signs, admins, and `speeds_non_faded` (as `{"no_flow": 0}` when unset).
  Enum names follow mainline's tables, `"null"` included (motor scooters, blind pedestrians).
- A matched point on an edge whose index Thor never set gets mainline's `kInvalidEdgeIndex`
  (2^64 - 1 in JSON, 2^32 - 1 in PBF), as mainline writes it.

`trace_route` responses go through Odin and `serialize_directions` like routes:
OSRM `tracepoints` (each trace point's match, with `alternatives_count`, `waypoint_index`,
null for points that are neither breaks nor leg ends, and `matchings_index`,
or `null` for unmatched points), `matchings` (a route per discontinuity, each with
mainline's placeholder `confidence` of 1), and Valhalla JSON as for routes.
The front parses map matching requests as mainline's `ParseApi` does (`shape`, or `trace`
when there is no shape, `encoded_polyline`, `shape_match`, every `trace_options` key,
`use_timestamps`, `begin_time` and `durations`, `filters`, and `alternates` or `best_paths`),
with the same errors; on both regions' map matching captures, every request that reached Thor
has mainline's options (apart from what Loki adds) and every front error is mainline's.
On the oracle runs (see `tools/oracle/README.md`), every trace_attributes response
(182 in Andorra and 160 in Seattle, JSON and PBF) and every trace_route response
(146 and 137) matches mainline's, given mainline's serializer input.

## Live traffic

Mainline reads live traffic from a traffic extract (`mjolnir.traffic_extract`):
a tarball with a traffic tile per graph tile, each a header and one 64-bit `TrafficSpeed`
record per directed edge, memory-mapped and updated in place by another process.
Valinor reads the same file (`valhalla-graphtile`'s `TrafficTileProvider` and
`TrafficTileRef`), attached to the router's tiles by `Router::open_with_traffic`
(`valinor-server --traffic-extract`), and never writes it.
Without an extract nothing below applies, and every response is what it was before.

A record has an overall speed, up to three sub-segments (two breakpoints in 255ths of the
edge, each sub-segment with a speed and a congestion level), and an incidents bit.
It is valid if its first breakpoint isn't 0 and its overall speed isn't unknown,
and it closes the edge if its first breakpoint isn't 0 and its overall speed is 0.

- **Who gets it: `auto_traffic`.**
  Live traffic is for one costing, `"costing": "auto_traffic"` (a Valinor extension),
  which is auto costing with live traffic.
  That name is all a client must send: nothing else in the request changes.
  The server doesn't check that the client may ask.
  - Its options are `costing_options.auto_traffic`, with exactly auto's fields.
    Without that member it takes `costing_options.auto`,
    so a client that already sends auto options changes one word.
    With both, `auto_traffic` replaces `auto` whole (the two are not merged).
  - The front (`from_json_with`) turns the request into an auto request with
    `Options.valinor_live_traffic` set, so every stage after it sees auto costing,
    and every response says `auto` wherever it names a costing
    (the PBF response's `options.costing_type`; the JSON and OSRM formats,
    `trace_attributes`, `/locate`, and `/status` don't name one).
    A PBF request asks with `valinor_live_traffic` and auto costing.
    A recosting can't be named `auto_traffic`; an `auto` recosting of an `auto_traffic`
    request reads live traffic as the request does.
  - Without a time (no `date_time`, no location's `date_time`, no trace times),
    an `auto_traffic` request leaves now: it is the same request with
    `"date_time": {"type": 0}`, in every respect.
    So it gets the time-dependent forward search (one route, no alternates, no shortcuts)
    up to `service_limits.max_timedep_distance` unless it sets `prioritize_bidirectional`,
    predicted speeds and the speed profile by time of day, time-dependent restrictions
    and access as of now, and `date_time`s in the response's locations.
  - A router without a traffic extract (the phone's, or a server started without one)
    takes `auto_traffic` as `auto` and nothing more: no flag, no implied departure,
    the same response as `auto` byte for byte.
  - **Everything else never reads live traffic**, with or without an extract:
    `auto`, `bicycle`, `pedestrian`, `none` (`/locate`'s default), and recostings of such
    requests. The front removes current flow from their flow masks
    (and `none`'s is the default without it), whatever `date_time` and `speed_types` say,
    so they have no live speeds, no closures, no closure filtering in Loki, no shape cuts
    or closure and congestion annotations; trips write no live speeds
    (`speeds_faded`, `speeds_non_faded.current_flow`) and verbose `/locate` no `live_speed`.
    Their responses are those of a router without an extract.
    Mainline lets every costing with a time read live traffic:
    there, pedestrian and bicycle locations move off closed edges too.
- **When a request uses it.**
  Only a request with a time does: a `date_time` (any type, `{"type": 0}` for now),
  a location's `date_time`, or a trace with times; an `auto_traffic` request always has one.
  `speed_types` without `current` turns live traffic off for the request
  (as mainline's flow mask does).
- **Speeds** (`select_speed_live`, mainline's `GraphTile::GetSpeed`).
  With a time and current flow, a valid record with an overall speed above 0 applies with a
  weight: the share of the edge its known sub-segments cover (1 for a first breakpoint
  of 255), times `1 - min(seconds from now / 3600, 1)`, the offset taken without its sign.
  At weight 1 the speed is the live overall speed;
  otherwise `live * weight + (1 - weight) * other`, truncated,
  where `other` is the speed the rules without live traffic pick.
  So live speeds fade out over an hour: a route that departs now uses less and less of them
  along its way, one that departs (or arrives) an hour or more from now uses none,
  and an invariant time (type 3) uses them in full on every edge.
  When a top speed is set, the speed penalty is computed from the speed without live traffic.
- **Closures** (`DynamicCost::is_closed`, `Costing::is_closed`).
  An edge is closed for a costing if the request doesn't `ignore_closures`,
  the flow mask has current flow, and the record closes it; however long the trip runs
  (closures don't fade along a route).
  A closed sub-segment doesn't close the edge; it only shows in the trip's closures.
  - **Closures apply within 24 hours of now** (`LIVE_CLOSURE_WINDOW` in `valinor-sif`;
    a Valinor extension: mainline applies today's closures to a trip next year).
    The test is on the request's time, once, not on each edge:
    a trip that leaves 23 hours from now keeps closures to its end.
    The request's time is the `date_time` of its first location that has one
    (the origin of a departure or of an invariant time, the first trace point),
    or of its last for an arrive-by request (the destination, so the arrival time),
    read as Thor reads it: local to the time zone of the end node of that location's
    first candidate edge with one, else UTC. A request with no `date_time` is now.
    It is compared with the router's clock cut to the minute, as wall-clock times in that
    zone; a difference of up to 24 hours either way, inclusive, is inside the window.
    An invariant time (type 3) carries a date like any other and is tested the same way.
    Outside the window the request loses current flow from its flow masks before Loki
    runs (`valinor-loki`'s `handle_request_at`; Loki runs once to find the time zone,
    and again without closures), so it has no closure filtering, closed edges,
    closure pruning, shape cuts, or closure annotations: it is routed as `auto` is.
    Live speeds have faded out by then anyway (an hour from now).
  - Loki doesn't snap a location to a closed edge
    (`search_filter.exclude_closures`, true by default) unless the location sets it to false;
    it then takes the opposite direction or another road.
    `ignore_closures` together with any `exclude_closures` is error 143.
    Reach counts closed edges as dead ends, except from a closed edge itself.
  - Auto costing never allows a closed edge while the path's label has closure pruning on,
    and multiplies the cost of one it does pass by `closure_factor`.
    A path that starts on a closed edge (its location let closures through) has pruning off
    until it has left the closure. The forward search doesn't find a path that must enter
    a closure, as in mainline: on a route that departs now, a destination or through
    location on a closed edge (with `exclude_closures: false`) is error 442,
    though a route with both ends on one closure is found.
  - With `ignore_closures`, closed edges are routed through at the speed without live
    traffic.
  - Map matching's routing never passes a closed edge; `edge_walk` does.
- **Shortcuts.** A shortcut has a record of its own, and mainline (and so Valinor) costs
  and closes a shortcut by that record alone, never by the edges it stands for.
  The time-dependent searches (a route that departs at or arrives by a time, up to
  `service_limits.max_timedep_distance`) skip shortcuts altogether;
  the bidirectional search (no time, an invariant time, `prioritize_bidirectional`,
  or a longer route) uses them.
  So whatever writes the extract must write shortcuts too: close a shortcut that contains
  a closed edge, and give it a speed that stands for the edges under it.
- **Responses.** `shape_attributes.congestion` and `closure`, OSRM's `closures` and
  congestion annotations, `speeds_faded` and `speeds_non_faded` in `trace_attributes`,
  and `live_speed` in verbose `/locate` are mainline's.
  An edge with a record that cuts its shape keeps the record's congestion, unknown included;
  the costing's model fills in only the others (see [Modelled congestion](#modelled-congestion)).
  `/status`'s `has_live_traffic` is part of verbose status, which Valinor doesn't have.
- **Consistency.** Each read copies one record out of the shared map and decodes the copy,
  so a record is never seen half-written (mainline reads a record's fields one at a time).
  Nothing more is promised, as in mainline: two reads of an edge may differ,
  path search, recosting, and trip building each read again,
  and a route may be found on one state of the extract and timed on another.
- **Stale tiles.** Mainline never reads a traffic tile's `last_update`,
  so traffic whose writer died stays in force until something clears it.
  `--traffic-max-age-secs` (see [Extensions](#extensions)) ignores a tile stamped too long
  ago, speeds and closures alike.
  `valinor-live-traffic-conflate` stamps, each cycle, the tiles it writes records in or clears
  records from, and no others (a tile with no records gives the same answer either way),
  so the newest stamp says whether it is alive.
  With a maximum age, `valinor-server` checks the stamps every 30 s and logs when live traffic
  goes stale and when it is fresh again, with a summary every 10 minutes.

Operating the pipeline (the fetcher, the conflator, and the router), its logs, and what to
check when traffic is missing or wrong are in the
[live traffic runbook](live-traffic-runbook.md).

`valinor-router`'s `live_traffic_tests` replay 410 of mainline's answers over 26 traffic
scenarios (`valinor-router/fixtures/live-traffic`, made by
`tools/oracle/live-traffic-capture.py`).
The 377 that ask mainline for `auto` are sent as `auto_traffic`:
the 330 with a time match mainline's answers, and the 47 without one get the answer of
the same request leaving now. Every case as mainline got it (the same 377 as `auto`,
and 33 with another costing or none) gets the answer of a router without an extract,
and the `auto` cases mainline's own answers without traffic, under every scenario.
`live_closures_apply_within_a_day_of_now` covers the closure window
(none of the replayed cases is outside it: they replay at mainline's clock),
and `valhalla-graphtile`'s `select_speed_live_matches_mainline_get_speed` checks the speed
rule against mainline's `GetSpeed` on tiles with predicted, constrained, and free flow speeds.

## Modelled congestion

Mainline's congestion numbers (`shape_attributes.congestion` in a leg, and OSRM's
`annotation.congestion`) are live traffic's alone: without a record they are all unknown (0).
Valinor fills them in from the costing wherever live traffic says nothing,
so a route drawn by congestion shows what its own time was computed from
(`valinor-thor`'s `trip::congestion`).

- **What counts.** Everything the costing knows that makes an edge slower than its default
  speed (the tile's speed for the edge, capped at the costing's top speed):
  a speed below it at the request's time, whatever the speed came from
  (a speed profile's traffic priors, a tile's own predicted speeds, live speeds blended in),
  and the whole control delay charged on the way
  (`valinor_control_delays`: a signal's or a stop sign's, at any hour, the night's included).
- **The number.** How far the edge's speed over the part the leg uses, with its share of
  a control delay in it, is below its default speed, on the scale live traffic records use:
  `1 + round(62 × (1 − default time / time))`, from 1 (none) to 62
  (`valhalla_graphtile::traffic_tile::congestion_of_speed_share`, which
  `valinor-live-traffic-conflate` writes its records with).
  A number means the same whether a provider measured it or the costing modelled it,
  and the model never writes 63 (closed).
- **Where the delay goes.** A control's delay belongs to the approach to it: the edges the
  leg came along over the last 150 m before the control (`CONTROL_REACH_M`; whole edges,
  so a little more), back to the control before it at most.
  The delay slows every edge of the approach by the same share, so an approach at its default
  speed is one number throughout: 8.9 s at a signal is 30 over a 170 m approach at 60 km/h,
  and 5 over a 2 km edge.
  Edges end at every junction and crossing, and the one before a signal is often a few meters
  long: with the delay on that edge alone, a route would show a dash of the worst congestion
  at every signal and nothing before it.
  The 150 m is provisional: about a queue and the braking before it, and a city block.
  It decides how a delay is drawn, not how long the route takes.
- **Who gets it.** Every request with a time whose costing tells its speeds
  (`Costing::congestion_speeds`: auto, so `auto` and `auto_traffic`),
  on routes and matched traces alike, and with no option to ask for it:
  the attribute itself is the request. A request without a time has no hour to speak of,
  and gets none.
- **What stays unknown.** An edge the costing has nothing to say about (its default speed,
  and no share of a control delay) stays 0; the control at the end of the leg's last edge
  is never passed, and adds nothing. An edge whose live record cuts its shape keeps the
  record's numbers, unknown ones too, exactly as mainline writes them,
  and no approach reaches back across it.
  So with control delays off, on tiles without speeds by time and a router without a speed
  profile, a response is mainline's.

The speeds are the costing's at the edge's own time, in whole km/h, not the path's elapsed
times, so that an edge at its default speed is exactly that.
The control delay is the costing's for the transition onto the leg's next edge,
and never more than the path charged for that transition.

`valinor-server`'s `tests::congestion` holds routes of every kind of search and matched
traces to the control delay table and a speed profile, edge by edge
(with the approach rule written out again there), and
`valinor-router`'s `live_traffic_tests` checks that a live record's numbers stand.

## The router and the server

`valinor-router` is mainline's whole server in one process.
`Router::handle` takes an HTTP request (method, target, content type, and body)
and runs the front and Loki (`valinor_loki::handle_request`),
Thor's worker (path search with a pooled `Workspace`, then trip building; or map matching with a
pooled Meili workspace, which answers `trace_attributes` itself),
and Odin's (narration and Tyr), as the staged chain does, and answers with what mainline sends:
the status, content type, GPX disposition, and body, with errors in the request's format.
Actions Valinor doesn't have yet (`optimized_route`, matrices, isochrones, expansion,
and centroids) are error 107, as in the Thor worker.
`Router::route` is `POST /route` with a body, and `Router::trace_route` and
`Router::trace_attributes` are `POST /trace_route` and `POST /trace_attributes`:
the functions the app calls.

- **Tile sets.** `Router::open` takes one or more `build_extract` tarballs or tile directories
  as one tile set: the first set that has a tile supplies it, and a tile no set has is
  the edge of the graph, as in mainline. Sets from different builds are refused:
  the build ID in each tile header's `checksum` must be the same in every tile read,
  which is every tile of a set of up to 4096 tiles (any region) and 4096 spread across a
  larger one (a planet), reading only headers. Opening a tarball maps it and reads its index.
- **Tile handles.** Tarball tiles have their layout checked on first use (not their records,
  which the extract's download hash vouches for) and are kept as references into the
  map, which the stages copy freely; an `Arc` per lookup, or a shared LRU's lock, made
  concurrent routes slower than one (see `valinor-router`'s `tiles` module).
- **Concurrency.** `Router` is `Send` and `Sync`; requests run on the caller's threads,
  and path searches and map matches take workspaces from bounded pools
  (`RouterConfig::workspaces` of each).
- **Interrupts.** `handle_interruptible` stops path search (every 5000 iterations, as
  mainline), map matching, and trip building when asked; Loki and Odin, which take
  milliseconds, don't check.

`valinor-server` serves the router over HTTP (axum), at Valhalla's paths with GET `?json=`
and POST: `valinor-server --config <valhalla.json> [--tiles <set>...] --listen <addr:port>`.
Without `--tiles`, it opens `mjolnir.tile_extract` relative to the config's directory.
`--traffic-extract` attaches a live traffic extract; without it, the config's
`mjolnir.traffic_extract` (relative to the config's directory) if that file exists,
since mainline's configs name one whether or not there is one.
`--control-delays <off|by_movement|straight_through>` (`RouterConfig::control_delays`,
by movement unless given) is what auto costing charges at signals and stop signs for a
request that names no `valinor_control_delays` of its own; see [Extensions](#extensions).
Routing runs on a blocking pool behind a semaphore sized to the workspaces,
with a request timeout (504, which interrupts the search, as a client going away does)
and a body limit (413). `/status` doesn't wait for a worker, since it is the health probe.
It adds `Access-Control-Allow-Origin: *` to every response and answers methods
`prime_server` doesn't parse with its bare 501, as mainline's server does.

`valinor-router`'s `capture_tests` send every Andorra capture in `valinor-tyr/fixtures` through
the router, and its `trace_tests` every Andorra trace capture and `trace_attributes` fixture;
the end-to-end runs of `valinor-server` are in `tools/oracle/README.md`.

## The oracle

Reference data comes from mainline 3.9.1 running in stages,
with `valinor-tap` recording the messages between them.
See [`tools/oracle`](../tools/oracle/README.md).

- Tile builds: `tools/oracle/build-tiles.sh` (admins, timezones, elevation, pedestrian areas,
  and bounding circles; landmarks are currently left out because mainline's
  landmarks step produces tiles that route incorrectly).
- Staged serving with taps: `tools/oracle/serve-staged.sh`.
- Captures: `tools/oracle/capture.py` with the corpora in `tools/oracle/corpus`.
  Each case holds the request, the final response,
  and the Loki→Thor and Thor→Odin `Api` messages (raw and decoded).
  Captured data lives outside the repo;
  copy the cases a crate needs into that crate's `fixtures/` directory.

The Loki→Thor capture includes the parsed `options`,
so it is also the reference for the front stage (JSON → `options`).

## Match tolerances

"Matches mainline" means the following, per stage,
given the same input message at that boundary.

| Stage | Must match exactly | Tolerances |
|---|---|---|
| Front | Every `options` field mainline sets, including defaults it fills in | None |
| Loki | The set of candidate edges per location (graph id, side of street), and errors | `percent_along` within 1e-6; distances within 0.01 m; candidate order may differ only among equal distances (in practice every field matches, including reach, headings, and order) |
| Thor (path search) | Errors | Same edge sequence wherever costs are not tied. Otherwise the total cost must be within 0.1% of mainline's and never higher, with length and time within 0.5%. Alternates: same count, each meeting the same bounds. |
| Thor (trip building) | Every `trip` field, given the same edge path | Floating point values within a relative 1e-6 |
| Thor (map matching) | Errors, and every `trip`, response, and shape point correlation field, given the same match | As for Meili's results and trip building (floats within a relative 1e-6); where Meili's candidate order differs (see Meili), OSRM's `alternatives_count`, a node's zero-length edge, and the alternates may differ |
| Meili | Errors | Per match result, the same edge with `distance_along` within 1e-6, and the same segments per point, wherever scores don't tie; scores within a relative 1e-6. A candidate at a node may stand for the node with another of its edges (so its edge count, OSRM's `alternatives_count`, may differ), and alternates after the best may differ where the candidates' order decides which are removed as redundant. |
| Odin | Maneuver types, order, instruction strings, and verbal and banner instructions, given the same `trip` | Lengths and times within a relative 1e-6 |
| Tyr | Response JSON after parsing (key order is irrelevant), given the same `directions` | Floating point values within a relative 1e-6; encoded polylines must decode to the same coordinates at their precision |

When a difference is a mainline bug, document it next to the test that covers it,
and match mainline's behavior only if a client could depend on it.

## Extensions

Things Valinor answers that mainline doesn't.
Each has an option of its own, named `valinor_…` so that it can't be one of
mainline's or OSRM's, and changes nothing in a response that doesn't ask for it,
with two exceptions that a router has on by default:
control delays by movement (`valinor_control_delays`, below; a request turns them off for
itself with `"off"`), and [modelled congestion](#modelled-congestion), which has no option.
`RouterConfig::mainline()` is the config without the first, for holding the router to
mainline's answers (the mainline captures all run on it);
with it, and without a speed profile, nothing is modelled either.

| Option | Adds | Where |
|---|---|---|
| `valinor_leg_details` | `valinor_details` on each leg of an OSRM-format response: what the road is like along the leg, edge by edge (road class, use, cycle lane, toll, tunnel, bridge), and with `elevation_interval`, the leg's elevation | [osrm-leg-details.md](osrm-leg-details.md) |
| `costing_options.auto.valinor_control_delays` (experimental; a router's default is `"by_movement"`) | Auto costing charges traffic signals and stop signs a delay by approach and time of day, in time and cost, fitted on Seattle-area bus data. A request that names no mode (or one that can't be read) gets its router's default (`RouterConfig::control_delays`, `valinor-server --control-delays`): by movement unless the router is set otherwise, in the request's costing and its recostings alike, and `"off"` (or `false`) is mainline's costing whatever the default. `"by_movement"` (or `true`) charges each movement (straight, right, or left) its own delay, in place of the light penalty, the turn-angle time, and the turn costs there; `"straight_through"` charges every movement the straight-through delay in place of the light penalty, and keeps the turn-angle time and turn costs (bus turns are slower than a car's). The delays are the compiled-in table everywhere, except at nodes inside a `--speed-profile` region that carries its own `control_delays` (blended with the compiled-in table across the region's taper), and at nodes in tiles where a version 4 profile's grid has multipliers (the compiled-in table times the tile's multiplier, blended across tiles) | `valinor-sif`'s `control_delay` module (and `speed_profile`'s for regional tables and multipliers) |

The others are the server's rather than a request's, and are off unless the server is given them:

| Setting | Changes | Where |
|---|---|---|
| `valinor-server --speed-profile <path or URL>` (`ThorConfig::speed_profile`; experimental) | Auto costing takes the speeds an edge's tile lacks (predicted, constrained, and free flow) from a regional speed profile: per region, a time factor by row (the eight road classes, and from version 2 motorway ramps) and hour of a weekday, Saturday, and Sunday, which relaxes to the default speed across a taper outside the region. Version 1 files interpolate speed between hour centres; version 2 files are time-preserving (each hour's mean time is the hour's own, as `write-separated --time-preserving-profiles` bakes speeds). Speeds in tiles always win. A version 2 region may also carry its own table of control delays, which `valinor_control_delays` charges at nodes in the region in place of the compiled-in table (blended across the taper; the compiled-in table everywhere else). Path search in every direction, recosting, and map matching all use both. Version 4 files (the same regions, plus a run date) may also hold a grid of priors by 0.25° tile and district (see [traffic-priors-from-traces.md](traffic-priors-from-traces.md)); version 3 files, whose grid put trunk roads with motorways, are refused. Where the grid has a curve for an edge's curve region and class group, the grid's values apply and no region's do, blended over district centres (wrapping at the antimeridian) so that speed doesn't jump at a cell's border, and into what applies without the grid at the edge of the curve regions it covers; motorway ramps never take the grid. A motorway in a built-up place (an edge density of 6 or more) in a curve region with an arterial curve and no motorway curve takes the worst of the four arterial classes' values at its place, at every time, until something gives it numbers of its own (a motorway curve, a polygon region's motorway row, or live traffic on the edge). The grid's control multipliers scale the compiled-in delays, in place of a region's table. The file may be local or at an http(s) URL, and may be a pointer (`{"format": "valinor_speed_profile_pointer", "version": 1, "file": "2026-11-29.json"}`) naming a profile or a priors image beside it (see the next row) | `valinor-sif`'s `speed_profile` module (the file format, the grid's evaluation, and pointers), and `valinor-traffic speed-profile` (a converter from the bus fit) |
| `valinor-server --speed-profile <path or URL>` naming a priors image (experimental) | The profile may be a priors image: one version 4 grid file per 4° curve region, each with a rim of its neighbours' values, and a manifest, packed as one squashfs file (`priors.sqfs`, as `valinor-schedule-priors image` writes it; see [traffic-priors-from-schedules.md](traffic-priors-from-schedules.md)), or locally its unpacked directory. A pointer may name a packed image (`"file": "2026-12-11/priors.sqfs"`). The server reads a packed image in memory, gives every file every check a profile gets, and requires the files to fit together into one grid, which is what costing sees. The profile, whatever its kind, is read once, before the port opens: if it can't be fetched or fails a check, start-up fails, and there is no reload while running (a new one is rolled out by restarting the server; `--speed-profile-reload-secs` is gone). A server still set to reload, by that flag or by `SPEED_PROFILE_RELOAD_SECS`, fails to start and says why. Fetches have timeouts, a size limit (`--speed-profile-max-bytes`, which also bounds what an image's files come to together, unpacked), and no retries | `valinor-server`'s `profile_source` module, and `valinor-sif`'s `speed_profile::regional` |
| `valinor-server --control-scales <file>` (`ThorConfig::control_scales`; experimental) | With `valinor_control_delays` on, auto costing multiplies each controlled approach's table delay (the compiled-in table's, or a `--speed-profile` region's where one applies, or the compiled-in table's times the grid's multiplier where the grid has one) by the share of it the approach bears (by weekday or weekend and time slot; 1 for approaches the file doesn't list), in both modes, path search in every direction, recosting, and map matching. The file belongs to one tile build and the speeds written with it; start-up checks the build ID, the listed tiles' hashes, and every listed approach against the tiles, and fails on a mismatch. The speed profile never changes the tiles, so the check holds whichever profile is loaded | `valinor-sif`'s `control_scales` module (the file format), and `valinor-traffic control-scales` and `stamp-control-scales` (the estimate, and tying a file to its tiles) |
| `"costing": "auto_traffic"` (`Options.valinor_live_traffic`, field 1001, in a PBF request; with a traffic extract) | Auto costing with live traffic: live speeds, closures, and their annotations. Options from `costing_options.auto_traffic`, else `costing_options.auto`. Without a time the request leaves now (`"date_time": {"type": 0}`). Responses name the costing `auto`. Without a traffic extract it is `auto` exactly | [Live traffic](#live-traffic) |
| `LIVE_CLOSURE_WINDOW` (24 hours; a constant in `valinor-sif`, no option) | Live closures apply only to an `auto_traffic` request whose time (departure, or arrival for arrive-by) is within 24 hours of now, either way; the whole trip then keeps them. Outside it the request has no closures at all | [Live traffic](#live-traffic) |
| `valinor-server --traffic-max-age-secs <n>` (`RouterConfig::traffic_max_age_secs`, or `mjolnir.valinor_traffic_max_age_secs` in the config; with a traffic extract) | A traffic tile whose header's `last_update` is more than `n` seconds before the start of the latest request is ignored whole: its edges have no live speeds and no closures, and responses are what they would be without the tile. A tile that was never stamped (`last_update` of 0) is ignored too, so the option needs a writer that stamps every tile holding records each time it writes them (a tile with no records gives the same answer stamped or not; `valinor-live-traffic-conflate` stamps the tiles it writes or clears in each cycle); a stamp ahead of the router's clock counts as fresh. The server then checks the stamps every 30 s and logs when the newest goes past the maximum age and when it comes back (`valinor-server`'s `traffic_watch` module). The stamp is read again for every record (one aligned 64-bit load), so a tile goes stale, or comes back, without a restart. Mainline never reads `last_update`: it uses a traffic tile however old it is | `valinor-router`'s `tiles` module (`TileSets::with_traffic`), tested by `live_traffic_tests` |

## Known divergences from mainline

Deliberate differences, each documented next to the test that covers it.

| Behavior | Mainline 3.9.1 | Valinor | Why |
|---|---|---|---|
| Fractional levels (`kLevels` tagged values) | `decode_levels` divides by 10 for any positive precision, so 0.25 decodes as 2.5, and narrative uses that 10 as the decimal places ("Level 1.5000000000") | Decodes `value / 10^precision` (`Levels::ranges`, so Loki's level filter too), and narrative uses the level's decimal places ("Level 1.5", "Level 0.25") | Wrong floors break indoor routing and instructions; no client can depend on it. Tested against mainline's own decoding in `valhalla-graphtile`'s `section_oracle` and in `illuvatar`'s `trip.rs`. |
| Trace ends given as locations, closest to the end of an edge | `locations_from_shape` takes the side of the street from a segment that ends one past the end of the edge's shape: an out of bounds read, which varies between runs | Uses the edge's last segment | Undefined behavior can't be reproduced. The oracle test skips these sides (see `reads_past_end` in `valinor-loki`). |
| Order of locations that tie in Loki's search | Groups of locations in the same bin are ordered by the address of the bin's tile in memory | Ordered by tile ID | Addresses can't be reproduced. The order only matters through the reach cache when several locations visit the same edges. |
| OSRM approach voice alerts in miles | Passes kilometers to the alert, so a kilometer figure is announced as miles | Uses the request's units | A wrong spoken distance helps no one (Ferrostar plays these). |
| PBF response content type | `application/json` (the format is read after `options` is cleared) | `application/x-protobuf` | Clients decoding PBF need the right type. |
| Landmarks in tiles | `valhalla_add_landmarks` drops edge bins and bounding circles but keeps their header offsets | Landmarks are left out of builds; the reader rejects such tiles | See `tools/oracle/README.md`. |
| Out-of-range table reads in costing | Auto reads past `kSurfaceFactor` for impassable edges (which it never allows, but can cost as an origin or destination); bicycle reads past its speed penalty and surface factor tables for edges faster than 252 kph or with impassable surfaces | Uses the last entry (auto treats impassable like `kPath`) | The reads are undefined behavior with no value to match. Documented in `valinor-sif`'s `auto.rs` and `bicycle.rs`. |
| Two intermediate locations at one node | When two through or via locations in a row snap to the same node, the segment between them is empty and merged away, so both get the same edge index; `CopyLocations` takes an equal index for an unset one and fails with 499 "leg_shape_index not set for intermediate location" (4 of about 11,000 generated routes, all with two vias, such as `andorra-01959`) | Builds the trip, with both locations at the node's shape index and distance (`trip/leg.rs`); mainline's Odin and Tyr serve that trip | A client gets an error for a routable request. Tested by `builds_trips_with_two_vias_at_one_node`; the oracle tests count these cases apart. |
| Candidates at a node, and their order (map matching) | Candidate search walks edges in hash order (`std::unordered_set`), keeps the first candidate it finds at each node, and numbers each column's states in that order | Graph ID order | Hash order can't be reproduced. A node is the same candidate for routing whichever edge stands for it; the edge count (OSRM's `alternatives_count`) and, with alternates, which candidates are removed as redundant can differ. Counted apart by `valinor-meili`'s `oracle_tests`, which replay mainline's candidates to check the rest exactly. |
| A match at a node on another hierarchy level (map matching) | `FindMatchResult` reads the transitions of the route's node from whichever tile it last loaded (another tile's node at that index), and dereferences no tile when the next edge's tile is missing | Reads the node's own tile | Reading the wrong node helps no client. No oracle case reaches it; see `find_match_result` in `valinor-meili`. |
| Route shapes the edge walk can't follow (`edge_walk`, and `walk_or_snap` before it map matches) | `RouteMatcher::FormPath` fails on many of mainline's own route shapes. Its `check_shape` wants exactly an edge's shape points between its nodes, so it fails on a shape point repeated (or a node matched at the shape point before it, within `LL_EPSILON`, which puts the next edge's check a point out) and on a point partway along an edge (where legs are joined, or at a through or via location) | Where mainline's walk finds no path, the same greedy walk runs again with a lenient `check_shape` that first leaves out repeated points and points on the edge between its shape points (within `LL_EPSILON`). A shape mainline walks gets mainline's path and costs; one off the graph still fails with 443. A third cause (`followed_edges` per shape point, not per node) stays mainline's | Of the Seattle oracle corpus's routes, mainline's walk fails on 567 of 2,552 single legs that are paths on the graph and on 323 of 349 joined multi-leg shapes; the lenient walk gives the routes' own edges for 329 and 246 of them (see `tools/oracle/README.md`). Tested by `edge_walk_tests` in `valinor-thor`; the trace oracle tests count these cases apart, and each gives map matching's edges. |
| A traffic extract that doesn't fit the tiles | Not checked. An edge index beyond a traffic tile's edge count throws (the request fails), and a traffic tile smaller than its count says is read out of bounds | Opening compares each sampled traffic tile's edge count with its graph tile's and refuses a mismatch (`OpenError::TrafficMismatch`). After that, an edge beyond the count or the tile's size has no live record | A traffic extract made for another build would close and slow arbitrary roads; failing at startup is the readable failure. Tested by `extracts_for_other_tiles_are_refused` and `tile_refs_ignore_tiles_mainline_ignores_and_never_read_out_of_bounds`. |
| A traffic extract that can't be loaded | Logs a warning and serves without live traffic, whatever went wrong | `valinor-server` does the same only when the config's `mjolnir.traffic_extract` doesn't exist; one that exists and can't be opened, or any failure of `--traffic-extract`, stops the server | Mainline's default config names an extract that usually isn't there, so a missing one must not fail; a broken one should not pass for "no traffic". |
| Malformed live traffic records (a second breakpoint before the first) | The covered share of the edge wraps around in unsigned arithmetic, and the blended speed's conversion to an integer is undefined when out of range | The same wrapping share; a blend out of range saturates | Undefined behavior has no value to match. Counted apart in `select_speed_live_matches_mainline_get_speed`. |
| Reading a live traffic record | Each field is read from the shared map when it is used, so one speed selection can mix two states of a record | The record is copied once and decoded | A torn record is never right. No response can depend on it. |
| Who reads live traffic | Any costing, for any request with a time: live speeds, closures (motor costings), Loki's closure filtering and shape cuts (every costing, pedestrian and bicycle too), `speeds_faded` and `current_flow`, and verbose `/locate`'s `live_speed` (any request) | Only `auto_traffic` requests (see [Extensions](#extensions)). `auto` and every other costing get the responses of a router without a traffic extract | Live traffic is a paid feature. `live_traffic_tests` checks both sides: `auto_traffic` against mainline's `auto`, and everything else against a router without an extract. |
| `none` costing near a closed edge (`/locate` without a costing) | Its flow mask is always the default, so its locations never snap to closed edges, with or without a time | Its flow mask has no current flow: closed edges are candidates like any other | As above. |
| Live closures and the request's time | A closure applies to any request with a time and current flow, however far from now its time is | Only within 24 hours of now, either way (`LIVE_CLOSURE_WINDOW`) | Today's closure says nothing about next July; a planned trip shouldn't detour around it. |
| Control delays at signals and stop signs | A flat light penalty and OSRM's turn-angle time, in elapsed time only | A router charges `valinor_control_delays` by movement unless the request or the router says otherwise (see [Extensions](#extensions)); `RouterConfig::mainline()` and `"off"` are mainline's | Mainline's times through a city are well short of measured ones. Every mainline capture runs on `RouterConfig::mainline()`; `valinor-server`'s `a_request_that_names_no_mode_gets_the_routers_default_and_one_that_does_gets_its_own` covers the default. |
| Congestion without a live record | Unknown (0) everywhere live traffic has no record | A timed auto request gets the costing's own: what its speeds by time and control delays take off the default speed of an edge, or of the approach to a control (see [Modelled congestion](#modelled-congestion)); unknown where the costing has nothing to say | A route drawn by congestion should show what its time was computed from. With control delays off and no speeds by time, responses are mainline's (`valinor-server`'s `tests::congestion`). |
| Incidents | Read from incident tiles; `/locate` lists an edge's incidents when its record has the incidents bit | No incident tiles are read: trips have no incidents, and `/locate` writes an empty `incidents` list for such an edge | Out of scope. |
| `meili.grid.size` of 0, or above 46,000 | Accepted; with 0, every match fails, reading outside a grid of no cells, and above about 46,340 cell indexes overflow (undefined behavior) | A config error | Fails at startup instead of on every request; tested in `valinor-meili`'s `config` tests. |
