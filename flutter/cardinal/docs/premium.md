# Premium: entitlement states and gated surfaces

Status: built on `revenuecat-gating` (2026-11-28) from the decisions of 2026-11-23 and
2026-11-28. Store and dashboard setup: `docs/premium-setup-checklist.md` at the repo root.

One RevenueCat entitlement, `premium` (`premiumEntitlement` in `lib/premium/purchases.dart`),
granted by one monthly subscription with a free trial. Client-side only: the app trusts
RevenueCat's `CustomerInfo`, cached or fresh. Anonymous app user IDs, no login.

## Which store a build buys from

| Build | App ID | Key define | Purchase path |
| --- | --- | --- | --- |
| Android, `--flavor play` | `com.cardinalcarto.cardinal` | `CARDINAL_REVENUECAT_ANDROID_KEY` | Google Play Billing via RevenueCat |
| Android, `--flavor sideload` | `com.cardinalcarto.cardinal.direct` | `CARDINAL_REVENUECAT_SIDELOAD_KEY` (`strp_…`) | Web Billing (Stripe) in the browser, through RevenueCat's REST API: see [The sideload flavor](#the-sideload-flavor-web-billing) |
| iOS | `com.cardinalcarto.cardinal` | `CARDINAL_REVENUECAT_IOS_KEY` | App Store via RevenueCat |
| Any build without its key; Linux, macOS, Windows | | none | none: unavailable |

The sideload flavor is its own app ID, so it's its own app in the RevenueCat project, with
its own key. `cardinalAppIdSuffix` composes with it: `com.cardinalcarto.cardinal.offlinetest.direct`.

A RevenueCat Test Store key goes in the same define for profile builds against the Test
Store. There is no debug unlock in any build.

The sideload flavor is for de-Googled phones, so it doesn't use the RevenueCat SDK at all:
the SDK runs on Play Billing and doesn't accept a `strp_` key. Its own section is below.

## Entitlement status (`EntitlementStatus`, `lib/premium/entitlements.dart`)

| State | Meaning |
| --- | --- |
| `unavailable` | No key for this build or platform. Never changes. |
| `loading` | Configured; no `CustomerInfo` yet. The first answer usually comes from RevenueCat's disk cache in milliseconds. |
| `active` | `premium` is in the active entitlements. |
| `inactive` | It isn't, or there's no answer and asking failed. |

`offline` is a flag on `active` and `inactive`: the last ask failed and the state is what
RevenueCat last gave (its cache), or, with nothing ever given, `inactive`. It's trusted:
`active` + `offline` unlocks exactly as `active` does.

Transitions:

| From | Event | To |
| --- | --- | --- |
| (start) | no key / unsupported platform | `unavailable` |
| (start) | key present | `loading` |
| `loading` | `CustomerInfo` with `premium` | `active` |
| `loading` | `CustomerInfo` without `premium` | `inactive` |
| `loading` | asking fails (offline, no cache) | `inactive` + `offline` |
| `active`/`inactive` | an update from RevenueCat (listener: purchase, renewal, expiry, refund, foreground refresh) | `active`/`inactive` per the update, `offline` cleared |
| `active`/`inactive` | a refresh fails | same state + `offline` |
| any but `unavailable` | purchase or restore completes with `premium` | `active` |

## The paywall (`PaywallController`, `lib/premium/paywall.dart`)

| State | Shown | Next |
| --- | --- | --- |
| `unavailable` | "Subscriptions aren't available in this build." and Close | — |
| `loading` | Title, the feature's line, a price line kept blank at its height, the buy button disabled | `ready` / `offerFailed` |
| `offerFailed` | "Couldn't reach the store." in the price line; the buy button reads Try again | `loading` |
| `ready` | Price from Offerings ("Free for 1 week, then $X/month"), Start free trial (or Subscribe without a trial), Restore purchases, Manage subscription if the customer has a management URL | `purchasing` / `restoring` |
| `purchasing` | The buy button holds a spinner at its own size; every button is disabled | `done` / `ready` + message |
| `restoring` | The restore button holds a spinner; every button is disabled | `done` / `ready` + message |
| `done` | The sheet closes, answering true | — |

