# valinor-trace-priors

The nightly job of [traffic priors from driving traces](../docs/traffic-priors-from-traces.md) (Part 3).
It reads the rows phones uploaded and the ingest service stored,
and writes the priors file: a version 4 speed profile (`valinor_sif::speed_profile`) with a grid of
curves, levels, depths, and control-delay multipliers, and a `latest.json` pointer to it.

The job is a computation only. It never talks to storage:
it reads a local copy of the bucket and writes a local directory.
Copying between those and Tigris is a separate step (see "Running it nightly").

## Running

```sh
cargo run --release -p valinor-trace-priors -- \
    --rows MIRROR --date 2026-11-29 --output OUT \
    [--seed BUS_PRIORS.json]... [--current OUT/2026-11-28.json]
```

| option | meaning |
|---|---|
| `--rows` | the mirror of the bucket: the directory holding `trace-priors/rows/` |
| `--date` | the run date: the file's `published` date and the week rows age from (never the clock) |
| `--output` | where `<date>.json` and `latest.json` go |
| `--seed` | a speed profile to start curve regions from: the bus-based priors, as polygons (`valinor-traffic speed-profile`) or a grid; repeatable, the first covering a region and class group wins |
| `--current` | the priors file in service, for the check before publishing |
| `--retention-weeks`, `--half-life-weeks` | override the constants below |
| `--k-tile-km`, `--k-district-km` | fix `k` instead of estimating it, for evaluations that hold data out themselves |

Exit status: 0 when `<date>.json` and `latest.json` were written; 2 when the new file scores worse than
`--current` (it is written as `<date>.refused.json`, for inspection, and `<date>.json` and `latest.json` are
left alone); 1 on an error, including a run whose file would replace, with different bytes, the dated file
`latest.json` names (a second run on a published date).
The same files and arguments always give the same file, byte for byte.

### Inputs

```
MIRROR/trace-priors/rows/v1/{speed|control}/week=YYYY-Www/part-HEX.parquet
```

exactly as `valinor_trace_report::storage` names the objects.
Every file there must be a part of this build's schema version (1):
another version, a stray file, a row of another week than its file's, or a bad row is an error,
so a sync left half done or a newer schema can't be misread.
Each row's routing release is counted in the file's `source`;
`read::accepts_release` is the one place that decides which releases are learned from (all, for now).
Parts filed after the run date's week are an error; parts older than the retention are skipped.

### Outputs

- `OUT/<date>.json`: the priors file, when it passes the check (else `OUT/<date>.refused.json`). Its `source` says what went in: weeks, rows by routing release,
  kilometres, the held-out days, the seeds, `k` with every candidate's score, the constants, and what was written.
- `OUT/latest.json`: `{"format": "valinor_speed_profile_pointer", "version": 1, "file": "<date>.json"}`,
  written only if the check passes (`valinor_sif::speed_profile::SpeedProfilePointer`).

Both are written to a temporary name and renamed, so a reader never sees half a file.

### Running it nightly

The sync around the job is not part of this crate. It should:

1. copy `trace-priors/rows/` from the bucket into `MIRROR/trace-priors/rows/` (only adding and replacing,
   so parts appear whole), with any S3 tool;
2. run the job with `--current` set to the file `latest.json` names, if any;
3. on exit 0, upload `OUT/<date>.json` first and `OUT/latest.json` after it, so the pointer never names a
   file that isn't there yet; on exit 2, upload nothing (or only the refused file, for inspection, where
   nothing loads it).

## What it does

Each step is a module, with its reasons in the module's documentation.

1. **Read** (`read`, `weeks`): rows of the last 52 weeks, a week's kilometres weighted by `0.5^(age / 12)`.
   Speed rows go in two folds by week parity (for `k`), and the rows filed this week on one local day and
   those filed last week on another are held out for the check, a day running from 04:00 to 04:00 so that
   few sessions are split.
2. **Typical pace per hour** (`pace`): a row's ratio of travel time to default time is its seconds over its
   metres' time at its default speed (whole km/h), kept inside its pace bin. An hour's typical ratio (per cell, class, and hour of week) is an
   M-estimate over the pace bins with Hampel's weights, scaled by the median: full weight within twice the
   median, Huber's cap to three times, falling to nothing at five times. So a pick-up that gets through (one
   very slow drive) doesn't move it, real congestion does, and within the spread it is the mean travel time.
   Tiles, regions, and the global totals add up histograms, not averages.
3. **Curves** (`model::shape_fit`, `model::curve_of`): per curve region (4° square) and class group, the trial's
   rank-1 fit, 0 at free flow and 1 at each period's worst hour, shrunk hour by hour toward the seed's curve
   (or the curve of all driving), each hour's evidence its kilometres times the square of the period's size of
   peak, like a depth's.
4. **Levels and depths** (`model::fit_unit`, `shrink`): the trial's penalised least squares, port of `model.fit`,
   region → tile → district, with the same robust weights across hours. A class's parent is its parent area's
   value for the class moved by half of how the area's other classes of the group differ from theirs.
