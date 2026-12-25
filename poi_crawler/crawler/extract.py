"""Extract candidate facts. Preserve conflicting schedules separately."""

from collections import defaultdict
import json
import re

import phonenumbers
from bs4 import BeautifulSoup
from yarl import URL

from . import hours, ads, qwen
from .web import absolute

PRICE_RANGE = re.compile(r"\${1,4}")
PHONE = re.compile(r"\+?(?:[0-9]|\([0-9]+\))(?:[ ./-]?(?:[0-9]|\([0-9]+\)))*")


def valid_phone(value, country=""):
    if len(value) > 64 or not PHONE.fullmatch(value):
        return False
    digits = [c for c in value if c.isdigit()]
    if not 6 <= len(digits) <= 15 or len(set(digits)) == 1:
        return False
    # A national number without a country has no unambiguous numbering plan.
    region = country.upper()
    if not value.startswith("+") and region not in phonenumbers.SUPPORTED_REGIONS:
        return True
    try:
        return phonenumbers.is_valid_number(phonenumbers.parse(value, region or None))
    except phonenumbers.NumberParseException:
        return False


PAYMENTS = {
    "cash": "cash",
    "credit card": "credit_cards",
    "credit cards": "credit_cards",
    "debit card": "debit_cards",
    "debit cards": "debit_cards",
    "visa": "visa",
    "mastercard": "mastercard",
    "master card": "mastercard",
    "amex": "american_express",
    "american express": "american_express",
    "discover": "discover_card",
    "apple pay": "apple_pay",
    "google pay": "google_pay",
    "contactless": "contactless",
    "check": "cheque",
    "checks": "cheque",
    "cheque": "cheque",
    "paypal": "paypal",
}
SOCIAL = {
    "facebook.com": "facebook",
    "instagram.com": "instagram",
    "twitter.com": "twitter",
    "x.com": "twitter",
    "youtube.com": "youtube",
    "tiktok.com": "tiktok",
    "linkedin.com": "linkedin",
}
LINKS = {
    "menu": "website:menu",
    "food": "website:menu",
    "view menu": "website:menu",
    "order online": "website:orders",
    "order now": "website:orders",
    "online ordering": "website:orders",
    "reserve": "website:reservation",
    "book a table": "website:reservation",
    "reservations": "website:reservation",
    "reserve a table": "website:reservation",
}


def many(value):
    return value if isinstance(value, list) else [value]


def entities(soup):
    for script in soup.find_all(
        "script", type=re.compile("^application/ld\\+json", re.I)
    ):
        try:
            items = list(many(json.loads(script.string or "")))
        except (ValueError, RecursionError):
            continue
        while items:
            item = items.pop()
            if isinstance(item, dict):
                for k in ("@graph", "mainEntity", "publisher", "location"):
                    if k in item:
                        items.extend(many(item[k]))
                kinds = [
                    v.rsplit("/", 1)[-1]
                    for v in many(item.get("@type"))
                    if isinstance(v, str)
                ]
                if any(
                    k
                    in (
                        "Article",
                        "Person",
                        "NewsArticle",
                        "Product",
                        "Review",
                        "Event",
                        "BreadcrumbList",
                    )
                    for k in kinds
                ):
                    continue
                yield item
    # Common flat Microdata fields. Keep unrelated scopes separate.
    for scope in soup.select('[itemscope][itemtype*="schema.org/"]'):
        if scope.find_parent(attrs={"itemscope": True}):
            continue
        fields = defaultdict(list)
        for node in scope.select("[itemprop]"):
            if node.find_parent(attrs={"itemscope": True}) is scope:
                fields[node["itemprop"]].append(
                    node.get("content")
                    or node.get("datetime")
                    or node.get("href")
                    or node.get("src")
                    or node.get_text(" ", strip=True)
                )
        yield fields