Under the renewal note, in every state that can buy: Privacy policy and Terms of service
(App Store guideline 3.1.2).

Purchase outcomes: success → `done`; cancelled → `ready`, no message; pending payment →
`ready` + "Your payment is pending…"; already subscribed → restore runs; network →
`ready` + "Couldn't reach the store."; anything else → `ready` + "The purchase didn't
go through." Restore outcomes: `premium` found → `done`; not found → `ready` + "No
subscription found."; failure → `ready` + the message. The entitlement turning active
while the sheet is open, from any cause, also closes it with true.

The message has a two-line slot that's always there, and the price line its own, so
nothing in the sheet moves when the offer, an error or a spinner arrives.

## Gated surfaces in each state

| Surface | `unavailable` | `loading` | `inactive` (± offline) | `active` (± offline) |
| --- | --- | --- | --- | --- |
| Topo row in the style picker | badge; tap opens paywall (unavailable) | badge slot reserved, badge hidden; tap opens paywall, which closes itself if the answer is `active` | badge; tap opens paywall; buying chooses Topo | no badge (slot kept); tap chooses Topo |
| Topo's ft/m control | as the row: it chooses Topo, so it opens the paywall | as the row | as the row | sets units |
| Satellite row in the style picker | as Topo's row | as Topo's row | as Topo's row; buying chooses Satellite | as Topo's row; tap chooses Satellite |
| Satellite row, build without `CARDINAL_SATELLITE_TILEJSON` or offline mode on | disabled, with why under its name (below); badge as in this state; no paywall | same | same | same |
| Map style at launch, stored Topo or Satellite | Streets, stored | waits for the first answer before the map starts (up to 2 s; usually RevenueCat's cache, in milliseconds); still `loading` → kept this session | Streets, stored | kept |
| Map style at launch, stored Satellite, build without it | Streets, stored, without waiting for the store | same | same | same |
| Map style mid-session | never changed by entitlement changes | — | — | — |
| Nearby Transit from elsewhere (stub; GPS stays free) | `unlockPremium` opens paywall | same | same | allowed |
| Settings: status line (subtitle of "Cardinal Premium", always one line) | "Not available in this build" | "Checking…" | "Not subscribed" | "Subscribed" |
| Settings: second row | none | Subscribe, disabled | Subscribe: opens the paywall | Manage subscription: CustomerInfo's management URL, else the store's subscriptions page |
| Settings: third row | none | Restore purchases, disabled | Restore purchases | Restore purchases |

The badge fades in and out (150 ms) in a slot of fixed size beside the label, so rows
never reflow when the answer arrives.

### The Satellite row

The third style, after Topo, in both layouts (Material rows, iOS grouped list). Premium
exactly as Topo is; it also needs the imagery provider's TileJSON URL, key included
(`CARDINAL_SATELLITE_TILEJSON`), and the network. The imagery comes straight from the
provider (Stadia Maps today), so the gate is the app's only: no server checks the
entitlement, and the key, which ships in the app, can be extracted from it, which is
accepted. The provider sees each viewer's IP address and the area they look at.

| State | When | Shown | Tap |
| --- | --- | --- | --- |
| Unavailable build | no `CARDINAL_SATELLITE_TILEJSON` | faint, "Not available in this build" under the name (the wording of Settings' status line for a build without a store), badge per the entitlement | nothing |
| Locked | built with it, offline mode off, `premium` not active (`inactive`, `unavailable`, or `loading` with the badge hidden) | badge | the paywall (for `unavailable`, "Subscriptions aren't available in this build."); buying chooses Satellite |
| Available | built with it, offline mode off, `active` | no badge (slot kept) | chooses Satellite |
| Offline mode | built with it, offline mode on, any entitlement | faint, "Needs internet" under the name, badge per the entitlement | nothing (no paywall) |
| Chosen, then offline mode | stored Satellite, offline mode turned on | the map shows Streets, and the picker ticks Streets, the style shown; the row as in Offline mode; Satellite stays stored | Streets stores Streets; with offline mode off again, the map and the tick go back to Satellite |

An unavailable build wins over offline mode. The rows keep their 64-point height in
every state, so a reason appearing moves nothing outside the row; offline mode is read
before the rows are shown, so it doesn't change them as it arrives. On iOS a reason is
the tile's subtitle. The sheet's placeholder is as tall as its rows, all four.

Why Satellite stays stored through offline mode: offline mode is a temporary switch, and
turning it off should put back the map that was there, as navigation's temporary
driving style does. Streets is shown, not stored; only choosing Streets stores it. A
lapse is still handled once, at launch.

What Satellite draws, and how the imagery's terms are kept, is in
`docs/offline-mode.md` (Satellite).

## Settings (`lib/settings/settings_page.dart`)

A full-screen page at `/settings`, opened by the app's picture in a circle at the map's top
start corner (`SettingsButton`), which fades with the map's other controls
(`FadesWithSheet`). Material list under an app bar on Android, grouped list under a
navigation bar on iOS. Three sections: General (offline mode's switch, as on the Offline
tab; see `docs/offline-mode.md`), Subscription (rows above) and About (version, Privacy
policy, Terms of service, Open-source licenses, Source code; the URLs are in `config.dart`).

The Subscription section has the same three rows in `loading`, `inactive` and `active`, so
nothing moves when the answer arrives; only `unavailable`, which never changes, has just
the status line. Subscribe opens the paywall (`showPaywall`); Restore goes through
`Entitlements.restore`, as the paywall's does, with a spinner in a slot the row always
keeps and a toast for "No subscription found." or a failure.

## The sideload flavor (Web Billing)

Status: **proposed** (2026-12-05), not built. 0.4.0's sideload build configured the SDK
with the `strp_` key, which the SDK refused ("The specified API Key is not recognized"),
and its paywall said subscriptions weren't available, as designed then.

The sideload flavor talks to RevenueCat itself: `SideloadPurchases`, a `PurchasesService`
over RevenueCat's REST API with the Web Billing app's `strp_` key. `purchases_flutter` is
still compiled into the APK (plugins can't be left out per flavor), but nothing calls it,
so Play Billing never starts.

| What | How |
| --- | --- |
| Customer | A random UUID made on first launch and kept in SharedPreferences: anonymous, but RevenueCat sees it as an ordinary app user ID (not `$RCAnonymousID:…`), so Web Purchase Links take it and redemption follows the project's restore behaviour (below). Android's backup (Seedvault on de-Googled phones) keeps it with the app's data; `allowBackup` stays at its default. |
| Entitlement | `GET /v1/subscribers/{id}`: `premium` is active if its `expires_date` is null or after the response's `request_date`. Management URL from `management_url`. |
| Cache | The last answer (active, management URL, when) in SharedPreferences, read at start before asking: the cache answers `info()` as RevenueCat's disk cache does for the other stores, and it's trusted offline, as theirs is. |
| Asking again | At start; when the app comes back to the front, if the last answer is over 5 minutes old; always on return from checkout and after a link. |
| Price | The current offering's metadata (`GET /v1/subscribers/{id}/offerings`), `price` and `trial` keys set in the dashboard: Offerings carry no Stripe prices. |
| Buying | The Web Purchase Link, `CARDINAL_REVENUECAT_SIDELOAD_PURCHASE_LINK` + `/` + the customer, in the browser. The purchase lands on this install's customer: no redemption needed. The link's success redirect is the app's link (below), so finishing checkout comes back to the app. |
| Restoring | RevenueCat's redemption links, from the receipt email: `rc-…://redeem_web_purchase?redemption_link=…`, the scheme from `CARDINAL_REVENUECAT_SIDELOAD_SCHEME`, declared in the sideload flavor's manifest only. Redeemed with `POST /v1/subscribers/redeem_purchase`, the endpoint the SDK uses: undocumented. |

### Paywall, sideload flavor

The states above stay; the sideload flavor changes what `ready` says and adds `checkout`.
`purchasing` isn't used: the browser is the purchase sheet.

| State | Shown | Next |
| --- | --- | --- |
| `ready` | Price from the offering's metadata, as the others say theirs; the buy button reads Continue in browser (Start free trial / Subscribe as the sub-label); Restore purchases; Manage subscription if there's a management URL | `checkout` / `restoreHelp` |
| `checkout` | "Finish subscribing in your browser." in the message slot; the buy button reads Open checkout again; a Check again button where Restore was | `checking` on return to the app or Check again; `done` if the entitlement turns active |
| `checking` | Check again holds a spinner; every button is disabled | `done` / `checkout` + "No subscription yet." / `checkout` + "Couldn't reach the store." |
| `restoreHelp` | In the message slot: "Open the link in your Cardinal receipt email on this phone. If it's expired, you'll be emailed a new one."; Restore purchases reads Done | `ready` |
| `done` | The sheet closes, answering true | — |

`checkout` lasts until the sheet closes: leaving the browser to read a 3-D Secure code
and coming back shouldn't reset it. Closing the sheet mid-checkout is fine; a purchase
finished later arrives as an update the next time the app asks.

### Redemption links, sideload flavor

A link arrives whether or not a sheet is open, and is handled before go_router. Results
are toasts; the entitlement's own transitions do the rest (an open paywall closes on
`active`).

| From | Event | To |
| --- | --- | --- |
| any | link arrives | redeeming: toast "Restoring your subscription…" |
| redeeming | redeemed, `premium` active | entitlement `active`; toast "Cardinal Premium restored." |
| redeeming | redeemed, `premium` not active (lapsed) | entitlement `inactive`; toast "That subscription has ended." |
| redeeming | expired | toast "That link has expired. A new one is on its way to your email." |
| redeeming | invalid or already used | toast "That link has already been used. Tap the newest one in your email." |
| redeeming | belongs to another customer | toast "That subscription belongs to another install." (only if the project's restore behaviour isn't Transfer) |
| redeeming | network | toast "Couldn't reach the store. Tap the link again when you're online." |
| any | the app's own return link (checkout's success redirect) | ask again; an open paywall in `checkout` goes to `checking` |

Settings' rows are as for the other stores; Restore purchases there shows the
`restoreHelp` text as a toast.

### To find out in the sandbox before building

1. That a Web Purchase Link takes a plain UUID path segment, and whether the success
   redirect may be a custom scheme (if not: ask again on return to the front only).
2. Whether the receipt for a purchase made with an app user ID still carries a
   redemption link (if not, restoring needs another way, such as support transferring
   by order number).
3. The `redeem_purchase` request and each result's response, and whether an expired
   one says which email (the SDK's `obfuscatedEmail`).
4. That the project's restore behaviour is Transfer, so a reinstall's new UUID takes
   the subscription over.

## Seams left for later

- Traffic: removed for now. Every route comes from the device's router; traffic will
  come from GTFS-RT through our own Valinor router. The route model keeps
  congestion (`DirectionsRoute.congestion`, each run's `congestion`) and its drawing
  (`TrafficTones` in `lib/directions/route_tones.dart`), for routes whose router reports
  it; none does yet, so every route looks as it did before.
- Nearby from elsewhere: `NearbyOrigin` in `lib/transit/nearby_page.dart`; the origin
  picker gates on `unlockPremium(context, NearbyOrigin.elsewhere.feature!)`.
