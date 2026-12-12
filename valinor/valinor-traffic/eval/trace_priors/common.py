"""Shared pieces of the trace-priors experiment: paths, the time and space keys, class groups,
periods, and loading `prep.py`'s session rows. Imported by the other scripts; not run on its own.

All data paths live in `CITIES` and `OUT` below (override the root with `$TRACE_PRIORS_DATA`
and the output directory with `$TRACE_PRIORS_OUT`).
"""
import os
import sys

import numpy as np
import pyarrow.parquet as pq

DATA = os.environ.get("TRACE_PRIORS_DATA", "/mnt/maps/cardinal/gtfsrt-traffic")
OUT = os.environ.get("TRACE_PRIORS_OUT", f"{DATA}/kcm/trace-priors")

# Per city: the `valinor-traffic passages` output on road segments, the time zone, and where
# each edge's default speed and position come from. King County has a per-edge CSV of the
# tiles' default speed (`base`) and position; Metro Transit has neither, so its segments are
# placed on their GTFS shapes (`shapes`, also King County's fallback).
CITIES = {
    "kcm": dict(
        passages=f"{DATA}/kcm/passages-road",
        edge_speeds=f"{DATA}/kcm/priors/priors-only-rhd/edge_speeds.csv",
        shapes=f"{DATA}/kcm/static/current/shapes.txt",
        tz="America/Los_Angeles",
    ),
    "mt": dict(
        passages=f"{DATA}/metro-transit/passages-road",
        edge_speeds=None,
        shapes=f"{DATA}/metro-transit/static-2026-10-18/shapes.txt",
        tz="America/Chicago",
    ),
}
MOTORWAY_CELLS = f"{DATA}/kcm/motorway-v4/motorway_cells.parquet"

DAY0 = "2026-09-07"  # a Monday: week = day // 7
HOLIDAY = "2026-11-11"  # Veterans Day, left out everywhere

# What the pipeline takes off a bus's dwell-removed time per scheduled stop, by stop kind
# (`valinor_traffic::stop_effects::StopSeconds::MEASURED`).
STOP_S = dict(mid_block=2.34, far_side=3.74, near_side=0.0, both=1.95, other=4.96)

CLASSES = ["Motorway", "Trunk", "Primary", "Secondary", "Tertiary", "Unclassified", "Residential", "ServiceOther"]
# Class groups of the design's class hierarchy, as the trial had them: trunk roads with motorways.
# `prep.py` stores them in each row, so the trial's results keep the grouping they were made with.
GROUP_OF = dict(Motorway=0, Trunk=0, Primary=1, Secondary=1, Tertiary=1, Unclassified=2, Residential=2, ServiceOther=2)
# Class groups of the Rust job and its files (`valinor_trace_report::ClassGroup`), which have trunk
# roads with the arterials: the grouping to read a Rust file's curves by.
FILE_GROUP_OF = dict(Motorway=0, Trunk=1, Primary=1, Secondary=1, Tertiary=1, Unclassified=2, Residential=2, ServiceOther=2)
GROUPS = ["motorway", "arterial", "local"]
ARTERIALS = [2, 3, 4]  # class codes of Primary, Secondary, Tertiary

TILE_DEG = 0.25
CELL_SPLIT = 4  # a cell (district) is one of 4 x 4 per tile


def tile_of(lon, lat):
    """The 0.25 degree routing tile ID (Valhalla level 2 numbering)."""
    col = np.floor((np.asarray(lon) + 180) / TILE_DEG).astype(np.int64)
    row = np.floor((np.asarray(lat) + 90) / TILE_DEG).astype(np.int64)
    return row * int(360 / TILE_DEG) + col


def cell_of(lon, lat):
    """tile * 16 + the 4 x 4 sub-square within it."""
    t = tile_of(lon, lat)
    fx = (np.asarray(lon) + 180) / TILE_DEG
    fy = (np.asarray(lat) + 90) / TILE_DEG
    sx = np.floor((fx - np.floor(fx)) * CELL_SPLIT).astype(np.int64)
    sy = np.floor((fy - np.floor(fy)) * CELL_SPLIT).astype(np.int64)
    return t * 16 + sy * CELL_SPLIT + sx


# Hours of week run 0 (Monday 00:00 local) to 167.
HOW = 168


def period_of(how, split=13, scheme="3"):
    """Depth period of each hour of week.

    scheme "3" (the design's three): 0 = weekday before `split` (the AM peak and the night
    before it), 1 = weekday from `split` (the PM peak and the evening), 2 = Saturday and Sunday.
    scheme "4": as "3" with weekday 10:00 to 14:59 as its own period 3 (midday).
    """
    how = np.asarray(how)
    dow, hour = how // 24, how % 24
    p = np.where(dow >= 5, 2, np.where(hour < split, 0, 1))
    if scheme == "4":
        p = np.where((dow < 5) & (hour >= 10) & (hour < 15), 3, p)
    return p.astype(np.int64)


N_PERIODS = {"3": 3, "4": 4}


def load_rows(city="kcm", path=None):
    """`prep.py`'s session rows as a dict of numpy columns."""
    t = pq.read_table(path or f"{OUT}/{city}/session_rows.parquet")
    return {n: t.column(n).to_numpy(zero_copy_only=False) for n in t.column_names}


class Tee:
    """Print to stdout and to `<OUT>/<city>/<name>.txt`."""

    def __init__(self, path):
        self.f = open(path, "w")

    def __call__(self, *a):
        s = " ".join(str(x) for x in a)
        print(s)
        self.f.write(s + "\n")
        self.f.flush()


def boot_ci(values, weights=None, draws=1000, seed=0):
    """95% bootstrap interval of a weighted mean over independent units (Poisson weights)."""
    values = np.asarray(values, float)
    w = np.ones_like(values) if weights is None else np.asarray(weights, float)
    rng = np.random.default_rng(seed)
    pw = rng.poisson(1.0, (draws, len(values))) * w
    m = (pw * values).sum(1) / np.maximum(pw.sum(1), 1e-12)
    return np.percentile(m, [2.5, 97.5])


def die(msg):
    sys.exit(msg)


def cube(unit, how, s, d, km, n_units):
    """Sum rows into [n_units, 168] arrays of running seconds, default seconds, and km."""
    idx = unit.astype(np.int64) * HOW + how.astype(np.int64)
    out = [np.bincount(idx, weights=w, minlength=n_units * HOW).reshape(n_units, HOW) for w in (s, d, km)]
    return out[0], out[1], out[2]


def arterial_rows(R):
    """Mask of car-like arterial rows: Primary, Secondary, Tertiary, not in a bus lane."""
    return np.isin(R["class_code"], ARTERIALS) & ~R["lane"].astype(bool)
