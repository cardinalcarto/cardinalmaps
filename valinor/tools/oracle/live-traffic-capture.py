#!/usr/bin/env python3
"""Captures mainline Valhalla's answers with live traffic, scenario by scenario.

Starts mainline `valhalla_service` (one process, from the pinned image in ./valhalla-image)
on copies of a tile extract and its traffic extract, then for each scenario of a corpus
(see live-traffic-corpus.py) writes the scenario's records into the traffic extract
with live-traffic-write.py and sends the scenario's requests.

The server maps the traffic extract, and the records are rewritten in place while it runs,
which is how mainline expects a traffic feed to work. Before capturing, the script checks
that the server really sees such an update (using the corpus's `probe` edge);
if it does not, the server is restarted for every scenario instead.

Mainline takes "now" from the system clock, truncated to the minute. So for every request
the unix time is read just before and just after; if the two are in different minutes the
request is sent again. Placeholders in the corpus are filled in from the time before:
    "@local+N"   local time N minutes from now, in the corpus `zone`, as YYYY-MM-DDTHH:MM
    "@epoch+N"   unix time N seconds from now, as a number
Every request is sent twice in the same minute and the two bodies compared
(`stable` in meta.json), since a reference that changes between identical requests is no reference.

Each request is also sent once with all-zero records, to tell which answers traffic changed.

Output (the layout of valinor-router/fixtures/live-traffic):
    <out>/valhalla.json                        the config mainline ran with (paths under /data)
    <out>/scenarios/<scenario>.json            the records, raw fields and final 64-bit values
    <out>/cases/<scenario>/<case>/request.json {"action", "request"}: the concrete request sent
    <out>/cases/<scenario>/<case>/response.json (or response.bin for `format: pbf`): the body, verbatim
    <out>/cases/<scenario>/<case>/meta.json    scenario, now (unix seconds before the request),
                                               HTTP status, algorithms (from the server log), ...
    <out>/summary.tsv                          one line per case: did traffic change the answer, and how

Usage:
    live-traffic-capture.py --tiles <tiles.tar> --traffic <traffic.tar> --corpus <corpus.json>
                            --work <scratch dir> --out <out dir>
                            [--port 8317] [--only <scenario>]... [--restart-per-scenario]

Neither tar is modified: both are copied into <work>/serve first.
Requires podman (set CONTAINER=docker for docker). The container is named lt-oracle-<port>,
gets 8 GB of memory at most, listens on 127.0.0.1 only, and is removed on exit.
"""

import argparse
import datetime
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
import zoneinfo
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUNTIME = os.environ.get("CONTAINER", "podman")
ANSI = re.compile(r"\x1b\[[0-9;]*m")
# prime_server's access log line for a finished response: "<id> <date> <time> <status> <bytes>".
RESPONSE_LINE = re.compile(r"^\d+ \d{4}/\d\d/\d\d [\d:.]+ \d{3} \d+$")
LOG_PREFIX = re.compile(r"^\d{4}-\d\d-\d\d [\d:.]+ ")
PLACEHOLDER = re.compile(r"^@(local|epoch)([+-]\d+)$")


