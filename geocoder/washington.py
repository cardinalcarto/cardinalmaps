"""Local HTTP regression checks and warm serial latency probe for the Washington snapshot."""

import argparse
from contextlib import closing
import http.client
import json
import math
from pathlib import Path
import statistics
import time
import urllib.parse

from loopback import service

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
    # The Edmonds group has two relations as members and no geometry of
    # its own. It should keep its identity and use a member location.
    group = place("poi:66937078")
    assert group == place("osm:relation/10344166")
    assert group["osm"]["tags"]["public_transport"] == "stop_area_group"
    children = [place(f"osm:relation/{key}") for key in (10340060, 4717511)]
    assert group["center"] in [child["center"] for child in children]
    assert all(group["id"] != child["id"] for child in children)
    assert search("space needle", prefix="false")[0]["id"] == NEEDLE
    named = search("space nee", within=SEATTLE)[0]
    assert named["id"] == NEEDLE and "matched_address" not in named
    addressed = next(hit for hit in search("400 broad s") if hit["id"] == NEEDLE)
    assert addressed["matched_address"]["street"] == "Broad Street"
    assert addressed["matched_address"]["housenumber"] == "400"
    assert addressed["name"] == needle["name"] and "matched_address" not in needle
    for prefix in ("true", "false"):
        city = search("seattle", prefix=prefix, limit=1)
        assert [r["id"] for r in city] == [SEATTLE]
    assert search("seattle wa")[0]["id"] == SEATTLE
    assert search("98109")[0]["id"] == "postcode:US/98109"
    assert not search("space nee", bbox="0,0,1,1")
    # The map is in Spokane, the most recent fix is in Seattle. Keep both
    # useful even in a short list. The hard bounds must apply to both.
    spokane = "-117.50,47.60,-117.35,47.70"
    for prefix in ("true", "false"):
        branches = search("starbucks", viewport=spokane, prefix=prefix, limit=4)
        assert len({hit["id"] for hit in branches}) == 4
        lons = [hit["center"][0] for hit in branches]
        assert any(-122.4 < x < -122.25 for x in lons), branches
        assert any(-117.5 < x < -117.35 for x in lons), branches
        bounded = search("starbucks", viewport=spokane, prefix=prefix, bbox=spokane)
        assert bounded and all(-117.5 <= hit["center"][0] <= -117.35 for hit in bounded)
    assert search("space needle", viewport=spokane)[0]["id"] == NEEDLE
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
    with service(args.directory) as host:
        with closing(http.client.HTTPConnection(host, timeout=30)) as connection:
            exercise(connection, args.repeats)


if __name__ == "__main__":
    main()
