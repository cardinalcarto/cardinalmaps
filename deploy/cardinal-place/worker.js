import { escape, lookup } from "./card.js";
import { sharedAddress } from "./public/address.js";
import { sharedPin } from "./public/pin.js";
import { modelFile, voices } from "./voices.js";
import { socialImage, socialTags } from "./preview.js";
import { latestRelease, mapStyle } from "./style.js";

const playPackage = "com.cardinalcarto.cardinal";
const directPackage = playPackage + ".direct";
const source = "https://github.com/cardinalcarto/cardinalmaps";
const obtainium = "https://apps.obtainium.imranr.dev/redirect?r=obtainium://app/" +
  encodeURIComponent(JSON.stringify({
    id: directPackage, url: source, author: "cardinalcarto", name: "Cardinal Maps",
  }));

// Public app-signing fingerprints. Each build trusts only its own signers.
function androidApp(packageName, fingerprints) {
  return {
    relation: ["delegate_permission/common.handle_all_urls"],
    target: {
      namespace: "android_app",
      package_name: packageName,
      sha256_cert_fingerprints: fingerprints,
    },
  };
}

const android = [
  androidApp(directPackage, [
    "43:59:44:DA:ED:1E:4F:2B:06:09:2D:F9:39:C0:6A:EF:D4:03:01:DF:B5:43:02:A4:EC:80:E4:14:06:72:F5:60",
  ]),
  androidApp(playPackage, [
    // Play Console's classical and post-quantum app signing certificates.
    "FF:C0:EF:8E:D7:11:B5:19:E8:D7:65:93:C6:DA:52:37:20:1A:A4:55:F1:CF:8E:35:87:9B:13:38:7C:BB:16:A1",
    "C9:2A:C1:92:EC:1A:C2:83:0F:A0:20:AA:4C:C7:99:F0:F4:4C:E3:9F:09:61:BA:17:7C:37:A1:76:2F:F7:52:27",
  ]),
];
const apple = {
  applinks: {
    details: [{
      appIDs: ["7P2GL6KX8U.com.cardinalcarto.cardinal"],
      components: [{ "/": "/poi/*" }, { "/": "/wof/*" }, { "/": "/address/*" }, { "/": "/pin/*" }, { "/": "/voice/*" }, { "/": "/map/join" }],
    }],
  },
};

function page(status, { title, description, subtitle, map, details, voice, path, invitation }) {
  const handoff = voice || map || invitation;
  return new Response(`<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>${escape(title)} · Cardinal Maps</title>
  ${socialTags({ title, description, path, map })}
  <link rel="apple-touch-icon" href="/vendor/icon.png">
  <link rel="icon" type="image/png" href="/vendor/icon.png">
  ${map ? `<link rel="stylesheet" href="/vendor/maplibre-gl.css">
  <script defer src="/vendor/maplibre-gl-csp.js"></script>
  <script type="module" src="/map.js"></script>` : ""}
  ${voice ? '<script type="module" src="/voice.js"></script>' : ""}
  ${handoff ? '<script type="module" src="/app-link.js"></script>' : ""}
  <link rel="stylesheet" href="/page.css">
</head>
<body>
  <main${voice ? ' class="voice"' : ""}>
    <header>
      <img src="/vendor/icon.png" alt="" width="40" height="40">Cardinal Maps
      ${handoff ? '<a id="open-app" hidden>Open in app</a>' : ""}
    </header>
    ${handoff ? `<p id="open-help" hidden>Didn’t open? Install or update Cardinal Maps, then try again.</p>
    <div id="android-builds" hidden>
      <p>Already installed? Choose where you got Cardinal Maps.</p>
      <a id="open-play">Google Play</a>
      <a id="open-direct">Obtainium or GitHub</a>
    </div>` : ""}
    ${voice ? `
    <div class="drive">
      <h1>Ride with <bdi id="voice-name">a friend</bdi></h1>
      <p>Hear their voice give directions in English. Other languages use the system voice. Links expire 7 days after sharing.</p>
    </div>
    <div class="preview">
      <blockquote></blockquote>
      <button id="play" disabled>Download and play</button>
      <p id="status" role="status">Free preview · 42 MB download for Pocket TTS 18M and the player.</p>
      <a id="install-voice" hidden>Install voice</a>
    </div>
    <p class="premium">Install this voice with <strong>Cardinal Maps Premium</strong>.</p>
    <details class="moderation">
      <summary>Report voice or block creator</summary>
      <p>Only share voices with permission. Impersonation, harassment and offensive content are prohibited.</p>
      <button id="block" disabled>Block creator in this browser</button>
      <p>Reporting suspends this link and sends its decryption key to Cardinal so our moderators can hear the voice.
        We keep a copy of the voice, its key and your report during review, even if the link expires.
        <a href="https://cardinalcarto.com/privacy.html#voice-reports" target="_blank" rel="noopener noreferrer">How we handle reports</a></p>
      <label>Reason <select id="reason">
        <option value="consent">Shared without permission</option>
        <option value="impersonation">Impersonation or harassment</option>
        <option value="offensive">Offensive content</option>
        <option value="other">Other</option>
      </select></label>
      <label>Additional information (optional)
        <textarea id="details" maxlength="1000" rows="4" placeholder="Tell us what happened. Only moderators see this."></textarea>
      </label>
      <button id="report" disabled>Send report and key</button>
      <p id="result" role="status"></p>
    </details>
    <p>Contact <a href="mailto:report@cardinalcarto.com">report@cardinalcarto.com</a></p>` : `
    <h1 dir="auto">${escape(title)}</h1>
    ${subtitle ? `<p class="kind" dir="auto">${escape(subtitle)}</p>` : ""}
    <p dir="auto">${escape(description)}</p>
    ${map ? `<div id="map" aria-label="Map of ${escape(title)}" data-place="${escape(JSON.stringify(map))}"></div>` : ""}`}
    <section>
      ${details ? `<div>${details}</div>` : ""}
      <footer>
        <a class="install" href="${obtainium}">Install Cardinal Maps via Obtainium</a>
        <p>Coming soon to other app marketplaces</p>
      </footer>
    </section>
    <a class="source" href="${source}">Source code</a>
  </main>
</body>
</html>`, {
    status,
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Referrer-Policy": "no-referrer",
      "X-Robots-Tag": "noindex",
      ...(invitation ? { "Cache-Control": "no-store" } : {}),
      "Content-Security-Policy": invitation
        ? "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'"
        : voice
        ? "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'"
        : "default-src 'self'; connect-src 'self' https://tiles.cardinalmaps.co; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'",
    },
  });
}

