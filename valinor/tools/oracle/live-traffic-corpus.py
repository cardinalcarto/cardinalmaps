#!/usr/bin/env python3
"""Writes the live traffic corpus for the Andorra fixture tiles: scenarios and their requests.

A scenario is a set of live traffic records (see live-traffic-write.py for the fields)
and the requests to send to mainline while those records are in place.
live-traffic-capture.py takes the output of this script.

The edge ids, locations, and the route shape below were read off mainline 3.9.1 itself,
over valhalla-graphtile/fixtures/andorra-tiles.tar with all-zero traffic:
each route was requested, its shape passed to trace_attributes with
`shape_match: "edge_walk"` for `edges[].id`, and the midpoint of the chosen edge
passed to /locate with `verbose: true` to get the directed edge of the other direction.
They are only valid for that tile set.

Times relative to the capture are placeholders the capture script fills in:
    "@local+N"   the local time N minutes from now, in the corpus `zone`, as YYYY-MM-DDTHH:MM
    "@epoch+N"   the unix time N seconds from now, as a number

Usage: live-traffic-corpus.py > corpus.json
"""

import json
import sys

UNKNOWN = 127

# --- Routes (all auto unless a case says otherwise) ---

# "short": 606 m, 17 edges, within Andorra la Vella.
# Edge 0/3015/1025 (Baixada del Moli, 160 m, 30 kph) starts 94 m into the route;
# a 1.46 km detour exists. 0/3015/1147 is the same road in the other direction.
SHORT_FROM = (42.505, 1.515)
SHORT_TO = (42.505, 1.52)
SHORT_EDGE = "0/3015/1025"
SHORT_EDGE_REVERSE = "0/3015/1147"
# On the edge, 27% along it.
SHORT_EDGE_POINT = (42.50461, 1.515088)
# Shape of the zero-traffic route (precision 6), for trace_attributes and trace_route.
SHORT_SHAPE = (
    "cqhapAi`n{AvAb@nJ|Ar@FxA\\lCv@~BpAl@`@tAfAj@d@zCvC`CnC]_BCyAJ}BLeAA_BMmAq@gAkA}@qAUyAQcBg@sAq@mBwA"
    "{GiIoIeNwE{Iy@cC]}BKcCGoDEoGGsFKsDOoCg@mDcAsCqCyG{CuG_AqCo@yBkAcH[oBc@mCU_DMgDEuFFyEHqBJeCNwDtBkJ"
    "r@_Bv@}BVWT[P]Nc@Hc@`BoDvAiCfDiEfKwFy@s@a@kA{@gFqFyd@sAcU|HcAREp@K"
)

# "town": 8.1 km, 170 edges, Andorra la Vella to Encamp.
# Edge 0/3015/2586 (Vial de l'Obac, 304 m, 50 kph) is about 2 km in; the detour is 11.5 km in all.
# 0/3015/2666 is its other direction. 0/3015/2667 (315 m) follows it; 0/3015/2334 is that one's reverse.
TOWN_FROM = (42.5078, 1.5211)
TOWN_TO = (42.5355, 1.583)
TOWN_EDGE = "0/3015/2586"
TOWN_EDGE_REVERSE = "0/3015/2666"
TOWN_EDGE_POINT = (42.507359, 1.538663)
TOWN_NEXT_EDGE = "0/3015/2667"
TOWN_NEXT_EDGE_REVERSE = "0/3015/2334"
TOWN_NEXT_EDGE_POINT = (42.508119, 1.542837)

# "deadend": 10.5 km to Arinsal, up a valley with one road.
# Edge 0/3015/4523 (Carretera d'Erts, 469 m) has no detour; 0/3015/4489 is its other direction.
DEADEND_TO = (42.572, 1.4842)
DEADEND_EDGE = "0/3015/4523"
DEADEND_EDGE_REVERSE = "0/3015/4489"

# "cross": 33 km, 477 edges, 36 minutes, across the country.
# Edge 0/3015/3915 (the Envalira tunnel, 2,856 m, 80 kph) starts 29.3 km in, about 32 minutes
# after departure, so live speeds have faded by half when the route gets there.
# The detour is the pass road (39.4 km in all). 0/3015/4183 is the other direction.
# Edge 0/3015/3295 (CG-2, 510 m) is 18.4 km in.
CROSS_FROM = (42.4637, 1.4913)
CROSS_TO = (42.5425, 1.7333)
CROSS_TUNNEL = "0/3015/3915"
CROSS_TUNNEL_REVERSE = "0/3015/4183"
CROSS_MID_EDGE = "0/3015/3295"


def full(edge, encoded, **extra):
    """One speed over the whole edge, the way a typical feed writes it."""
    return {"edge": edge, "overall": encoded, "speed1": encoded, "speed2": UNKNOWN, "speed3": UNKNOWN,
            "breakpoint1": 255, **extra}


def closed(edge, **extra):
    return full(edge, 0, **extra)


def loc(point, **extra):
    return {"lat": point[0], "lon": point[1], **extra}


CURRENT = {"date_time": {"type": 0}}
ALLOW_CLOSURES = {"search_filter": {"exclude_closures": False}}


def route(a, b, costing="auto", **options):
    return {"action": "route", "request": {"locations": [loc(a), loc(b)], "costing": costing, **options}}


def route_locations(locations, costing="auto", **options):
    return {"action": "route", "request": {"locations": locations, "costing": costing, **options}}


def case(name, body, note=None):
    out = {"name": name, **body}
    if note:
        out["note"] = note
    return out