def extract(response, url, *, for_model=False):
    try:
        html = response.body.decode(response.charset or "utf-8", "replace")
    except (LookupError, UnicodeError):
        html = response.body.decode("utf-8", "replace")
    soup = BeautifulSoup(html, "html.parser")
    signals = ads.evidence(soup, url)
    values = defaultdict(set)
    media = {}
    points = set()
    schedules = set()
    structured = []

    def add(key, value):
        if (
            isinstance(value, str)
            and 0 < len(value.strip()) <= 1024
            and value.isprintable()
            and ";" not in value
        ):
            values[key].add(value.strip())

    def point(x, y):
        try:
            lon, lat = float(x), float(y)
            if -180 <= lon <= 180 and -90 <= lat <= 90:
                points.add((lon, lat))
        except (ValueError, TypeError, OverflowError):
            pass

    def photo(kind, link):
        if target := absolute(link, url):
            if re.search(r"(?:^|[./_+ -])logo(?:[./_+ -]|$)", URL(target).path, re.I):
                kind = "logo"
            if kind == "logo" or target not in media:
                media[target] = kind

    def contact(key, value):
        if key == "phone" and valid_phone(value):
            add("contact:phone", value)
        if key == "email" and re.fullmatch(r"[^\s@?]+@[^\s@?]+\.[^\s@?]+", value):
            add("contact:email", value)

    def social(link):
        if target := absolute(link, url):
            u = URL(target)
            network = SOCIAL.get(u.raw_host.removeprefix("www."))
            if (
                network
                and u.path.strip("/")
                and not re.match(r"/(?:share|sharer|intent|login|dialog)", u.path)
            ):
                add("contact:" + network, target)

    def action(key, link):
        if target := absolute(link, url):
            add(key, target)
            if key == "website:reservation":
                add("reservation", "yes")

    for item in entities(soup):
        if for_model:
            for key in ("openingHours", "openingHoursSpecification"):
                if key in item:
                    structured.append(item[key])
        for g in many(item.get("geo", item)):
            if isinstance(g, dict):
                point(g.get("longitude"), g.get("latitude"))
        for key in (
            "telephone",
            "email",
            "priceRange",
            "paymentAccepted",
            "sameAs",
            "hasMenu",
            "menu",
            "acceptsReservations",
            "logo",
            "image",
            "photo",
            "url",
        ):
            for v in many(item.get(key)):
                if isinstance(v, dict):
                    v = v.get("contentUrl") or v.get("url")
                if isinstance(v, bool) and key == "acceptsReservations":
                    add("reservation", "yes" if v else "no")
                if not isinstance(v, str):
                    continue
                v = v.strip()
                if key == "telephone":
                    contact("phone", v)
                elif key == "email":
                    contact("email", v)
                elif key == "priceRange" and PRICE_RANGE.fullmatch(v):
                    add("price_range", v)
                elif key == "paymentAccepted":
                    for part in re.split(r"[,;/|]|\band\b", v.lower()):
                        if method := PAYMENTS.get(part.strip()):
                            add("payment:" + method, "yes")
                elif key == "sameAs":
                    social(v)
                elif key in ("menu", "hasMenu") and v.startswith(
                    ("https://", "http://", "/")
                ):
                    action("website:menu", v)
                elif key == "acceptsReservations":
                    if v.lower() in ("yes", "true", "no", "false"):
                        add(
                            "reservation",
                            "yes" if v.lower() in ("yes", "true") else "no",
                        )
                    elif v.startswith(("https://", "http://", "/")):
                        action("website:reservation", v)
                elif key in ("logo", "image", "photo"):
                    photo("logo" if key == "logo" else "photo", v)
                elif key == "url" and v.startswith(("https://", "http://")):
                    add("website", absolute(v))
        if "openingHours" in item:
            if schedule := hours.parse(
                " ".join(s for s in many(item["openingHours"]) if isinstance(s, str))
            ):
                schedules.add(schedule)
        if "openingHoursSpecification" in item:
            try:
                if schedule := hours.specifications(
                    many(item["openingHoursSpecification"])
                ):
                    schedules.add(schedule)
            except ValueError:
                pass
    for geo in soup.select('[itemprop="geo"]'):

        def coordinate(field):
            tag = geo.find(attrs={"itemprop": field})
            if tag:
                return tag.get("content") or tag.get_text(strip=True)

        point(coordinate("longitude"), coordinate("latitude"))
    for tag in soup.select('meta[property="og:image"],meta[name="twitter:image"]'):
        photo("photo", tag.get("content"))
    for tag in soup.select('link[rel~="canonical"]'):
        add("website", absolute(tag.get("href"), url))
    for tag in soup.select("img[alt]"):
        if re.search(r"\blogo\b", tag["alt"], re.I):
            photo("logo", tag.get("src"))
    for a in soup.select("a[href]"):
        href = a["href"].strip()
        if href[:4].lower() == "tel:":
            contact("phone", href[4:].removeprefix("//").strip())
        elif href.startswith("mailto:"):
            contact("email", href[7:].split("?")[0])
        elif href and not href.startswith("#"):
            social(href)
            if key := LINKS.get(a.get_text(" ", strip=True).lower()):
                action(key, href)
    for match in re.finditer(
        r'"mapLat"\s*:\s*(-?[\d.]+)\s*,\s*"mapLng"\s*:\s*(-?[\d.]+)', html
    ):
        point(match[2], match[1])
    visible = hours.visible(soup)
    facts = {k: next(iter(v)) for k, v in values.items() if len(v) == 1}
    if len(visible) == 1:
        facts["opening_hours"] = visible[0]
    elif not visible and len(schedules) == 1:
        facts["opening_hours"] = next(iter(schedules))
    images = []
    for kind, limit in (("logo", 2), ("photo", 4)):
        images.extend([(k, u) for u, k in media.items() if k == kind][:limit])
    info = {
        "facts": facts,
        "visible": visible,
        "structured": sorted(schedules),
        "points": sorted(points),
        "images": images,
    }
    if for_model:
        info["context"] = qwen.context(soup, structured)
    return info, signals