5. **`k`** (`shrink::estimate_k`): for tiles from {3, 10, 30, 100, 300} km, then districts from
   {1, 3, 10, 30, 100} km, learning on one fold of weeks and scoring on the other, both ways round.
6. **Seed** (`seed`): grid seeds as they are; polygon seeds per curve region from the tiles inside a polygon,
   hourly factors fitted to a curve and values like the job's own (no parent, every hour alike).
7. **Controls** (`controls`): per tile, control, movement, and period, queued seconds per approach over
   those of all driving: a multiplier relative to the average, since queued time isn't the table's delay.
   Shrunk toward the region's and the region's toward 1.
8. **Write** (`output`): a region and group when seeded or with 50 km of driving; a tile or district only
   where it changes some hour's travel time by 2% or more from its parent; 6 decimals.
9. **Check** (`score`, `job`): kilometre-weighted relative RMS travel-time error on the held-out hours,
   for the file as written and the file in service; worse refuses `latest.json`.

## Constants

All provisional; each is in `constants.rs` or `pace.rs` with its reason.

| constant | value | why |
|---|---|---|
| `RETENTION_WEEKS` | 52 | every season once |
| `HALF_LIFE_WEEKS` | 12 | the last quarter leads; about 17 weeks of effective data for sparse cells |
| `FULL_SPREAD`, `CAPPED_SPREAD`, `REJECT_SPREAD` | 1, 2, 4 medians | drives to 2×, 3×, 5× the median; a whole edge at 5× is a stop |
| `K_CURVE_HOUR_KM` | 50 | a curve carries between cities, so a region needs a lot to earn its own |
| `K_REGION_KM` | 100 | regions differ a lot; the global value is a weak parent |
| `K_SEED_KM` | 300 | bus priors are real but from buses |
| `GROUP_CARRY` | 0.5 | the trial's slope of a class's deviation on its group's |
| `K_TILE_*`, `K_DISTRICT_*` | candidates around 30 and 10 | the trial's values, steps of three |
| `MIN_REGION_GROUP_KM` | 50 | don't put global values over a 4° square on a few kilometres |
| `MIN_DIFFERENCE` | 2% | leaving a cell out changes no hour by more |
| `K_CONTROL_APPROACHES` | 20 | one approach's queue is very noisy |
| `MIN_CHECK_KM` | 20 | below it a score is a few sessions' noise |

## Bus data

`examples/bus_trial_rows.rs` writes the trial's session rows (`valinor-traffic/eval/trace_priors`) as stored parts,
of all weeks or one parity, and `valinor-traffic/eval/trace_priors/score_rust.py` scores the files as the trial did:

```sh
S=/mnt/maps/cardinal/gtfsrt-traffic/kcm/trace-priors/kcm/session_rows.parquet
D=/mnt/maps/cardinal/gtfsrt-traffic/kcm/trace-priors-rust
for f in even odd; do
  cargo run --release -p valinor-trace-priors --example bus_trial_rows -- $S $D/mirror-$f $f
  cargo run --release -p valinor-trace-priors -- --rows $D/mirror-$f --date 2026-11-29 \
      --output $D/out-$f --k-tile-km 30 --k-district-km 10
done
cd valinor-traffic/eval/trace_priors
uv run --offline --with numpy --with pyarrow python score_rust.py $D/out-even/2026-11-29.json $D/out-odd/2026-11-29.json
```

With all the data (noise-corrected relative RMS, arterial units, each cell's own values, as the trial
reports it), with rows keyed by exact default speed (and, in brackets, by the 10 km/h bins rows first had):

| | this job | the trial |
|---|---|---|
| tile, region's values | 15.4% (16.3%) | 12.8% |
| tile, own values | 5.6% (5.7%) | 6.1% (1000 sessions) |
| district, tile's values | 21.3% (21.8%) | 22.1% |
| district, own values | 5.6% (6.3%) | 5.1% |

`k` fixed at the trial's values: one fold of weeks can't estimate it by week parity. Estimated on all the weeks
the job picks 3 km for tiles and 10 km for districts; with all the data `k` matters little (3 against 30 changes
the tiles' error by 0.02 points). Region values run about 5.5% slow on the tiles scored (7.3% with
binned speeds). Much of that is the region being a kilometre-weighted mean: slow tiles carry the most driving, and
the pooled ratio of the region's other tiles is 3% to 11% slower than the mean scored tile, by class. Why the
trial's region values scored better on the same pooling isn't found.

## Open issues

- The check scores what costing serves (`SpeedProfile::ratio`, with its blending) at the centre of each
  held-out row's cell; `score_rust.py` scores each cell's own values, as the trial did.
- A seeded or covered region takes the grid's values over its whole 4° square, where a polygon seed tapers to
  default speeds; outside the city the seed's values then apply.
- Control multipliers are relative to the average queue (queued time isn't a control's delay), so users'
  driving can't change the table's scale until the two are calibrated. Regions have no multipliers of their
  own in the format, so a tile without approaches gets the table (1).
- The check assumes the file in service was made by this job within the last week; the job warns if it is older.
- Memory grows with the distinct (cell, class, hour) keys driven, about 224 bytes each during reading;
  a merge of sorted parts would bound it if that ever matters.