def time_matrix(prefix, a, b, **options):
    """The same route with every kind of time: none, current, depart at, arrive by, invariant."""
    cases = [
        case(f"{prefix}_no_date_time", route(a, b, **options)),
        case(f"{prefix}_current", route(a, b, **CURRENT, **options)),
    ]
    for minutes, label in ((0, "now"), (10, "plus_10"), (30, "plus_30"), (59, "plus_59"), (61, "plus_61"),
                           (120, "plus_120"), (-30, "minus_30")):
        cases.append(case(f"{prefix}_depart_{label}",
                          route(a, b, date_time={"type": 1, "value": f"@local{minutes:+d}"}, **options)))
    cases.append(case(f"{prefix}_arrive_plus_60",
                      route(a, b, date_time={"type": 2, "value": "@local+60"}, **options)))
    cases.append(case(f"{prefix}_invariant_now",
                      route(a, b, date_time={"type": 3, "value": "@local+0"}, **options)))
    return cases


def speed_types(prefix, a, b):
    return [
        case(f"{prefix}_speed_types_{label}",
             route(a, b, costing_options={"auto": {"speed_types": types}}, **CURRENT))
        for label, types in (("current", ["current"]), ("predicted", ["predicted"]),
                             ("freeflow_constrained", ["freeflow", "constrained"]), ("none", []))
    ]


ALL_ATTRIBUTES_NOTE = "no filters, so every attribute mainline enables by default is in the response"
# `include` turns every other attribute off, so these name what a traffic test wants to see.
TRAFFIC_FILTER = {"filters": {"action": "include", "attributes": [
    "edge.id", "edge.length", "edge.speed", "edge.speeds_faded", "edge.speeds_non_faded",
    "edge.begin_shape_index", "edge.end_shape_index", "shape",
    "shape_attributes.closure", "shape_attributes.congestion",
    "shape_attributes.time", "shape_attributes.length", "shape_attributes.speed", "incidents"]}}
# For routes: adds `closures` to OSRM legs and `annotation.congestion`.
ROUTE_TRAFFIC_FILTER = {"filters": {"action": "include", "attributes": [
    "shape_attributes.closure", "shape_attributes.congestion"]}}


def decode(polyline, precision=6):
    points, index, lat, lon = [], 0, 0, 0
    while index < len(polyline):
        for is_lon in (False, True):
            shift = result = 0
            while True:
                byte = ord(polyline[index]) - 63
                index += 1
                result |= (byte & 0x1F) << shift
                shift += 5
                if byte < 0x20:
                    break
            delta = ~(result >> 1) if result & 1 else result >> 1
            if is_lon:
                lon += delta
            else:
                lat += delta
        points.append((lat / 10**precision, lon / 10**precision))
    return points


def trace(action, shape_match, **options):
    return {"action": action, "request": {"encoded_polyline": SHORT_SHAPE, "costing": "auto",
                                          "shape_match": shape_match, **options}}


def timed_shape():
    """The short route's shape with a timestamp per point, 2 s apart, starting now."""
    return [{"lat": lat, "lon": lon, "time": f"@epoch{2 * i:+d}"} for i, (lat, lon) in enumerate(decode(SHORT_SHAPE))]


def trace_cases(prefix, full_set=True):
    """trace_attributes and trace_route over the short route's shape."""
    cases = [
        case(f"{prefix}_attributes_edge_walk_current", trace("trace_attributes", "edge_walk", **CURRENT),
             ALL_ATTRIBUTES_NOTE),
        case(f"{prefix}_attributes_edge_walk_filtered_current",
             trace("trace_attributes", "edge_walk", **TRAFFIC_FILTER, **CURRENT)),
    ]
    if not full_set:
        return cases
    points = len(decode(SHORT_SHAPE))
    cases += [
        case(f"{prefix}_attributes_edge_walk", trace("trace_attributes", "edge_walk"), ALL_ATTRIBUTES_NOTE),
        case(f"{prefix}_attributes_edge_walk_filtered", trace("trace_attributes", "edge_walk", **TRAFFIC_FILTER)),
        case(f"{prefix}_attributes_map_snap", trace("trace_attributes", "map_snap"), ALL_ATTRIBUTES_NOTE),
        case(f"{prefix}_attributes_map_snap_current", trace("trace_attributes", "map_snap", **CURRENT),
             ALL_ATTRIBUTES_NOTE),
        case(f"{prefix}_attributes_map_snap_filtered_current",
             trace("trace_attributes", "map_snap", **TRAFFIC_FILTER, **CURRENT)),
        case(f"{prefix}_attributes_edge_walk_filtered_depart_plus_30",
             trace("trace_attributes", "edge_walk", date_time={"type": 1, "value": "@local+30"}, **TRAFFIC_FILTER)),
        case(f"{prefix}_attributes_edge_walk_filtered_depart_plus_61",
             trace("trace_attributes", "edge_walk", date_time={"type": 1, "value": "@local+61"}, **TRAFFIC_FILTER)),
        case(f"{prefix}_attributes_map_snap_filtered_timestamps",
             {"action": "trace_attributes",
              "request": {"shape": timed_shape(), "costing": "auto", "shape_match": "map_snap",
                          "use_timestamps": True, **TRAFFIC_FILTER}},
             "shape[].time is unix seconds starting at the capture time"),
        case(f"{prefix}_attributes_edge_walk_filtered_durations",
             trace("trace_attributes", "edge_walk", begin_time="@epoch+0", durations=[2] * (points - 1),
                   use_timestamps=True, **TRAFFIC_FILTER)),
        case(f"{prefix}_trace_route_edge_walk", trace("trace_route", "edge_walk")),
        case(f"{prefix}_trace_route_edge_walk_current", trace("trace_route", "edge_walk", **CURRENT)),
        case(f"{prefix}_trace_route_map_snap", trace("trace_route", "map_snap")),
        case(f"{prefix}_trace_route_map_snap_current", trace("trace_route", "map_snap", **CURRENT)),
        case(f"{prefix}_trace_route_map_snap_timestamps",
             {"action": "trace_route",
              "request": {"shape": timed_shape(), "costing": "auto", "shape_match": "map_snap",
                          "use_timestamps": True}}),
        case(f"{prefix}_trace_route_edge_walk_osrm_filtered_current",
             trace("trace_route", "edge_walk", format="osrm", **ROUTE_TRAFFIC_FILTER, **CURRENT)),
    ]
    return cases