const missing = () => page(404, { title: "Place not found", description: "This place may no longer be on the map." });

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    if (url.pathname === "/.well-known/assetlinks.json" &&
        (request.method === "GET" || request.method === "HEAD")) {
      return Response.json(android);
    }
    // App Links and Universal Links open the app directly. If it isn't installed, send
    // the browser back to the original page. With no hash in Location the
    // browser preserves the original fragment without the Worker seeing it.
    if (url.hostname === "open.cardinal.place") {
      if (url.pathname === "/.well-known/apple-app-site-association") return Response.json(apple);
      if (/^\/(?:voice\/[0-9a-f]{32}|(?:poi|wof)\/[1-9]\d{0,19})$/.test(url.pathname) ||
          url.pathname === "/map/join" || sharedAddress(url.pathname) || sharedPin(url.pathname)) {
        return Response.redirect("https://cardinal.place" + url.pathname + "?open=1", 302);
      }
      return new Response(null, { status: 404 });
    }
    if (url.pathname === "/api/voices" || url.pathname.startsWith("/api/voices/")) {
      return voices(request, env, url.pathname);
    }
    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response(null, { status: 405, headers: { Allow: "GET, HEAD" } });
    }
    switch (url.pathname) {
      case "/.well-known/apple-app-site-association":
        return Response.json(apple);
      case "/map/join":
        return page(200, {
          invitation: true, path: "/map/join", title: "Shared map invitation",
          description: "Open this link in Cardinal Maps to request access. An editor will review your request.",
          details: `<p>New to Cardinal Maps? Download the app, then open this invitation again on your phone.</p>
            <p>If the link opens in your browser, go to <strong>My Maps</strong> in the app, choose <strong>Join with link</strong> and paste the original invitation.</p>`,
        });
      case "/voice-model/model.gguf":
      case "/voice-model/tokenizer.json":
        return modelFile(url.pathname.split("/").pop());
      case "/style.json":
        try {
          return Response.json(mapStyle(await latestRelease()), {
            headers: { "Cache-Control": "public, max-age=300" },
          });
        } catch {
          return new Response(null, { status: 502 });
        }
      case "/":
        return page(200, { path: "/", title: "Explore with Cardinal Maps", description: "Open a shared place link to see it on the map." });
    }

    if (/^\/voice\/[a-f0-9]{32}$/.test(url.pathname)) {
      return page(200, {
        title: "Ride with a friend",
        description: "Hear English directions in a familiar voice. Try a free preview in your browser.",
        voice: true,
      });
    }

    const image = /^\/preview(\/(?:poi|wof|address|pin)\/[^/]+)\.png$/.exec(url.pathname);
    if (image) return socialImage(request, env, ctx, image[1]);

    try {
      const card = await lookup(url.pathname);
      return card ? page(200, { path: url.pathname, ...card }) : missing();
    } catch {
      return page(502, { title: "Couldn’t load this place", description: "Please try again in a moment." });
    }
  },
};
