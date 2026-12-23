"""Measure the existing Airmail corpus and optionally compare OG source identities."""

import argparse
from collections import Counter
from pathlib import Path
import sys

from loopback import service

HERE = Path(__file__).resolve().parent
EVAL = HERE.parent / "airmail/eval"
sys.path.insert(0, str(EVAL))
import search_eval


def evaluate(base, cases, autocomplete, verbose):
    mode = "autocomplete" if autocomplete else "fixture"
    ranks = []
    for region, query, flags, expected in cases:
        params = dict(flags, geometry="point", limit=10)
        if autocomplete:
            params.update(prefix="true", typos="true")
        hits = search_eval.search(base, query, params)
        rank = next((i for i, hit in enumerate(hits, 1)
                     if search_eval.matches(hit, expected)), None)
        ranks.append(rank)
        if verbose:
            names = [h["name"] for h in hits[:3]]
            print(mode, region, query, rank or "-", names, sep="\t")
    for k in (1, 5, 10):
        found = sum(r is not None and r <= k for r in ranks)
        print(f"{mode} hits@{k} {found}/{len(ranks)}")
    print(f"{mode} MRR@10 {sum(1 / r for r in ranks if r) / len(ranks):.3f}")


def compare_source(base, features, results):
    if not features or not results:
        if features:
            return "only OG"
        return "only Cardinal" if results else "both empty"
    source = features[0]["properties"]["id"]
    osm = results[0].get("osm")
    # A WOF record has no common source ID. A shared name alone proves
    # nothing about identity, especially across regions or languages.
    if not osm or not source.startswith("osm:"):
        return "no shared ID scheme"
    for i, hit in enumerate(results, 1):
        ref = hit.get("osm")
        if ref and source == f"osm:{ref['type']}:{ref['id']}":
            return "same OSM ID" if i == 1 else "OG first in Cardinal 2-10"
    _, kind, number = source.split(":")
    identity = f"osm:{kind}/{number}"
    resolved = search_eval.fetch(f"{base}/v1/place", {"id": identity, "geometry": "point"})
    return "OG first outside Cardinal 10" if resolved else "OG first missing from catalog"


def compare(base, native, verbose):
    counts = Counter()
    for q in (HERE / "prefixes.txt").read_text().splitlines():
        for focus in (None, "-122.325,47.625"):
            flags = dict(q=q, limit=10, lang="en")
            if focus:
                flags["focus"] = focus
            og = search_eval.fetch(f"{native}/autocomplete", flags)["features"]
            params = dict(flags, prefix="true", typos="true", geometry="point")
            results = search_eval.fetch(f"{base}/v1/search", params)["results"]
            outcome = compare_source(base, og, results)
            counts[outcome] += 1
            if verbose:
                print(q, focus, outcome, og[0]["properties"]["id"] if og else "-",
                      results[0]["id"] if results else "-", sep="\t")
    print("OG autocomplete first result, with and without a Seattle focus")
    for outcome, count in sorted(counts.items()):
        print(f"  {outcome} {count}/{counts.total()}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--region", help="restrict the Airmail corpus, e.g. wa")
    parser.add_argument("--reference", action="store_true", help="also run the OG HTTP example")
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args()
    cases = search_eval.load_cases(EVAL / "search.tsv", args.region)
    if not cases:
        parser.error("no matching cases")
    with service(args.directory) as host:
        base = f"http://{host}"
        for autocomplete in (False, True):
            evaluate(base, cases, autocomplete, args.verbose)
        if args.reference:
            with service(args.directory, native=True) as og:
                compare(base, f"http://{og}", args.verbose)


if __name__ == "__main__":
    main()