def locate(point, **options):
    return {"action": "locate", "request": {"locations": [loc(point, **options.pop("location", {}))],
                                            "verbose": True, **options}}


def locate_cases(prefix, point):
    return [
        case(f"{prefix}_locate", locate(point)),
        case(f"{prefix}_locate_allow_closures", locate(point, location=ALLOW_CLOSURES)),
        case(f"{prefix}_locate_auto_current", locate(point, costing="auto", **CURRENT)),
        case(f"{prefix}_locate_auto_current_allow_closures",
             locate(point, costing="auto", location=ALLOW_CLOSURES, **CURRENT)),
    ]


def partial_cases(prefix):
    """What every partial-record scenario asks, all over the short route."""
    a, b = SHORT_FROM, SHORT_TO
    return [
        case(f"{prefix}_no_date_time", route(a, b)),
        case(f"{prefix}_current", route(a, b, **CURRENT)),
        case(f"{prefix}_depart_plus_30", route(a, b, date_time={"type": 1, "value": "@local+30"})),
        case(f"{prefix}_depart_plus_61", route(a, b, date_time={"type": 1, "value": "@local+61"})),
        case(f"{prefix}_invariant_now", route(a, b, date_time={"type": 3, "value": "@local+0"})),
        case(f"{prefix}_ignore_closures_current",
             route(a, b, costing_options={"auto": {"ignore_closures": True}}, **CURRENT)),
        case(f"{prefix}_osrm_filtered_current", route(a, b, format="osrm", **ROUTE_TRAFFIC_FILTER, **CURRENT),
             "closures and annotation.congestion on the leg, if any"),
        case(f"{prefix}_osrm_filtered_ignore_closures_current",
             route(a, b, format="osrm", costing_options={"auto": {"ignore_closures": True}},
                   **ROUTE_TRAFFIC_FILTER, **CURRENT)),
        *trace_cases(prefix, full_set=False),
        case(f"{prefix}_locate", locate(SHORT_EDGE_POINT)),
        case(f"{prefix}_locate_auto_current", locate(SHORT_EDGE_POINT, costing="auto", **CURRENT)),
    ]


