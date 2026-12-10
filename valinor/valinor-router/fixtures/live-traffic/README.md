# Live traffic reference answers

Answers from mainline Valhalla 3.9.1 running with a live traffic extract,
over `valhalla-graphtile/fixtures/andorra-tiles.tar` and a copy of
`valhalla-graphtile/fixtures/andorra-traffic.tar` whose records each scenario rewrites.

* Image: `ghcr.io/valhalla/valhalla:3.9.1@sha256:18cb42988e03c70dc4bc4ca095a259ec4db5e5df928be65956fc1c64c280b47a`
  (the one pinned in `tools/oracle/valhalla-image`)
* Captured: 2026-12-09, 01:04 UTC (02:04 in Europe/Andorra); every case records its own `now`
* 26 scenarios, 413 cases

## Layout

```
valhalla.json                          the config mainline ran with (paths are inside the container)
scenarios/<scenario>.json              the scenario's traffic records
cases/<scenario>/<case>/request.json   {"action", "request"}: the concrete request that was POSTed
cases/<scenario>/<case>/response.json  the response body, verbatim (response.bin for `format: pbf`)
cases/<scenario>/<case>/meta.json      when and how it was captured
summary.tsv                            one line per case: whether traffic changed the answer
```

`request.json` has the shape of the captures under `valinor-tyr/fixtures/captures`,
so `capture_tests::send` can replay it.

### Scenarios

A scenario file is the input of `tools/oracle/live-traffic-write.py` plus its output:

* `edges`: one object per directed edge, `edge` being `<level>/<tile>/<index>`,
  and the rest the raw encoded fields of mainline's `TrafficSpeed`
  (`overall`, `speed1`..`speed3` in units of 2 kph with 127 for unknown,
  `breakpoint1`, `breakpoint2` in 255ths of the edge, `congestion1`..`congestion3`, `has_incidents`).
  Omitted fields are zero.
* `records`: the final 64-bit value of each of those records (`value` in decimal, as a string,
  and `hex`), so a test can write identical bytes with its own writer.
* `last_update` (only `short_fast` has one): written to the header of every tile.

Every record not listed is zero. The two directions of a road are different directed edges;
each scenario's `description` says which ones it sets.

### Cases

`meta.json`:

* `now`: unix seconds just before the request was sent (`now_after`: just after; always the same
  minute). Mainline takes the current time from the system clock, truncated to the minute,
  so a replay needs its clock at `now`.
* `status`: the HTTP status. `content_type`: the response's.
* `template`: the request before its times were filled in.
  `@local+N` is the local time N minutes after `now` in Europe/Andorra;
  `@epoch+N` is the unix time N seconds after `now`.
* `algorithms`: the path algorithm of each leg, from mainline's log (`algorithm::...` lines).
  Empty for actions that do not log one (trace, locate, status) and for requests that failed before routing.
* `log`: the warnings and errors mainline logged for the request.
* `stable`: whether a second, identical request in the same minute got the same bytes.
  Only the PBF case is not (`short_slow_4/short_pbf_current`): PBF responses carry timing statistics.
* `differs_from_no_traffic` and `no_traffic`: see the summary below.
* `in_place_update`: the records were written into the traffic extract while the server ran
  (true for every case here: mainline sees such updates without a restart).

### Summary

`summary.tsv` compares each answer with mainline's answer to the same request
when every traffic record is zero. `differs_from_no_traffic` is one of:

| Value | Meaning |
|---|---|
| `error` | a different HTTP status or error code |
| `path` | a different route (its length differs), different matched edges (`trace_attributes`), or different edges (`locate`) |
| `time` | the same route with a different duration |
| `shape` | the same route and duration but a different shape: mainline adds shape points at the breakpoints of a live record |
| `time+shape` | both |
| `response` | another difference in the body of `trace_attributes` or `locate` (speeds, `live_speed`) |
| `none` | traffic made no difference |

For routes, differences elsewhere in the body (the minute in `date_time` strings) do not count.
The other columns are the HTTP status, error code, route time (seconds) and length (kilometers)
with traffic and without, the algorithms, and `stable`.

## Things a replay has to allow for

* `tileset_last_modified` in `/status` is the modification time of the tile extract mainline was given
  (a copy of the fixture that keeps its modification time), so it is not a property of the tiles.
* The config is mainline's default (`valhalla_build_config`) plus the two extracts
  and `service_limits.status.allow_verbose`.
* The fixture tiles have no predicted, free-flow, or constrained speeds,
  so `speed_types` other than `current` and the time of day change nothing here.
* There is no incident tile; `has_incidents` is set in `short_fast` only to see that it is harmless.

## Regenerating

Requires podman and the pinned image (no network; nothing is pulled).
From the workspace root, with `$work` a scratch directory:

```shell
work=/mnt/maps/cardinal/live-traffic-targets/oracle-work
mkdir -p "$work"
python3 -I tools/oracle/live-traffic-corpus.py > "$work/corpus.json"
python3 -I tools/oracle/live-traffic-capture.py \
  --tiles valhalla-graphtile/fixtures/andorra-tiles.tar \
  --traffic valhalla-graphtile/fixtures/andorra-traffic.tar \
  --corpus "$work/corpus.json" --work "$work" --out "$work/capture"
rm -rf valinor-router/fixtures/live-traffic/{cases,scenarios}
cp -r "$work/capture/." valinor-router/fixtures/live-traffic/
```

The capture takes a few seconds. It copies both tars into `$work/serve` (the fixtures are not
modified), starts `valhalla_service` in a container named `lt-oracle-8317` bound to 127.0.0.1:8317
(`--port` changes both) with 8 GB of memory at most, and removes the container when it is done.
`--only <scenario>` recaptures one scenario and replaces only its rows in `summary.tsv`.

Times are relative to the capture, so a new capture has new `now` values and `date_time` strings;
the routes and durations do not depend on the time of day with these tiles.

The scenarios, their edges, and the requests are defined in `tools/oracle/live-traffic-corpus.py`,
which explains where the edge ids came from.
To apply one scenario to a traffic extract by hand:

```shell
python3 -I tools/oracle/live-traffic-write.py traffic.tar valinor-router/fixtures/live-traffic/scenarios/short_closed.json
```
