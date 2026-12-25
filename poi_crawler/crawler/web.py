"""One HTTP policy for pages, robots, redirects and media."""

import asyncio
import ipaddress
import re
import socket
import time
from collections import OrderedDict
from dataclasses import dataclass
from email.utils import parsedate_to_datetime
from weakref import WeakValueDictionary

import aiohttp
from protego import Protego
from yarl import URL

AGENT = "CardinalPOI"
REDIRECT = {301, 302, 303, 307, 308}


class Skip(Exception):
    """An expected failure of an individual request."""


def valid_host(host):
    # yarl permits spaces and other non-DNS characters in a host that the
    # POI service's URL parser rejects. Check the ASCII (IDNA) form.
    name = host.removesuffix(".")
    if ":" in host or re.fullmatch(r"[0-9]+|0x[0-9a-f]*", name.rsplit(".", 1)[-1]):
        try:
            ipaddress.ip_address(name)
        except ValueError:
            return False
        return "%" not in host
    return len(name) <= 253 and all(
        re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", label)
        for label in name.split(".")
    )


def absolute(value, base=None):
    if not isinstance(value, str) or not value.strip() or len(value) > 4096:
        return None
    value = value.strip()
    try:
        if base:
            url = URL(base).join(URL(value))
        else:
            url = URL(value if "://" in value else "https://" + value.lstrip("/"))
        if (
            url.scheme not in ("https", "http")
            or not url.host
            or url.raw_user is not None
            or url.port not in (80, 443)
            or not valid_host(url.raw_host)
            or "\\" in value
        ):
            return None
        result = str(url.with_fragment(None))
        return result if len(result) <= 4096 else None
    except (ValueError, UnicodeError, TypeError):
        return None


def site_key(url):
    """Match scheme, www, trailing slash and campaign variants without losing branch IDs."""
    u = URL(url)
    host = u.raw_host.rstrip(".").removeprefix("www.")
    query = [
        (k, v)
        for k, v in u.query.items()
        if not k.lower().startswith("utm_") and k.lower() not in {"gclid", "fbclid"}
    ]
    return (
        host
        + u.raw_path.rstrip("/")
        + (("?" + u.with_query(query).raw_query_string) if query else "")
    )


def public_socket(info):
    # Check the actual connect address. A preflight DNS lookup alone can race a DNS change.
    family, kind, proto, _, addr = info
    ip = ipaddress.ip_address(addr[0])
    ip = getattr(ip, "ipv4_mapped", None) or ip
    if not ip.is_global or ip.is_multicast or ip.is_reserved:
        raise OSError("non-public address")
    return socket.socket(family, kind, proto)


def session(contact):
    return aiohttp.ClientSession(
        headers={
            "User-Agent": f"{AGENT}/1.0 (+{contact})",
            "Accept-Encoding": "identity",
        },
        connector=aiohttp.TCPConnector(socket_factory=public_socket, force_close=True),
        cookie_jar=aiohttp.DummyCookieJar(),
        auto_decompress=False,
        timeout=aiohttp.ClientTimeout(total=20, connect=8),
    )


@dataclass
class Response:
    status: int
    body: bytes
    location: str | None = None
    charset: str | None = None


class Web:
    def __init__(self, client, host_rps, total_rps):
        self.client = client
        self.host_interval = 1 / host_rps
        self.interval = 1 / total_rps
        self.hosts = WeakValueDictionary()
        self.origins = WeakValueDictionary()
        self.last = {}
        self.retry = {}
        self.next_global = 0
        self.next_gc = 0
        self.global_lock = asyncio.Lock()
        self.rules = OrderedDict()

    async def request(self, url, limit, delay=0):
        host = URL(url).raw_host.rstrip(".")
        async with self.hosts.setdefault(host, asyncio.Lock()):
            now = time.monotonic()
            if self.retry.get(host, 0) > now:
                raise Skip("host backoff")
            wait = self.last.get(host, -1e10) + max(self.host_interval, delay) - now
            if wait > 0:
                await asyncio.sleep(wait)
            async with self.global_lock:
                await asyncio.sleep(max(0, self.next_global - time.monotonic()))
                now = time.monotonic()
                self.next_global = now + self.interval
                self.last[host] = now
                if now >= self.next_gc:
                    self.next_gc = now + 600
                    self.last = {
                        k: v
                        for k, v in self.last.items()
                        if now - v < max(86400, self.host_interval)
                    }
                    self.retry = {k: v for k, v in self.retry.items() if now < v}
            async with self.client.get(url, allow_redirects=False) as r:
                if r.status in (429, 503):
                    retry = r.headers.get("Retry-After", "")
                    try:
                        seconds = (
                            int(retry)
                            if retry.isdigit()
                            else parsedate_to_datetime(retry).timestamp() - time.time()
                        )
                    except (ValueError, TypeError, OverflowError, OSError):
                        seconds = 60
                    self.retry[host] = time.monotonic() + max(60, min(seconds, 86400))
                if r.status != 200:
                    return Response(r.status, b"", r.headers.get("Location"))
                if r.headers.get("Content-Encoding", "identity").lower() != "identity":
                    raise Skip("unsupported encoding")
                body = bytearray()
                async for block in r.content.iter_chunked(65536):
                    body.extend(block)
                    if len(body) > limit:
                        raise Skip("size limit")
                return Response(200, bytes(body), charset=r.charset)

    async def robots(self, origin):
        async with self.origins.setdefault(origin, asyncio.Lock()):
            if origin in self.rules:
                expires, rules = self.rules[origin]
                if time.monotonic() < expires:
                    self.rules.move_to_end(origin)
                    return rules
            url = origin + "/robots.txt"
            for _ in range(6):
                r = await self.request(url, 1024 * 1024)
                if r.status in (404, 410):
                    rules = Protego.parse("")
                elif r.status == 200:
                    rules = Protego.parse(r.body.decode("utf-8-sig", "replace"))
                elif r.status in REDIRECT and (url := absolute(r.location, url)):
                    continue
                else:
                    raise Skip(f"robots HTTP {r.status}")
                self.rules[origin] = (time.monotonic() + 86400, rules)
                if len(self.rules) > 512:
                    self.rules.popitem(last=False)
                return rules
            raise Skip("robots redirect limit")

    async def get(self, url, limit):
        for _ in range(6):
            rules = await self.robots(str(URL(url).origin()))
            if not rules.can_fetch(url, AGENT):
                raise Skip("robots denied")
            delay = rules.crawl_delay(AGENT) or 0
            rate = rules.request_rate(AGENT)
            if rate and rate.requests:
                delay = max(delay, rate.seconds / rate.requests)
            if delay > 60:
                raise Skip("long crawl delay")
            r = await self.request(url, limit, delay)
            if r.status == 200:
                return url, r
            if r.status not in REDIRECT or not (url := absolute(r.location, url)):
                raise Skip(f"HTTP {r.status}")
        raise Skip("redirect limit")
