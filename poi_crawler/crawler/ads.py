"""Passive evidence of publisher advertising. Never fetch an ad or execute scripts."""

import re

from yarl import URL

from .web import absolute

PUBLISHER = re.compile(r"ca-pub-\d{16}")
SCRIPTS = {
    ("pagead2.googlesyndication.com", "/pagead/js/adsbygoogle.js"): "adsense",
    ("securepubads.g.doubleclick.net", "/tag/js/gpt.js"): "google-publisher-tag",
    ("www.googletagservices.com", "/tag/js/gpt.js"): "google-publisher-tag",
    ("widgets.outbrain.com", "/outbrain.js"): "outbrain",
}


def evidence(soup, base):
    # A publisher script and an ad unit may corroborate one another.
    # Preserve the separate markers but deduplicate repeated placements.
    found = set()

    def adsense(marker, client):
        found.add(
            (
                "adsense",
                marker,
                client if client and PUBLISHER.fullmatch(client) else "",
            )
        )

    for script in soup.find_all("script"):
        if src := absolute(script.get("src"), base):
            url = URL(src)
            key = (url.raw_host, url.path)
            network = SCRIPTS.get(key)
            if url.raw_host == "cdn.taboola.com" and url.path.endswith("/loader.js"):
                network = "taboola"
            if network == "adsense":
                adsense(
                    "publisher-script",
                    url.query.get("client") or script.get("data-ad-client"),
                )
            elif network:
                found.add((network, "publisher-script", ""))
        elif script.string:
            if re.search(r"\bgoogletag\s*\.\s*defineSlot\s*\(", script.string):
                found.add(("google-publisher-tag", "defineSlot", ""))
            if "//cdn.taboola.com/" in script.string and "_taboola" in script.string:
                found.add(("taboola", "inline-loader", ""))
            if "//widgets.outbrain.com/outbrain.js" in script.string:
                found.add(("outbrain", "inline-loader", ""))
    for unit in soup.find_all("ins", class_="adsbygoogle"):
        adsense("ad-unit", unit.get("data-ad-client"))
    if soup.find(class_="OUTBRAIN", attrs={"data-widget-id": True}):
        found.add(("outbrain", "widget", ""))
    return sorted(found)
