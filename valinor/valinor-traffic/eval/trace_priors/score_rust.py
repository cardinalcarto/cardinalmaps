"""Scores `valinor-trace-priors` priors files on held-out weeks of the bus trial, as the trial
scored its own method, to compare the Rust job with the trial's headline numbers.

The job was run (see the crate's README) on the stored rows of one parity of the trial's weeks
(`bus_trial_rows` with `even` or `odd`); this scores its file against the other parity's
session rows, per arterial unit and hour of week, with the trial's error: relative RMS of the
predicted pace against the held-out hour's pace (sum of running seconds over sum of default
seconds), the held-out data's own sampling variance (from two random halves of its sessions)
subtracted, units weighted equally, both folds averaged per unit.

Predictors, from the file: `region` (the curve region's values), `tile` (the tile's, else the
region's), `district` (the district's, else the tile's, else the region's), each on the region's
curve.

Units scored, as in the trial: tiles and arterial classes with >= 2000 km in both halves, hours
with >= 20 km held out (`learn.py`); districts and arterial classes in tiles with >= 2 districts,
hours with >= 10 km held out (`district.py`).

Trunk roads are not scored. The trial's arterials were primary, secondary, and tertiary roads
(`ARTERIALS`), and this compares with the trial's numbers, so the trunk values a Rust file holds
(in the arterial group, under its curve) are not evaluated here.

Usage: score_rust.py FILE_TRAINED_ON_EVEN FILE_TRAINED_ON_ODD
"""
import json
import sys

import numpy as np

from common import ARTERIALS, CLASSES, FILE_GROUP_OF, GROUPS, HOW, OUT, arterial_rows, load_rows

# Class code to the group a Rust file keys its curves by.
GROUP = {code: GROUPS[FILE_GROUP_OF[name]] for code, name in enumerate(CLASSES)}
CLASS = ["motorway", "trunk", "primary", "secondary", "tertiary", "unclassified",
         "residential", "service_other"]


def region_of(tile):
    row, col = tile // 1440, tile % 1440
    return (row // 16) * 90 + col // 16


def period(h):
    """Sunday-based hour of week to 0 (weekday AM), 1 (weekday PM), 2 (weekend)."""
    day, hour = h // 24, h % 24
    if day in (0, 6):
        return 2
    return 0 if hour < 13 else 1


class Priors:
    def __init__(self, path):
        g = json.load(open(path))["grid"]
        self.curves = {(c["region"], c["group"]): np.array(c["hours"]) for c in g["curves"]}
        self.regions = {(r["region"], r["class"]): r for r in g["regions"]}
        self.cells = {(c["tile"], c.get("district"), c["class"]): c for c in g.get("cells", [])}

    def predict(self, tile, district, cls, level):
        """[168] predicted ratios, Monday-based like the trial's hours, or None."""
        region, name = region_of(tile), CLASS[cls]
        curve = self.curves.get((region, GROUP[cls]))
        if curve is None:
            return None
        v = None
        if level == "district":
            v = self.cells.get((tile, district, name))
        if v is None and level in ("district", "tile"):
            v = self.cells.get((tile, None, name))
        if v is None:
            v = self.regions[(region, name)]
        d = v["depths"]
        depth = np.array([[d["weekday_am"], d["weekday_pm"], d["weekend"]][period(h)] for h in range(HOW)])
        sunday = v["level"] * (1 + depth * curve)
        # Monday-based hour t is Sunday-based t + 24.
        return np.array([sunday[(t + 24) % HOW] for t in range(HOW)])


def main():
    files = sys.argv[1:3]
    rng = np.random.default_rng(3)
    R = load_rows("kcm")
    m = arterial_rows(R)
    tile, cell, cls = R["tile"][m], R["cell"][m], R["class_code"][m]
    how = R["how"][m].astype(np.int64)
    s, d, km = R["run_s_clamped"][m], R["default_s"][m], R["metres"][m] / 1000
    sess, week = R["session"][m], R["week"][m]
    del R
    district = cell - tile * 16
    per_tile = {t: len(np.unique(district[tile == t])) for t in np.unique(tile)}
    results = {"tile": {}, "district": {}}
    bias = {}
    for parity, path in enumerate(files):
        priors = Priors(path)
        train, test = (week % 2) == parity, (week % 2) != parity
        for level, min_area_km, min_km in (("tile", 2000.0, 20.0), ("district", 0.0, 10.0)):
            key = tile * 100 + cls if level == "tile" else cell * 100 + cls
            order = np.argsort(key, kind="stable")
            units, starts = np.unique(key[order], return_index=True)
            ends = np.r_[starts[1:], len(order)]
            for u, a, b in zip(units, starts, ends):
                idx = order[a:b]
                t = int(u // 100) if level == "tile" else int((u // 100) // 16)
                c = int(u % 100)
                dist = None if level == "tile" else int((u // 100) % 16)
                if level == "district" and per_tile[t] < 2:
                    continue
                sel_tr = idx[train[idx]]
                sel = idx[test[idx]]
                if len(sel_tr) == 0 or len(sel) == 0:
                    continue
                if km[sel_tr].sum() < min_area_km or km[sel].sum() < min_area_km:
                    continue
                S = np.bincount(how[sel], weights=s[sel], minlength=HOW)
                D = np.bincount(how[sel], weights=d[sel], minlength=HOW)
                K = np.bincount(how[sel], weights=km[sel], minlength=HOW)
                ss = np.unique(sess[sel])
                half = np.isin(sess[sel], ss[rng.permutation(len(ss))[: len(ss) // 2]])
                SA = np.bincount(how[sel][half], weights=s[sel][half], minlength=HOW)
                DA = np.bincount(how[sel][half], weights=d[sel][half], minlength=HOW)
                SB, DB = S - SA, D - DA
                ok = (K >= min_km) & (D > 0) & (DA > 0) & (DB > 0)
                if not ok.any():
                    continue
                y = S[ok] / D[ok]
                noise = ((SA[ok] / DA[ok] - SB[ok] / DB[ok]) / 2) ** 2 / y**2
                for name in (["region", "tile"] if level == "tile" else ["region", "tile", "district"]):
                    p = priors.predict(t, dist, c, name)
                    if p is None:
                        continue
                    e = ((p[ok] / y - 1) ** 2 - noise).mean()
                    results[level].setdefault((int(u), name), []).append(e)
                    bias.setdefault((level, name), []).append(np.mean(p[ok] / y - 1))
    out = [f"files: {files}"]
    for level, names in (("tile", ["region", "tile"]), ("district", ["region", "tile", "district"])):
        units = sorted({u for (u, _) in results[level]})
        out.append(f"{level} units (arterial): {len(units)}")
        for name in names:
            v = [np.mean(results[level][(u, name)]) for u in units if (u, name) in results[level]]
            out.append(f"  {name:>8} values: noise-corrected relative RMS {np.sqrt(max(np.mean(v), 0)):.4f}, mean relative bias {np.mean(bias[(level, name)]):+.4f}")
    text = "\n".join(out)
    print(text)
    with open(f"{OUT}/../trace-priors-rust/score_rust.txt", "w") as f:
        f.write(text + "\n")


if __name__ == "__main__":
    main()