class Server:
    """Mainline valhalla_service in a container, with its log collected line by line."""

    def __init__(self, image: str, serve_dir: Path, port: int):
        self.image, self.serve_dir, self.port = image, serve_dir, port
        self.name = f"lt-oracle-{port}"
        self.url = f"http://127.0.0.1:{port}"
        self.lines: list[str] = []
        self.responses = 0
        self.process = None

    def start(self) -> None:
        subprocess.run([RUNTIME, "rm", "-f", "-t", "2", self.name], capture_output=True)
        self.lines, self.responses = [], 0
        self.process = subprocess.Popen(
            [RUNTIME, "run", "--rm", "--name", self.name, "--memory", "8g",
             "-p", f"127.0.0.1:{self.port}:8002", "-v", f"{self.serve_dir}:/data:z",
             self.image, "valhalla_service", "/data/valhalla.json", "1"],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
        threading.Thread(target=self._read, args=(self.process,), daemon=True).start()
        for _ in range(120):
            if self.process.poll() is not None:
                break
            try:
                with urllib.request.urlopen(f"{self.url}/status", timeout=2):
                    return
            except (urllib.error.URLError, OSError):
                time.sleep(0.25)
        self.stop()
        sys.exit("mainline did not come up; its log:\n" + "\n".join(self.lines[-40:]))

    def _read(self, process) -> None:
        for line in process.stdout:
            line = ANSI.sub("", line.rstrip("\n"))
            self.lines.append(line)
            if RESPONSE_LINE.match(line):
                self.responses += 1

    def stop(self) -> None:
        subprocess.run([RUNTIME, "rm", "-f", "-t", "2", self.name], capture_output=True)
        if self.process:
            self.process.wait()
            self.process = None

    def send(self, action: str, request: dict) -> dict:
        """POSTs a request; returns status, body, and what the server logged while serving it."""
        mark, responses = len(self.lines), self.responses
        http = urllib.request.Request(f"{self.url}/{action}", data=json.dumps(request).encode())
        try:
            with urllib.request.urlopen(http, timeout=120) as response:
                status, body, content_type = response.status, response.read(), response.headers.get("Content-Type")
        except urllib.error.HTTPError as error:
            status, body, content_type = error.code, error.read(), error.headers.get("Content-Type")
        # The access log line is written after the response is sent; wait for it,
        # so the log lines of this request are not attributed to the next one.
        deadline = time.monotonic() + 2
        while self.responses <= responses and time.monotonic() < deadline:
            time.sleep(0.002)
        log = [LOG_PREFIX.sub("", line) for line in self.lines[mark:]]
        return {
            "status": status,
            "body": body,
            "content_type": content_type,
            "algorithms": [line.split("algorithm::", 1)[1] for line in log if "algorithm::" in line],
            "log": [line for line in log if line.startswith(("[WARN]", "[ERROR]"))],
        }


def fill(value, now: int, zone):
    """Replaces the time placeholders in a request template."""
    if isinstance(value, dict):
        return {key: fill(item, now, zone) for key, item in value.items()}
    if isinstance(value, list):
        return [fill(item, now, zone) for item in value]
    if isinstance(value, str) and (match := PLACEHOLDER.match(value)):
        kind, offset = match.group(1), int(match.group(2))
        if kind == "epoch":
            return now + offset
        local = datetime.datetime.fromtimestamp(now + 60 * offset, zone)
        return local.strftime("%Y-%m-%dT%H:%M")
    return value


def send_in_one_minute(server: Server, action: str, template: dict, zone, twice: bool) -> dict:
    """Sends a request (twice, to check the answer is stable) within one minute of the clock."""
    while True:
        now = int(time.time())
        request = fill(template, now, zone)
        first = server.send(action, request)
        second = server.send(action, request) if twice else None
        after = int(time.time())
        if now // 60 == after // 60:
            break
        print("    minute changed during the request; repeating", file=sys.stderr)
    first.update(now=now, now_after=after, request=request)
    if second is not None:
        first["stable"] = first["status"] == second["status"] and first["body"] == second["body"]
    return first


def digest(result: dict, action: str, request: dict) -> dict:
    """What the comparison with the no-traffic answer looks at."""
    out = {"status": result["status"], "error_code": None, "time": None, "length": None, "path": None,
           "body": hashlib.sha256(result["body"]).hexdigest()}
    if request.get("format") == "pbf":
        return out
    try:
        doc = json.loads(result["body"])
    except ValueError:
        return out
    if isinstance(doc, dict) and "error_code" in doc:
        out["error_code"] = doc["error_code"]
    elif isinstance(doc, dict) and doc.get("code", "Ok") != "Ok":
        # OSRM-format errors carry a string code.
        out["error_code"] = doc["code"]
    if action in ("route", "trace_route") and isinstance(doc, dict):
        if "trip" in doc:
            trips = [doc["trip"]] + [alternate["trip"] for alternate in doc.get("alternates", [])]
            out["time"] = doc["trip"]["summary"]["time"]
            out["length"] = doc["trip"]["summary"]["length"]
            out["path"] = [leg["shape"] for trip in trips for leg in trip["legs"]]
        elif routes := doc.get("routes") or doc.get("matchings"):
            out["time"] = routes[0]["duration"]
            # OSRM distances are meters; the summary is in kilometers like Valhalla's own format.
            out["length"] = round(routes[0]["distance"] / 1000, 3)
            out["path"] = [route["geometry"] for route in routes]
    elif action == "trace_attributes" and isinstance(doc, dict) and "edges" in doc:
        out["path"] = [edge.get("id") for edge in doc["edges"]] if all("id" in e for e in doc["edges"]) else doc.get("shape")
    elif action == "locate" and isinstance(doc, list):
        out["path"] = [[edge["edge_id"]["value"] for edge in location.get("edges") or []] for location in doc]
    return out


def difference(action: str, base: dict, live: dict) -> str:
    """How the answer with traffic differs from the one without.

    One of:
        error     a different HTTP status or error code
        path      a different route (its length differs), different matched edges (trace_attributes),
                  or different edges located (locate)
        time      the same route with a different duration
        shape     the same route and duration, but a different shape: mainline adds shape points
                  where a live traffic record has its breakpoints
        time+shape
        response  any other difference in the body of an action that has no route
                  (trace_attributes speeds, the live_speed of a located edge)
        none
    For routes, other differences in the body (the minute in `date_time` strings) are not counted.
    """
    if (base["status"], base["error_code"]) != (live["status"], live["error_code"]):
        return "error"
    if action in ("route", "trace_route"):
        if base["length"] != live["length"]:
            return "path"
        parts = (["time"] if base["time"] != live["time"] else []) + (["shape"] if base["path"] != live["path"] else [])
        return "+".join(parts) or "none"
    if base["path"] != live["path"]:
        return "path"
    return "response" if base["body"] != live["body"] else "none"


def write_records(traffic: Path, scenario: dict, sidecar: Path | None = None) -> None:
    spec = {key: value for key, value in scenario.items() if key != "cases"}
    spec_path = traffic.parent / "scenario.json"
    spec_path.write_text(json.dumps(spec, indent=2))
    command = [sys.executable, "-I", str(HERE / "live-traffic-write.py"), str(traffic), str(spec_path)]
    if sidecar:
        command += ["--sidecar", str(sidecar)]
    subprocess.run(command, check=True)


def in_place_updates_visible(server: Server, traffic: Path, probe: dict) -> bool:
    """Whether the running server sees records written into the mapped traffic extract."""
    level, tile, index = (int(part) for part in probe["edge"].split("/"))
    edge_id = level | (tile << 3) | (index << 25)
    request = {"locations": [{"lat": probe["point"][0], "lon": probe["point"][1]}], "verbose": True}

    def live_speed():
        doc = json.loads(server.send("locate", request)["body"])
        for edge in doc[0]["edges"]:
            if edge["edge_id"]["value"] == edge_id:
                return edge["live_speed"]
        sys.exit(f"probe point {probe['point']} is not on edge {probe['edge']}")

    write_records(traffic, {"edges": []})
    before = live_speed()
    write_records(traffic, {"edges": [{"edge": probe["edge"], "overall": 21, "speed1": 21, "speed2": 127,
                                       "speed3": 127, "breakpoint1": 255}]})
    during = live_speed()
    write_records(traffic, {"edges": []})
    after = live_speed()
    print(f"in-place update check on {probe['edge']}: live_speed {before} -> {during} -> {after}", file=sys.stderr)
    return before == {} and during.get("overall_speed") == 42 and after == {}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tiles", required=True, type=Path)
    parser.add_argument("--traffic", required=True, type=Path)
    parser.add_argument("--corpus", required=True, type=Path)
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--port", type=int, default=8317)
    parser.add_argument("--only", action="append", help="capture only this scenario (repeatable)")
    parser.add_argument("--restart-per-scenario", action="store_true")
    args = parser.parse_args()

    corpus = json.loads(args.corpus.read_text())
    zone = zoneinfo.ZoneInfo(corpus["zone"])
    scenarios = [s for s in corpus["scenarios"] if not args.only or s["name"] in args.only]
    image = (HERE / "valhalla-image").read_text().strip()

    serve = (args.work / "serve").resolve()
    serve.mkdir(parents=True, exist_ok=True)
    # copy2 keeps the modification time, which mainline reports as `tileset_last_modified` in /status.
    shutil.copy2(args.tiles, serve / "tiles.tar")
    traffic = serve / "traffic.tar"
    shutil.copyfile(args.traffic, traffic)
    # Mainline's default config, plus the two extracts and verbose /status.
    config = subprocess.run(
        [RUNTIME, "run", "--rm", "--memory", "2g", "--name", f"lt-oracle-config-{args.port}", image,
         "valhalla_build_config", "--mjolnir-tile-extract", "/data/tiles.tar",
         "--mjolnir-traffic-extract", "/data/traffic.tar", "--mjolnir-tile-dir", "/data/no-tile-dir",
         "--service-limits-status-allow-verbose", "True"],
        check=True, capture_output=True, text=True).stdout
    (serve / "valhalla.json").write_text(config)

    out = args.out
    if not args.only and out.exists():
        # A full run replaces the capture, so cases dropped from the corpus do not linger.
        for stale in ("cases", "scenarios"):
            shutil.rmtree(out / stale, ignore_errors=True)
    (out / "scenarios").mkdir(parents=True, exist_ok=True)
    (out / "valhalla.json").write_text(config)

    server = Server(image, serve, args.port)
    rows = []
    try:
        server.start()
        status = json.loads(server.send("status", {"verbose": True})["body"])
        if status.get("has_live_traffic") is not True:
            sys.exit(f"mainline did not load the traffic extract: {status}")
        print(f"mainline {status['version']} is up with live traffic", file=sys.stderr)

        restart = args.restart_per_scenario
        if not restart and "probe" in corpus and not in_place_updates_visible(server, traffic, corpus["probe"]):
            print("in-place updates are NOT visible to the running server; restarting per scenario", file=sys.stderr)
            restart = True
        in_place = not restart

        # No-traffic answers, one per distinct request template.
        baselines: dict[str, dict] = {}
        for scenario in scenarios:
            name = scenario["name"]
            pending = [c for c in scenario["cases"]
                       if json.dumps([c["action"], c["request"]], sort_keys=True) not in baselines]
            if pending:
                write_records(traffic, {"edges": []})
                if restart:
                    server.start()
                for case in pending:
                    result = send_in_one_minute(server, case["action"], case["request"], zone, twice=False)
                    key = json.dumps([case["action"], case["request"]], sort_keys=True)
                    baselines[key] = digest(result, case["action"], result["request"])

            write_records(traffic, scenario, out / "scenarios" / f"{name}.json")
            if restart:
                server.start()
            print(f"{name}: {len(scenario['cases'])} cases", file=sys.stderr)
            for case in scenario["cases"]:
                action = case["action"]
                result = send_in_one_minute(server, action, case["request"], zone, twice=True)
                live = digest(result, action, result["request"])
                base = baselines[json.dumps([action, case["request"]], sort_keys=True)]
                differs = difference(action, base, live)
                directory = out / "cases" / name / case["name"]
                shutil.rmtree(directory, ignore_errors=True)
                directory.mkdir(parents=True)
                (directory / "request.json").write_text(
                    json.dumps({"action": action, "request": result["request"]}, indent=2) + "\n")
                binary = result["request"].get("format") == "pbf"
                (directory / ("response.bin" if binary else "response.json")).write_bytes(result["body"])
                meta = {
                    "scenario": name,
                    "case": case["name"],
                    "action": action,
                    "now": result["now"],
                    "now_after": result["now_after"],
                    "status": result["status"],
                    "content_type": result["content_type"],
                    "stable": result["stable"],
                    "algorithms": result["algorithms"],
                    "log": result["log"],
                    "differs_from_no_traffic": differs,
                    "no_traffic": {key: base[key] for key in ("status", "error_code", "time", "length")},
                    "in_place_update": in_place,
                    "template": case["request"],
                }
                if case.get("note"):
                    meta["note"] = case["note"]
                (directory / "meta.json").write_text(json.dumps(meta, indent=2) + "\n")
                if not result["stable"]:
                    print(f"  UNSTABLE: {name}/{case['name']}", file=sys.stderr)
                rows.append([case["name"], name, action, differs, result["status"], live["error_code"],
                             live["time"], live["length"], base["status"], base["error_code"], base["time"],
                             base["length"], "+".join(result["algorithms"]), result["stable"]])
        write_records(traffic, {"edges": []})
    finally:
        server.stop()

    header = ["case", "scenario", "action", "differs_from_no_traffic", "status", "error_code", "time", "length",
              "no_traffic_status", "no_traffic_error_code", "no_traffic_time", "no_traffic_length",
              "algorithms", "stable"]
    summary = out / "summary.tsv"
    kept = []
    if args.only and summary.exists():
        # A partial run replaces only the rows of the scenarios it captured.
        kept = [line.split("\t") for line in summary.read_text().splitlines()[1:]]
        kept = [row for row in kept if row[1] not in args.only]
    with summary.open("w") as f:
        f.write("\t".join(header) + "\n")
        for row in kept + rows:
            f.write("\t".join("" if cell is None else str(cell).lower() if isinstance(cell, bool) else str(cell)
                              for cell in row) + "\n")
    counts: dict[str, int] = {}
    for row in rows:
        counts[row[3]] = counts.get(row[3], 0) + 1
    print(f"captured {len(rows)} cases into {out}: {counts}; "
          f"{sum(1 for row in rows if not row[13])} unstable", file=sys.stderr)


if __name__ == "__main__":
    main()
