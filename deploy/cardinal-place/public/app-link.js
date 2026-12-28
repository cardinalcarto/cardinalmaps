import { sharedAddress } from "./address.js";
import { sharedPin } from "./pin.js";

// Only construct handoffs for the same paths that the phone accepts. Never
// interpolate raw fragments or query parameters into Android's Intent grammar.
const keyPattern = /^[\w-]{42}[AEIMQUYcgkosw048]$/;

// Old fragments may include a mutable name. Discard it even on handoff.
export function voiceFragment(hash) {
  const [key] = hash.slice(1).split("&name=");
  return keyPattern.test(key) ? { key } : null;
}

export function onIOS(browser) {
  return /iPhone|iPad|iPod/i.test(browser.userAgent) ||
    (browser.platform === "MacIntel" && browser.maxTouchPoints > 1);
}

// A fallback can target a specific installation, but an untrusted URL must
// never choose an arbitrary package to receive a private sharing fragment.
const packages = new Map([
  ["play", "com.cardinalcarto.cardinal"],
  ["direct", "com.cardinalcarto.cardinal.direct"],
  ["test", "com.cardinalcarto.cardinal.test.direct"],
]);

export function appLink(url, android, build = url.searchParams.get("app")) {
  const path = url.pathname;
  let hash = "";
  if (path === "/map/join") {
    // Version 1, request access only, exactly 130 bytes of canonical base64url.
    if (!/^#AQ[A-D][\w-]{170}[AQgw]$/.test(url.hash)) return null;
    hash = url.hash;
  } else if (/^\/voice\/[0-9a-f]{32}$/.test(path)) {
    const voice = voiceFragment(url.hash);
    if (!voice) return null;
    hash = "#" + voice.key;
  } else if (!/^\/(poi|wof)\/[1-9]\d{0,19}$/.test(path) &&
      !sharedAddress(path) && !sharedPin(path)) {
    return null;
  }

  // A different associated host lets the OS open the user's verified build.
  const target = android && packages.get(build);
  if (!target) return "https://open.cardinal.place" + path + hash;
  const fallback = "https://cardinal.place" + path + (build === "test" ? "?app=test&open=1" : "?open=1") + hash;
  // Android parses the final #Intent section and preserves the earlier
  // fragment in the HTTPS URI. The fallback keeps it after # as well.
  return `intent://cardinal.place${path}${hash}#Intent;scheme=https;package=${target};` +
    `S.browser_fallback_url=${encodeURIComponent(fallback)};end`;
}

// A failed address check makes the pin canonical. Hand off only those
// coordinates, even to older apps, while retaining the user's build choice.
export function handoffUrl(href, canonical) {
  const url = new URL(href);
  if (url.pathname.startsWith("/address/") && canonical) {
    const path = new URL(canonical).pathname;
    if (sharedPin(path)) url.pathname = path;
  }
  return url;
}

if (typeof document !== "undefined") {
  // A second link to the same ID may differ only in its key or label.
  if (location.pathname.startsWith("/voice/") || location.pathname === "/map/join") {
    window.addEventListener("hashchange", () => location.reload());
  }
  const url = handoffUrl(location.href, document.querySelector('link[rel="canonical"]')?.href);
  const android = /Android/i.test(navigator.userAgent);
  const ios = onIOS(navigator);
  const href = appLink(url, android);
  if (href && (android || ios)) {
    for (const link of document.querySelectorAll("#open-app, #install-voice")) {
      link.href = href;
      link.hidden = false;
    }
    if (url.searchParams.get("open") === "1") {
      if (android && !url.searchParams.has("app")) {
        document.querySelector("#open-play").href = appLink(url, true, "play");
        document.querySelector("#open-direct").href = appLink(url, true, "direct");
        document.querySelector("#android-builds").hidden = false;
      } else {
        document.querySelector("#open-help").hidden = false;
      }
    }
  }
}