def scenarios():
    out = []

    def scenario(name, description, edges, cases, **extra):
        out.append({"name": name, "description": description, "edges": edges, **extra, "cases": cases})

    status = {"action": "status", "request": {"verbose": True}}
    ignore = {"costing_options": {"auto": {"ignore_closures": True}}}

    # --- No traffic ---
    scenario(
        "zero", "Every record zero: a traffic extract is loaded but holds no data.", [],
        [
            case("status_verbose", status),
            case("status", {"action": "status", "request": {}}),
            *time_matrix("short", SHORT_FROM, SHORT_TO),
            case("town_no_date_time", route(TOWN_FROM, TOWN_TO)),
            case("town_current", route(TOWN_FROM, TOWN_TO, **CURRENT)),
            case("short_bidirectional_current", route(SHORT_FROM, SHORT_TO, prioritize_bidirectional=True, **CURRENT)),
            *locate_cases("short_edge", SHORT_EDGE_POINT),
            *trace_cases("short", full_set=False),
        ],
    )

    # --- Congestion ---
    scenario(
        "short_slow_4",
        f"{SHORT_EDGE} (the short route's direction only) at 4 kph over its whole length: the route detours.",
        [full(SHORT_EDGE, 2)],
        [
            *time_matrix("short", SHORT_FROM, SHORT_TO),
            *speed_types("short", SHORT_FROM, SHORT_TO),
            case("short_bidirectional_current", route(SHORT_FROM, SHORT_TO, prioritize_bidirectional=True, **CURRENT),
                 "prioritize_bidirectional makes a timed request use bidirectional A*"),
            case("short_pbf_current", route(SHORT_FROM, SHORT_TO, format="pbf", **CURRENT)),
            case("short_reverse_current", route(SHORT_TO, SHORT_FROM, **CURRENT),
                 "the other direction of the road has no record"),
            *locate_cases("short_edge", SHORT_EDGE_POINT),
        ],
    )
    scenario(
        "short_slow_10",
        f"{SHORT_EDGE} at 10 kph over its whole length: the route keeps its path and takes longer.",
        [full(SHORT_EDGE, 5)],
        [
            *time_matrix("short", SHORT_FROM, SHORT_TO),
            *speed_types("short", SHORT_FROM, SHORT_TO),
            case("short_bidirectional_current", route(SHORT_FROM, SHORT_TO, prioritize_bidirectional=True, **CURRENT)),
            case("short_bicycle_current", route(SHORT_FROM, SHORT_TO, "bicycle", **CURRENT)),
            case("short_osrm_filtered_current", route(SHORT_FROM, SHORT_TO, format="osrm", **ROUTE_TRAFFIC_FILTER, **CURRENT)),
            case("status_verbose", status),
            *locate_cases("short_edge", SHORT_EDGE_POINT),
            *trace_cases("short"),
        ],
    )
    scenario(
        "short_fast",
        f"{SHORT_EDGE} at 120 kph (faster than its 30 kph) with congestion 1, and has_incidents set "
        "although there is no incident tile.",
        [full(SHORT_EDGE, 60, congestion1=1, has_incidents=1)],
        [
            case("short_no_date_time", route(SHORT_FROM, SHORT_TO)),
            case("short_current", route(SHORT_FROM, SHORT_TO, **CURRENT)),
            case("short_depart_plus_30", route(SHORT_FROM, SHORT_TO, date_time={"type": 1, "value": "@local+30"})),
            case("short_osrm_filtered_current", route(SHORT_FROM, SHORT_TO, format="osrm", **ROUTE_TRAFFIC_FILTER, **CURRENT)),
            *trace_cases("short", full_set=False),
            case("short_edge_locate", locate(SHORT_EDGE_POINT)),
        ],
        last_update=1796000000,
    )
    scenario(
        "town_slow_4",
        f"{TOWN_EDGE} (the town route's direction only) at 4 kph: the route detours through Escaldes.",
        [full(TOWN_EDGE, 2)],
        [
            case("town_no_date_time", route(TOWN_FROM, TOWN_TO)),
            case("town_current", route(TOWN_FROM, TOWN_TO, **CURRENT)),
            case("town_depart_plus_30", route(TOWN_FROM, TOWN_TO, date_time={"type": 1, "value": "@local+30"})),
            case("town_depart_plus_59", route(TOWN_FROM, TOWN_TO, date_time={"type": 1, "value": "@local+59"})),
            case("town_depart_plus_61", route(TOWN_FROM, TOWN_TO, date_time={"type": 1, "value": "@local+61"})),
            case("town_arrive_plus_60", route(TOWN_FROM, TOWN_TO, date_time={"type": 2, "value": "@local+60"})),
            case("town_invariant_now", route(TOWN_FROM, TOWN_TO, date_time={"type": 3, "value": "@local+0"})),
            case("town_alternates_current", route(TOWN_FROM, TOWN_TO, alternates=2, **CURRENT)),
            case("town_alternates_no_date_time", route(TOWN_FROM, TOWN_TO, alternates=2)),
            case("town_bidirectional_current", route(TOWN_FROM, TOWN_TO, prioritize_bidirectional=True, **CURRENT)),
        ],
    )
    scenario(
        "town_slow_10",
        f"{TOWN_EDGE} at 10 kph: the town route keeps its path and takes longer.",
        [full(TOWN_EDGE, 5)],
        [
            case("town_no_date_time", route(TOWN_FROM, TOWN_TO)),
            case("town_current", route(TOWN_FROM, TOWN_TO, **CURRENT)),
            case("town_depart_plus_30", route(TOWN_FROM, TOWN_TO, date_time={"type": 1, "value": "@local+30"})),
            case("town_depart_plus_59", route(TOWN_FROM, TOWN_TO, date_time={"type": 1, "value": "@local+59"})),
            case("town_depart_plus_61", route(TOWN_FROM, TOWN_TO, date_time={"type": 1, "value": "@local+61"})),
            case("town_arrive_plus_60", route(TOWN_FROM, TOWN_TO, date_time={"type": 2, "value": "@local+60"})),
            case("town_speed_types_none", route(TOWN_FROM, TOWN_TO, costing_options={"auto": {"speed_types": []}}, **CURRENT)),
            case("town_bidirectional_current", route(TOWN_FROM, TOWN_TO, prioritize_bidirectional=True, **CURRENT)),
        ],
    )

    # --- Closures ---
    def closure_options(prefix, a, b):
        both = [loc(a, **ALLOW_CLOSURES), loc(b, **ALLOW_CLOSURES)]
        return [
            case(f"{prefix}_ignore_closures_current", route(a, b, **ignore, **CURRENT)),
            case(f"{prefix}_ignore_closures_no_date_time", route(a, b, **ignore)),
            case(f"{prefix}_allow_closures_origin_current",
                 route_locations([loc(a, **ALLOW_CLOSURES), loc(b)], **CURRENT)),
            case(f"{prefix}_allow_closures_destination_current",
                 route_locations([loc(a), loc(b, **ALLOW_CLOSURES)], **CURRENT)),
            case(f"{prefix}_allow_closures_both_current", route_locations(both, **CURRENT)),
            case(f"{prefix}_exclude_closures_true_both_current",
                 route_locations([loc(a, search_filter={"exclude_closures": True}),
                                  loc(b, search_filter={"exclude_closures": True})], **CURRENT)),
            case(f"{prefix}_error_143_current", route_locations([loc(a, **ALLOW_CLOSURES), loc(b)], **ignore, **CURRENT),
                 "ignore_closures with a search_filter.exclude_closures is error 143"),
            case(f"{prefix}_error_143_exclude_true", route_locations(
                [loc(a), loc(b, search_filter={"exclude_closures": True})], **ignore)),
            case(f"{prefix}_closure_factor_1_allow_closures_current",
                 route_locations(both, costing_options={"auto": {"closure_factor": 1}}, **CURRENT)),
            case(f"{prefix}_closure_factor_10_allow_closures_current",
                 route_locations(both, costing_options={"auto": {"closure_factor": 10}}, **CURRENT)),
            case(f"{prefix}_closure_factor_10_current",
                 route(a, b, costing_options={"auto": {"closure_factor": 10}}, **CURRENT)),
            case(f"{prefix}_pedestrian_current", route(a, b, "pedestrian", **CURRENT)),
            case(f"{prefix}_bicycle_current", route(a, b, "bicycle", **CURRENT)),
            case(f"{prefix}_osrm_current", route(a, b, format="osrm", **CURRENT)),
            case(f"{prefix}_osrm_filtered_current", route(a, b, format="osrm", **ROUTE_TRAFFIC_FILTER, **CURRENT)),
            case(f"{prefix}_osrm_filtered_ignore_closures_current",
                 route(a, b, format="osrm", **ROUTE_TRAFFIC_FILTER, **ignore, **CURRENT),
                 "the route runs through the closure, so the leg has `closures`"),
            case(f"{prefix}_filtered_ignore_closures_current", route(a, b, **ROUTE_TRAFFIC_FILTER, **ignore, **CURRENT)),
            case(f"{prefix}_bidirectional_current", route(a, b, prioritize_bidirectional=True, **CURRENT)),
        ]

    def on_closed_edge(prefix, a, point, b, other_point=None):
        """Origin, destination, and a through location on a closed edge."""
        cases = [
            case(f"{prefix}_origin_on_closed_no_date_time", route(point, b)),
            case(f"{prefix}_origin_on_closed_current", route(point, b, **CURRENT)),
            case(f"{prefix}_origin_on_closed_allow_closures_current",
                 route_locations([loc(point, **ALLOW_CLOSURES), loc(b)], **CURRENT)),
            case(f"{prefix}_origin_on_closed_ignore_closures_current", route(point, b, **ignore, **CURRENT)),
            case(f"{prefix}_origin_on_closed_depart_plus_61",
                 route(point, b, date_time={"type": 1, "value": "@local+61"})),
            case(f"{prefix}_destination_on_closed_no_date_time", route(a, point)),
            case(f"{prefix}_destination_on_closed_current", route(a, point, **CURRENT)),
            case(f"{prefix}_destination_on_closed_allow_closures_current",
                 route_locations([loc(a), loc(point, **ALLOW_CLOSURES)], **CURRENT)),
            case(f"{prefix}_destination_on_closed_allow_closures_both_current",
                 route_locations([loc(a, **ALLOW_CLOSURES), loc(point, **ALLOW_CLOSURES)], **CURRENT)),
            case(f"{prefix}_destination_on_closed_ignore_closures_current", route(a, point, **ignore, **CURRENT)),
            case(f"{prefix}_destination_on_closed_arrive_plus_60",
                 route(a, point, date_time={"type": 2, "value": "@local+60"})),
            case(f"{prefix}_through_on_closed_current",
                 route_locations([loc(a), loc(point, type="through"), loc(b)], **CURRENT)),
            case(f"{prefix}_through_on_closed_allow_closures_current",
                 route_locations([loc(a), loc(point, type="through", **ALLOW_CLOSURES), loc(b)], **CURRENT)),
            case(f"{prefix}_through_on_closed_ignore_closures_current",
                 route_locations([loc(a), loc(point, type="through"), loc(b)], **ignore, **CURRENT)),
            case(f"{prefix}_via_on_closed_current",
                 route_locations([loc(a), loc(point, type="via"), loc(b)], **CURRENT)),
            case(f"{prefix}_break_on_closed_current",
                 route_locations([loc(a), loc(point), loc(b)], **CURRENT)),
            case(f"{prefix}_break_on_closed_no_date_time", route_locations([loc(a), loc(point), loc(b)])),
        ]
        if other_point:
            cases += [
                case(f"{prefix}_both_on_closed_current", route(point, other_point, **CURRENT)),
                case(f"{prefix}_both_on_closed_no_date_time", route(point, other_point)),
                case(f"{prefix}_both_on_closed_allow_closures_current",
                     route_locations([loc(point, **ALLOW_CLOSURES), loc(other_point, **ALLOW_CLOSURES)], **CURRENT)),
                case(f"{prefix}_both_on_closed_ignore_closures_current", route(point, other_point, **ignore, **CURRENT)),
            ]
        return cases

    scenario(
        "short_closed",
        f"{SHORT_EDGE} closed (overall speed 0, breakpoint1 255), in the short route's direction only.",
        [closed(SHORT_EDGE)],
        [
            *time_matrix("short", SHORT_FROM, SHORT_TO),
            *speed_types("short", SHORT_FROM, SHORT_TO),
            *closure_options("short", SHORT_FROM, SHORT_TO),
            case("short_reverse_current", route(SHORT_TO, SHORT_FROM, **CURRENT),
                 "the other direction of the road is open"),
            *locate_cases("short_edge", SHORT_EDGE_POINT),
            *trace_cases("short"),
        ],
    )
    scenario(
        "short_closed_both",
        f"{SHORT_EDGE} and {SHORT_EDGE_REVERSE} closed: both directions of the road.",
        [closed(SHORT_EDGE), closed(SHORT_EDGE_REVERSE)],
        [
            case("short_no_date_time", route(SHORT_FROM, SHORT_TO)),
            case("short_current", route(SHORT_FROM, SHORT_TO, **CURRENT)),
            case("short_depart_plus_61", route(SHORT_FROM, SHORT_TO, date_time={"type": 1, "value": "@local+61"})),
            case("short_reverse_current", route(SHORT_TO, SHORT_FROM, **CURRENT)),
            case("short_ignore_closures_current", route(SHORT_FROM, SHORT_TO, **ignore, **CURRENT)),
            *on_closed_edge("short", SHORT_FROM, SHORT_EDGE_POINT, SHORT_TO),
            case("short_pedestrian_origin_on_closed_current", route(SHORT_EDGE_POINT, SHORT_TO, "pedestrian", **CURRENT)),
            case("short_bicycle_origin_on_closed_current", route(SHORT_EDGE_POINT, SHORT_TO, "bicycle", **CURRENT)),
            *locate_cases("short_edge", SHORT_EDGE_POINT),
            case("short_edge_locate_pedestrian_current", locate(SHORT_EDGE_POINT, costing="pedestrian", **CURRENT)),
            case("short_attributes_map_snap_filtered_current",
                 trace("trace_attributes", "map_snap", **TRAFFIC_FILTER, **CURRENT)),
            case("short_attributes_edge_walk_filtered_current",
                 trace("trace_attributes", "edge_walk", **TRAFFIC_FILTER, **CURRENT)),
            case("short_trace_route_map_snap_current", trace("trace_route", "map_snap", **CURRENT)),
        ],
    )
    scenario(
        "town_closed",
        f"{TOWN_EDGE} closed, in the town route's direction only.",
        [closed(TOWN_EDGE)],
        [
            case("town_no_date_time", route(TOWN_FROM, TOWN_TO)),
            case("town_current", route(TOWN_FROM, TOWN_TO, **CURRENT)),
            case("town_depart_plus_61", route(TOWN_FROM, TOWN_TO, date_time={"type": 1, "value": "@local+61"})),
            case("town_depart_plus_120", route(TOWN_FROM, TOWN_TO, date_time={"type": 1, "value": "@local+120"})),
            case("town_arrive_plus_60", route(TOWN_FROM, TOWN_TO, date_time={"type": 2, "value": "@local+60"})),
            case("town_invariant_now", route(TOWN_FROM, TOWN_TO, date_time={"type": 3, "value": "@local+0"})),
            case("town_ignore_closures_current", route(TOWN_FROM, TOWN_TO, **ignore, **CURRENT)),
            case("town_alternates_current", route(TOWN_FROM, TOWN_TO, alternates=2, **CURRENT)),
            case("town_osrm_filtered_ignore_closures_current",
                 route(TOWN_FROM, TOWN_TO, format="osrm", **ROUTE_TRAFFIC_FILTER, **ignore, **CURRENT)),
            case("town_origin_on_closed_current", route(TOWN_EDGE_POINT, TOWN_TO, **CURRENT),
                 "the other direction of the road is open"),
            case("town_destination_on_closed_current", route(TOWN_FROM, TOWN_EDGE_POINT, **CURRENT)),
            case("town_edge_locate", locate(TOWN_EDGE_POINT)),
        ],
    )
    scenario(
        "town_closed_both",
        f"{TOWN_EDGE}, {TOWN_EDGE_REVERSE}, {TOWN_NEXT_EDGE} and {TOWN_NEXT_EDGE_REVERSE} closed: "
        "both directions of two consecutive stretches of the town route.",
        [closed(TOWN_EDGE), closed(TOWN_EDGE_REVERSE), closed(TOWN_NEXT_EDGE), closed(TOWN_NEXT_EDGE_REVERSE)],
        [
            case("town_no_date_time", route(TOWN_FROM, TOWN_TO)),
            case("town_current", route(TOWN_FROM, TOWN_TO, **CURRENT)),
            *on_closed_edge("town", TOWN_FROM, TOWN_EDGE_POINT, TOWN_TO, TOWN_NEXT_EDGE_POINT),
            *locate_cases("town_edge", TOWN_EDGE_POINT),
        ],
    )
    scenario(
        "deadend_closed",
        f"{DEADEND_EDGE} closed: the only road up the valley, in the direction of travel.",
        [closed(DEADEND_EDGE)],
        [
            case("deadend_no_date_time", route(TOWN_FROM, DEADEND_TO)),
            case("deadend_current", route(TOWN_FROM, DEADEND_TO, **CURRENT)),
            case("deadend_depart_plus_61", route(TOWN_FROM, DEADEND_TO, date_time={"type": 1, "value": "@local+61"})),
            case("deadend_arrive_plus_60", route(TOWN_FROM, DEADEND_TO, date_time={"type": 2, "value": "@local+60"})),
            case("deadend_invariant_now", route(TOWN_FROM, DEADEND_TO, date_time={"type": 3, "value": "@local+0"})),
            case("deadend_ignore_closures_current", route(TOWN_FROM, DEADEND_TO, **ignore, **CURRENT)),
            case("deadend_allow_closures_both_current",
                 route_locations([loc(TOWN_FROM, **ALLOW_CLOSURES), loc(DEADEND_TO, **ALLOW_CLOSURES)], **CURRENT)),
            case("deadend_bidirectional_current", route(TOWN_FROM, DEADEND_TO, prioritize_bidirectional=True, **CURRENT)),
            case("deadend_osrm_current", route(TOWN_FROM, DEADEND_TO, format="osrm", **CURRENT)),
            case("deadend_reverse_current", route(DEADEND_TO, TOWN_FROM, **CURRENT),
                 "down the valley, on the open direction"),
        ],
    )
    scenario(
        "deadend_closed_both",
        f"{DEADEND_EDGE} and {DEADEND_EDGE_REVERSE} closed: the only road up the valley, both directions.",
        [closed(DEADEND_EDGE), closed(DEADEND_EDGE_REVERSE)],
        [
            case("deadend_no_date_time", route(TOWN_FROM, DEADEND_TO)),
            case("deadend_current", route(TOWN_FROM, DEADEND_TO, **CURRENT)),
            case("deadend_reverse_current", route(DEADEND_TO, TOWN_FROM, **CURRENT)),
            case("deadend_reverse_ignore_closures_current", route(DEADEND_TO, TOWN_FROM, **ignore, **CURRENT)),
            case("deadend_pedestrian_current", route(TOWN_FROM, DEADEND_TO, "pedestrian", directions_type="none", **CURRENT)),
        ],
    )

    # --- Partial and odd records, all on the short route's edge ---
    partial = [
        ("partial_coverage",
         "First 128/255 of the edge at 10 kph, the rest unknown: the live speed is blended with the edge's speed.",
         {"overall": 5, "speed1": 5, "speed2": UNKNOWN, "speed3": UNKNOWN, "breakpoint1": 128}),
        ("partial_first_unknown",
         "First 100/255 unknown, the rest (breakpoint2 255) at 10 kph, overall 10 kph.",
         {"overall": 5, "speed1": UNKNOWN, "speed2": 5, "speed3": UNKNOWN, "breakpoint1": 100, "breakpoint2": 255}),
        ("two_segments",
         "8 kph up to 100/255 and 24 kph from there to the end (breakpoint2 255), overall 16 kph.",
         {"overall": 8, "speed1": 4, "speed2": 12, "speed3": UNKNOWN, "breakpoint1": 100, "breakpoint2": 255,
          "congestion1": 40, "congestion2": 5}),
        ("three_segments",
         "10, 20 and 40 kph with breakpoints 80 and 170, overall 20 kph, congestion 50, 30, 10.",
         {"overall": 10, "speed1": 5, "speed2": 10, "speed3": 20, "breakpoint1": 80, "breakpoint2": 170,
          "congestion1": 50, "congestion2": 30, "congestion3": 10}),
        ("closed_subsegment",
         "Three segments with the middle one (100/255 to 200/255) at speed 0; overall 20 kph, valid and nonzero.",
         {"overall": 10, "speed1": 10, "speed2": 0, "speed3": 10, "breakpoint1": 100, "breakpoint2": 200}),
        ("congestion_63_subsegment",
         "Three segments at 20 kph with congestion 63 on the middle one (which mainline reads as closed).",
         {"overall": 10, "speed1": 10, "speed2": 10, "speed3": 10, "breakpoint1": 100, "breakpoint2": 200,
          "congestion1": 1, "congestion2": 63, "congestion3": 1}),
        ("first_subsegment_closed",
         "Whole edge in one segment (breakpoint1 255) with speed1 0 but overall 20 kph.",
         {"overall": 10, "speed1": 0, "speed2": UNKNOWN, "speed3": UNKNOWN, "breakpoint1": 255}),
        ("overall_unknown",
         "Overall speed unknown (127) with all three segments at 10 kph: the record is not valid.",
         {"overall": UNKNOWN, "speed1": 5, "speed2": 5, "speed3": 5, "breakpoint1": 100, "breakpoint2": 200,
          "congestion1": 63}),
        ("breakpoint_zero",
         "breakpoint1 0 with overall and segment speeds at 4 kph: the record is not valid.",
         {"overall": 2, "speed1": 2, "speed2": 2, "speed3": 2, "breakpoint1": 0, "breakpoint2": 200,
          "congestion1": 63, "congestion2": 63, "congestion3": 63}),
        ("breakpoint_zero_overall_zero",
         "breakpoint1 0 with overall speed 0: not a closure, since the record is not valid.",
         {"overall": 0, "speed1": 0, "speed2": 0, "speed3": 0, "breakpoint1": 0, "breakpoint2": 255}),
        ("closed_partial_breakpoint",
         "Overall speed 0 with breakpoint1 100: closed, whatever the breakpoint, as long as it is not 0.",
         {"overall": 0, "speed1": 0, "speed2": UNKNOWN, "speed3": UNKNOWN, "breakpoint1": 100}),
    ]
    for name, description, record in partial:
        scenario(name, f"{SHORT_EDGE}: {description}", [{"edge": SHORT_EDGE, **record}], partial_cases("short"))

    # --- A long route: live speeds fade with time along it ---
    quiet = {"directions_type": "none"}
    scenario(
        "cross_tunnel_slow",
        f"{CROSS_TUNNEL} (the tunnel, 32 minutes into the cross route) at 10 kph.",
        [full(CROSS_TUNNEL, 5)],
        [
            case("cross_no_date_time", route(CROSS_FROM, CROSS_TO, **quiet)),
            case("cross_current", route(CROSS_FROM, CROSS_TO, **quiet, **CURRENT),
                 "the live speed counts for about half by the time the route reaches the tunnel"),
            case("cross_current_with_directions", route(CROSS_FROM, CROSS_TO, **CURRENT)),
            case("cross_depart_plus_10", route(CROSS_FROM, CROSS_TO, date_time={"type": 1, "value": "@local+10"}, **quiet)),
            case("cross_depart_plus_30", route(CROSS_FROM, CROSS_TO, date_time={"type": 1, "value": "@local+30"}, **quiet),
                 "the tunnel is reached more than an hour from now"),
            case("cross_depart_plus_61", route(CROSS_FROM, CROSS_TO, date_time={"type": 1, "value": "@local+61"}, **quiet)),
            case("cross_depart_minus_30", route(CROSS_FROM, CROSS_TO, date_time={"type": 1, "value": "@local-30"}, **quiet)),
            case("cross_arrive_plus_60", route(CROSS_FROM, CROSS_TO, date_time={"type": 2, "value": "@local+60"}, **quiet)),
            case("cross_arrive_plus_30", route(CROSS_FROM, CROSS_TO, date_time={"type": 2, "value": "@local+30"}, **quiet),
                 "arriving before a departure now could: the departure is in the past"),
            case("cross_invariant_now", route(CROSS_FROM, CROSS_TO, date_time={"type": 3, "value": "@local+0"}, **quiet)),
            case("cross_bidirectional_current", route(CROSS_FROM, CROSS_TO, prioritize_bidirectional=True, **quiet, **CURRENT)),
            case("cross_tunnel_only_current", route((42.5395, 1.6965), CROSS_TO, **quiet, **CURRENT),
                 "starts just before the tunnel, so the live speed counts in full"),
            case("cross_tunnel_only_depart_plus_30",
                 route((42.5395, 1.6965), CROSS_TO, date_time={"type": 1, "value": "@local+30"}, **quiet),
                 "the live speed counts for half"),
            case("cross_tunnel_only_osrm_filtered_depart_plus_30",
                 route((42.5395, 1.6965), CROSS_TO, format="osrm", date_time={"type": 1, "value": "@local+30"},
                       **ROUTE_TRAFFIC_FILTER)),
        ],
    )
    scenario(
        "cross_tunnel_closed",
        f"{CROSS_TUNNEL} and {CROSS_TUNNEL_REVERSE} closed: the tunnel, both directions; the pass road is the detour.",
        [closed(CROSS_TUNNEL), closed(CROSS_TUNNEL_REVERSE)],
        [
            case("cross_no_date_time", route(CROSS_FROM, CROSS_TO, **quiet)),
            case("cross_current", route(CROSS_FROM, CROSS_TO, **quiet, **CURRENT)),
            case("cross_depart_plus_61", route(CROSS_FROM, CROSS_TO, date_time={"type": 1, "value": "@local+61"}, **quiet),
                 "live speeds have faded out; is the closure still honored?"),
            case("cross_depart_plus_120", route(CROSS_FROM, CROSS_TO, date_time={"type": 1, "value": "@local+120"}, **quiet)),
            case("cross_arrive_plus_60", route(CROSS_FROM, CROSS_TO, date_time={"type": 2, "value": "@local+60"}, **quiet)),
            case("cross_invariant_now", route(CROSS_FROM, CROSS_TO, date_time={"type": 3, "value": "@local+0"}, **quiet)),
            case("cross_ignore_closures_current", route(CROSS_FROM, CROSS_TO, **ignore, **quiet, **CURRENT)),
            case("cross_bidirectional_current", route(CROSS_FROM, CROSS_TO, prioritize_bidirectional=True, **quiet, **CURRENT)),
            case("cross_reverse_current", route(CROSS_TO, CROSS_FROM, **quiet, **CURRENT)),
        ],
    )
    scenario(
        "cross_mixed",
        f"Several records at once: {CROSS_MID_EDGE} at 10 kph, the tunnel {CROSS_TUNNEL} at 20 kph over its "
        f"first half, {TOWN_EDGE} closed and {SHORT_EDGE} at 4 kph.",
        [full(CROSS_MID_EDGE, 5),
         {"edge": CROSS_TUNNEL, "overall": 10, "speed1": 10, "speed2": UNKNOWN, "speed3": UNKNOWN, "breakpoint1": 128},
         closed(TOWN_EDGE), full(SHORT_EDGE, 2)],
        [
            case("cross_no_date_time", route(CROSS_FROM, CROSS_TO, **quiet)),
            case("cross_current", route(CROSS_FROM, CROSS_TO, **quiet, **CURRENT)),
            case("cross_depart_plus_30", route(CROSS_FROM, CROSS_TO, date_time={"type": 1, "value": "@local+30"}, **quiet)),
            case("cross_depart_plus_61", route(CROSS_FROM, CROSS_TO, date_time={"type": 1, "value": "@local+61"}, **quiet)),
            case("town_current", route(TOWN_FROM, TOWN_TO, **quiet, **CURRENT)),
            case("short_current", route(SHORT_FROM, SHORT_TO, **CURRENT)),
            case("three_legs_current",
                 route_locations([loc(SHORT_FROM), loc(SHORT_TO), loc(TOWN_TO), loc(CROSS_TO)], **quiet, **CURRENT),
                 "later legs start later, so live speeds have faded more on them"),
            case("status_verbose", status),
        ],
    )
    return out


def main() -> None:
    corpus = {
        "zone": "Europe/Andorra",
        # The capture script checks on this edge that the server sees in-place updates.
        "probe": {"edge": SHORT_EDGE, "point": list(SHORT_EDGE_POINT)},
        "scenarios": scenarios(),
    }
    names = [s["name"] for s in corpus["scenarios"]]
    assert len(names) == len(set(names)), "duplicate scenario name"
    for s in corpus["scenarios"]:
        cases = [c["name"] for c in s["cases"]]
        duplicates = {name for name in cases if cases.count(name) > 1}
        assert not duplicates, f"duplicate cases in {s['name']}: {duplicates}"
    json.dump(corpus, sys.stdout, indent=1)
    sys.stdout.write("\n")
    total = sum(len(s["cases"]) for s in corpus["scenarios"])
    print(f"{len(names)} scenarios, {total} cases", file=sys.stderr)


if __name__ == "__main__":
    main()
