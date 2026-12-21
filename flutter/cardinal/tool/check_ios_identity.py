#!/usr/bin/env python3
"""Verify the exported app and its Live Activity belong to the selected install."""

import argparse
import plistlib
from zipfile import ZipFile


def check(ipa, beta):
    bundle = "com.cardinalcarto.cardinal.beta" if beta else "com.cardinalcarto.cardinal"
    scheme = "cardinal-beta" if beta else "cardinal"
    name = "Cardinal Beta" if beta else "Cardinal"
    with ZipFile(ipa) as archive:
        root = "Payload/Runner.app/"
        app = plistlib.loads(archive.read(root + "Info.plist"))
        widget = plistlib.loads(archive.read(root + "PlugIns/GoActivity.appex/Info.plist"))

    for info, expected in [(app, bundle), (widget, bundle + ".GoActivity")]:
        if info["CFBundleIdentifier"] != expected:
            raise SystemExit(f"Expected {expected}, got {info['CFBundleIdentifier']}")
        if info["CFBundleDisplayName"] != name:
            raise SystemExit(f"Unexpected display name for {expected}")

    schemes = {s for entry in app["CFBundleURLTypes"] for s in entry["CFBundleURLSchemes"]}
    if schemes != ({scheme} if beta else {scheme, "geo", "geo-navigation"}):
        raise SystemExit(f"Unexpected URL schemes for {bundle}: {sorted(schemes)}")
    if widget["CardinalURLScheme"] != scheme:
        raise SystemExit(f"GoActivity does not link to {bundle}")
    print(f"Verified {name} and GoActivity ({bundle})")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("flavor", choices=["stable", "beta"])
    parser.add_argument("ipa")
    args = parser.parse_args()
    check(args.ipa, args.flavor == "beta")
