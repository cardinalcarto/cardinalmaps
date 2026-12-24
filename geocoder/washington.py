"""Local HTTP regression checks and warm serial latency probe for the Washington snapshot."""

import argparse
import http.client
import json
import math
from pathlib import Path
import statistics
import subprocess
import time
import urllib.parse

HERE = Path(__file__).resolve().parent
PREFIXES = (HERE / "prefixes.txt").read_text().splitlines()
NEEDLE = "poi:41525622"
BICYCLE = "poi:4450368"
SEATTLE = "wof:101730401"
BBOX = [-122.38, 47.57, -122.29, 47.66]


def exercise(http, repeats):
    def request(path, body=None, status=200):
        http.request("GET" if body is None else "POST", path,
                     None if body is None else json.dumps(body),
                     {"Content-Type": "application/json"})
        response = http.getresponse()
        raw = response.read()
        assert response.status == status, (path, response.status, raw[:300])
        return json.loads(raw)

    def search(text, **params):
        query = dict(q=text, prefix="true", typos="true", limit=10, lang="eng",
                     focus="-122.325,47.625", viewport="-122.40,47.55,-122.30,47.65",
                     geometry="point")
        query.update(params)
        return request("/v1/search?" + urllib.parse.urlencode(query))["results"]

    def place(identity):
        return request("/v1/place?" + urllib.parse.urlencode({"id": identity}))["result"]

    def explore(chips):
        return request("/v1/explore", {"bbox": BBOX, "chips": chips})["results"]

    print(request("/health"))
    needle = place(NEEDLE)
    assert needle["id"] == NEEDLE and needle["osm"]["id"] == 12903132
    assert needle["feature"]["geometry"]["type"] in ("Polygon", "MultiPolygon")
    assert needle == place("osm:way/12903132")
    assert place(BICYCLE)["osm"]["tags"]["amenity"] == "bicycle_parking"
    assert search("space needle", prefix="false")[0]["id"] == NEEDLE
    assert search("space nee", within=SEATTLE)[0]["id"] == NEEDLE
    assert NEEDLE in [hit["id"] for hit in search("400 broad s")]
    assert search("seattle wa")[0]["id"] == SEATTLE
    assert search("98109")[0]["id"] == "postcode:US/98109"
    assert not search("space nee", bbox="0,0,1,1")
    request("/v1/place?id=poi:9999999999", status=404)
    request("/v1/explore", {"chips": ["no_such_filter"], "bbox": BBOX}, status=400)
    asian = ["restaurant", "vietnamese | thai"]
    restaurants = explore(asian)
    assert restaurants
    for hit in restaurants:
        tags = hit["osm"]["tags"]
        assert tags["amenity"] == "restaurant"
        assert {"vietnamese", "thai"} & {v.strip().lower() for v in tags["cuisine"].split(";")}

    # Warm the query set once and reopen each distinct returned ID.
    hits = {q: search(q) for q in PREFIXES}
    ids = {hit["id"] for results in [*hits.values(), restaurants] for hit in results}
    for identity in sorted(ids):
        assert identity and place(identity)["id"] == identity, identity
    print(len(ids), "IDs reopened,", sum(not v for v in hits.values()), "empty prefixes")
    print("Empty", [q for q in PREFIXES if not hits[q]])
    for q in ("400 broad s", "space nee", "pike pla", "coffee shop", "st"):
        print(q, [(hit["id"], hit["name"]) for hit in hits[q][:3]])

    def timed(call, value):
        start = time.perf_counter_ns()
        call(value)
        return (time.perf_counter_ns() - start) / 1e6

    hours = ["restaurant", "vegan_options", "open_now"]
    print(f"First hours query {timed(explore, hours):.2f} ms")
    for name, call, cases in [
        ("prefix", search, PREFIXES),
        ("place", place, sorted(ids)),
        ("explore", explore, [["coffee"], asian, ["takeout"], hours] * 5),
    ]:
        times = [[timed(call, q) for _ in range(repeats)] for q in cases]
        medians = sorted(map(statistics.median, times))
        p95 = medians[math.ceil(.95 * len(medians)) - 1]
        print(f"{name} ({len(cases)} cases) p50 {statistics.median(medians):.2f} ms, "
              f"p95 {p95:.2f} ms, max {max(medians):.2f} ms")
        if name == "prefix":
            print(f"400 broad s {statistics.median(times[cases.index('400 broad s')]):.2f} ms")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--repeats", type=int, default=5)
    args = parser.parse_args()
    binary = HERE / "target/release/cardinal-geocoder"
    with subprocess.Popen([binary, "serve", "--dir", args.directory, "--bind", "127.0.0.1:0"],
                          stderr=subprocess.PIPE, text=True) as server:
        try:
            for line in server.stderr:
                if line.startswith("Listening on 127.0.0.1:"):
                    connection = http.client.HTTPConnection(line.split()[-1], timeout=30)
                    exercise(connection, args.repeats)
                    connection.close()
                    break
                print(line.strip())
            else:
                raise RuntimeError("service did not start")
        finally:
            server.terminate()


if __name__ == "__main__":
    main()
