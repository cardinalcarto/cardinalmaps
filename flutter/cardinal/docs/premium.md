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

The price and status message each reserve two lines so short updates keep the
buttons in place. Longer text wraps and the sheet scrolls when needed.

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
| Historical traffic outside offline mode | free | free | free | free |
| Historical traffic switch in the Offline tab | off, badge, tap explains unavailability | off, badge hidden, tap waits briefly for the store | off, badge, tap checks [coverage at the device](offline-mode.md#historical-traffic) before showing the paywall | controls offline use and offers a download if needed anywhere |
| Driving directions and reroutes in offline mode | default speeds | default speeds | default speeds | [historical traffic](offline-mode.md#historical-traffic) when enabled in supported areas |
| Nearby Transit from elsewhere (stub; GPS stays free) | `unlockPremium` opens paywall | same | same | allowed |
| Navigation voice page: a voice of mine, and Clone a voice | badge; tap opens paywall (unavailable) | badge slot reserved, badge hidden; tap opens paywall, which closes itself if the answer is `active` | badge; tap opens paywall; buying chooses the voice (or opens Clone a voice) | no badge (slot kept); tap chooses the voice (or opens Clone a voice) |
| Navigation voice page: deleting a voice of mine | allowed | allowed | allowed | allowed |
| Shared maps, granting Editor access or editing beyond 10 places | explains limit, Upgrade opens unavailable paywall | waits up to 2 seconds for first answer before prompting | explains limit, Upgrade opens paywall | allowed |
| English guidance with a voice of mine chosen and speech downloaded (`PocketSpeaker`) | Alba, the default; the setting and the voice's files are kept | Alba until the answer, then as the answer says | Alba, as `unavailable` | the voice; a change mid-trip takes effect at once |
| Guidance in another language | System voice | System voice | System voice | System voice |
| Settings: status line (subtitle of "Cardinal Premium", always one line) | "Not available in this build" | "Checking…" | "Not subscribed" | "Subscribed" |
| Settings: second row | none | Subscribe, disabled | Subscribe: opens the paywall | Manage subscription: CustomerInfo's management URL, else the store's subscriptions page |
| Settings: third row | none | Restore purchases, disabled | Restore purchases | Restore purchases |

The badge fades in and out (150 ms) in a slot of fixed size beside the label, so rows
never reflow when the answer arrives.

### Shared maps

Only the person approving or promoting an Editor needs Premium for that
grant. Existing Editors can keep collaborating for free on maps of up to 10
places. Viewer access, removing or demoting members, declining requests,
resetting a link, leaving and deleting a map stay free at any size.

The native client counts places after applying an edit locally, before saving
it. The count includes pending edits and places hidden by blocking. A copy in
another list counts separately. A bulk copy skips duplicates in its destination.
Deleting a single place is always free. Deleting a list is free if the map
will have at most 10 places left. Sync, visibility and reporting stay free.

The app offers **Cancel** and **Upgrade**. If the map changes before checkout,
the app rechecks the action. An edit that now fits the free limit can save
without a purchase. A changed list must be reviewed before deletion.
A successful purchase or restore
while the paywall is open retries the same action once with its original
revision checks. List deletion asks for confirmation again because another
editor could have moved new content into the list during checkout. Closing
checkout or losing the app process leaves the action unsaved. Changes already
queued can still sync after Premium expires.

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

Status: built on `premium/sideload-web-billing` (2026-12-07), checked against the
sandbox and on a phone: checkout from the paywall, and a restore onto a cleared install
by the link in the email. An earlier proposal bought with the install's own ID in
the purchase link: RevenueCat makes redemption links only for purchases made without an
app user ID, so that left a new install with nothing to restore from.

The sideload flavor talks to RevenueCat itself: `SideloadPurchases`
(`lib/premium/sideload.dart`), a `PurchasesService` over RevenueCat's REST API with the
Web Billing app's `strp_` key. It needs three defines: `CARDINAL_REVENUECAT_SIDELOAD_KEY`,
`CARDINAL_REVENUECAT_SIDELOAD_PURCHASE_LINK` and `CARDINAL_REVENUECAT_SIDELOAD_SCHEME`;
without any one of them the build has no store. `purchases_flutter` is
still compiled into the APK (plugins can't be left out per flavor), but nothing calls it,
so Play Billing never starts.

Every purchase is made anonymously on the web and then redeemed into an install by a
redemption link. Buying and restoring are the same step: a first purchase redeems the
link checkout hands back; a new install redeems one from the customer's email.

| What | How | Checked in the sandbox (2026-12-07) |
| --- | --- | --- |
| Customer | `$RCAnonymousID:` + a random UUID's 32 hex digits, made on first launch and kept in the settings store, which Android's backup (Seedvault on de-Googled phones) keeps with the app's data. An anonymous ID is what makes redemption alias the purchase to the install, not transfer it: every install that redeems keeps the subscription. | `GET` made the customer: 201 |
| Entitlement | `GET /v1/subscribers/{id}`: `premium` is active if its `expires_date` is null or after the response's `request_date`. The device's clock is never compared with RevenueCat's, only with itself: an answer that came under 3 days ago stands as given, and an older one expires once `request_date` plus the time since it came passes the expiry, as RevenueCat's SDKs age theirs. A device clock more than 3 days before the answer came doesn't get an expiring one honoured. An `expires_date` that can't be read is not active. An answer asked for before a link was redeemed never replaces the redemption's. Management URL from `subscriber.management_url` (an empty string is none). | yes |
| Cache | The last answer (active, management URL, when) in the settings store, read at start before asking: it answers `info()` as RevenueCat's disk cache does for the other stores, and it's trusted offline, as theirs is. | |
| Asking again | At start and when the app comes back to the front, if the last answer is over 5 minutes old (the kept answer is used meanwhile, and the new one arrives as an update); on coming back with the paywall in `checkout`; on Restore purchases. Asks made at once share one request. In offline mode too, as the other stores' checks are. | |
| Price | The current offering's `$rc_monthly` package (`GET /v1/subscribers/{id}/offerings`; without one there's no offer, as for the other stores), then its product (`GET /rcbilling/v1/subscribers/{id}/products?id=…`): `base.price` in the device's locale's format, `trial.period_duration` as the trial. | yes: $2.99, `P2W` |
| Buying | The Web Purchase Link with no customer on it (`CARDINAL_REVENUECAT_SIDELOAD_PURCHASE_LINK`), in the browser. Checkout ends on RevenueCat's page, whose button opens the redemption link, or, with a custom success redirect set to `<scheme>://purchased`, comes straight back with the redemption link in `redeem_url`. The app takes either. | a purchase made, and its link redeemed: 200, `premium` active, in its trial |
| Redeeming | `<scheme>://redeem_web_purchase?redemption_token=…`, the scheme from `CARDINAL_REVENUECAT_SIDELOAD_SCHEME`, which Gradle reads from the build's Dart defines for the sideload flavor's manifest (`android/app/src/sideload`), the only one that declares it. `MainActivity` takes the link off the intent before Flutter's router sees it (`RedemptionLinks.kt`, `lib/premium/redemption.dart`), knowing it by the same scheme, which the flavor's manifest also carries as meta-data. Links that arrive before Dart is listening wait in order, and are dropped with the engine. A link the task began with isn't taken again when the app is reopened from Recents. Redeemed with `POST /v1/subscribers/redeem_purchase` (`redemption_token`, `app_user_id`), the endpoint the SDKs use: undocumented. Its answer is the subscriber, as `GET` gives it. | the key is accepted unsigned: a made-up token answers 400, code 7849 |
| Restoring | The link in the customer's receipt email, opened on the new install. Links work once and for 60 minutes; RevenueCat emails a new one when a spent or expired one is tried. | a spent link tried from a second customer: 403, code 7853, "A new one will be sent to the customer email." On a phone: a cleared install opened a spent link, the new email came, and its link unlocked |

`strp_sb_…` keys are the sandbox's, and send `X-Is-Sandbox: true`.

### Paywall, sideload flavor

The states above stay; the sideload flavor adds `checkout` and changes what restoring
does. `purchasing` isn't used: the browser is the purchase sheet.

| State | Shown | Next |
| --- | --- | --- |
| `ready` | Price as the others say theirs; Start free trial (or Subscribe); Restore purchases; Manage subscription if there's a management URL. The renewal note reads "Checkout opens in your browser. Renews monthly until you cancel." | `checkout` / `restoring` |
| `checkout` | The browser opens. Behind it, in the message slot, in the muted colour: "Finish in your browser, then come back to Cardinal."; the buy button reads Open checkout again; Restore purchases stays. Coming back to the app asks the store again, quietly. A browser that won't open leaves `ready` + "Couldn't open your browser." | `done` when a link is redeemed or the entitlement turns active; `restoring`; else stays |
| `restoring` | The restore button holds a spinner; every button is disabled; the entitlement is asked again (a restored backup's ID may already have it) | `done` / the state it came from + "To restore, open the link in your Cardinal receipt email on this phone." (muted) / the same + "Couldn't reach the store." |
| `done` | The sheet closes, answering true | — |

`checkout` lasts until the sheet closes: leaving the browser to read a 3-D Secure code
and coming back shouldn't reset it. Closing the sheet mid-checkout is fine; the
redemption link unlocks whenever it arrives.

### Redemption links, sideload flavor

A link arrives whether or not a sheet is open, at launch or while running, and is
handled before go_router. Results are toasts; the entitlement's own transitions do the
rest (an open paywall closes on `active`).

| From | Event | To |
| --- | --- | --- |
| any | link arrives (alone, or as the return link's `redeem_url`) | redeeming: toast "Unlocking Cardinal Premium…", at once, before the store's first answer is in |
| redeeming | redeemed, `premium` active | entitlement `active`; toast "Cardinal Premium unlocked." |
| redeeming | redeemed, `premium` not active (lapsed) | entitlement `inactive`; toast "That subscription has ended." |
| redeeming | expired (403, code 7853) | toast "That link has expired. A new one is on its way to t\*\*\*@e\*\*\*.com." (the address as RevenueCat masks it; without one, "…to your email.") |
| redeeming | already redeemed (403, code 7852) | toast "That link has been used. Check your email for a new one." |
| redeeming | invalid (400, code 7849) | toast "That link didn't work. Use the newest one in your email." |
| redeeming | network, or anything else | toast "Couldn't reach the store. Tap the link again when you're online." |
| redeeming | expired, already redeemed, or network, and asking the store again finds `premium` active here (the redemption's answer was lost, or the link was tapped twice) | entitlement `active`; toast "Cardinal Premium unlocked." in place of the failure's |
| redeeming | the same link arrives again (a second tap) | nothing more: it has one turn, and one set of toasts |
| any | the return link without a `redeem_url`, or with one of another scheme | the entitlement is asked again |

Settings' rows are as for the other stores. Restore purchases there asks again, as the
paywall's does, and toasts the same line if nothing's found. Manage subscription needs a
Stripe Customer Portal URL configured in RevenueCat: with a `strp_` key
`management_url` is null without one, and the row then says it couldn't open.

### Still to check

1. That a custom success redirect to `<scheme>://purchased` comes straight back to the
   app from the phone's browser. The default success page's button, the way back
   today, works.
2. Manage subscription against a real purchase: the Stripe Customer Portal link
   configured is the live one, which doesn't know sandbox customers.

## Seams left for later

- Nearby from elsewhere: `NearbyOrigin` in `lib/transit/nearby_page.dart`; the origin
  picker gates on `unlockPremium(context, NearbyOrigin.elsewhere.feature!)`.
