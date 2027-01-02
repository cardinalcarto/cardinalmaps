# cardinal.place

`https://cardinal.place/poi/41525622` opens the card for `poi:41525622`
(the Space Needle). `https://cardinal.place/wof/101730401` opens Seattle
using its Who’s On First ID and shows the city boundary. Only the ID and
its namespace travel in the link. The
native apps use the normal place store, including the offline setting.
The Cloudflare Worker renders the address, basic details and Open Graph
metadata from Airmail's `/v1/place`. Only the interactive map needs JavaScript.

## Dropped pins

`https://cardinal.place/pin/47.620500,-122.349300` carries latitude and
longitude in degrees, each with six decimal places. Latitude ranges from
−90 to 90 and longitude from −180 to 180. The app and website open the
point without a geocoder lookup. A saved name or note stays on the device.
The link reveals the exact coordinates to anyone who receives it, including
services that fetch a preview.

## Address sharing

`https://cardinal.place/address/<payload>` carries the formatted address
and its pin. The payload is unpadded base64url of UTF-8 JSON, for example
`{"address":"1530 Post Alley, Seattle, WA 98101","lat":47.6095,"lon":-122.3414}`.
The app and Worker accept up to 1536 encoded characters, a nonblank address
of up to 320 UTF-16 code units without control characters or line breaks,
and coordinates in degrees.

The app, page and direct PNG preview treat the label as a forward search
query. They search a box extending 100 m from the pin in each direction.
An address or POI must have a center within 100 m and a street address
that formats exactly like the supplied text, including any unit. The card
uses the matched address and keeps the shared pin. The app stores the pair
under a local digest so units in the same building can be saved separately.

A miss, timeout, or formatting difference produces a dropped pin. This
includes older links when a template or place name has changed. The web
page then uses the pin URL for social previews and app handoff. The app
checks links independently, using only downloaded data in offline mode.

Anyone with the link can read or change the address and coordinates.
The path reaches the Worker and can appear in logs and link previews.
Online validation sends Airmail the address text and precise search box.
The app includes the unit when present and omits saved names and notes.

## Map preview

MapLibre GL JS runs in the browser. The Worker adapts Cardinal's Headway
style to the current map release. The build copies the sprites, launcher
icon and MapLibre distribution into the static assets. The map uses the
app's selected-place pin sprites. No Flutter build is required.

## Social previews

The initial HTML includes Open Graph and X large-image card tags. A crawler
can fetch `/preview/poi/41525622.png`, `/preview/wof/101730401.png`,
`/preview/pin/47.620500,-122.349300.png` or
`/preview/address/<payload>.png` without loading MapLibre or running scripts.
The page and image share the same place lookup and coordinate validation.
Query parameters and fragments stay out of preview URLs. Voice links keep
the generic icon and text.

The Worker decodes the same release of Cardinal's MLT tiles as the browser.
It draws a simplified map, selected pin or area boundary, name, address or
parent areas, and launcher icon. Resvg renders the 1200 × 630 PNG in
WebAssembly. The map fills the left half and the larger text and logo sit
on the right. A square center crop keeps the pin but can cut off text.
Long captions wrap and truncate in the image. The HTML and image alt text
retain the full label, including scripts outside the bundled Noto Sans font.

The Worker caches completed POI and area images for one day. A tile outage
leaves the caption and selection on a plain background without caching it.
Shared address and dropped pin images bypass the Worker cache and use
`private, no-store`.
The recipient's service may still fetch and retain a preview, including
the unit number and coordinates. Avoid pasting private links into debuggers.

## Local checks

Use Node 22.12+, Dart 3.13+, Wrangler 4, and the Rust toolchain for the workspace.
Both `npm test` and `npm run build` compile `flutter/cardinal_address` to
JavaScript for the Worker. This shares the app's OpenCage templates, country
selection, and validation logic. Run `npm run build:address` before running
a Worker test file directly.
The browser preview uses the same `speech` crate as the app. Run these
commands from this directory.

```sh
rustup target add wasm32-unknown-unknown
npm ci --ignore-scripts
npm test
wrangler deploy --dry-run
wrangler dev
```

Wrangler runs `npm run build` before serving or bundling. The build uses
the `wasm-bindgen` version pinned in `crates/speech_web/Cargo.toml`.
If a matching CLI is unavailable, Cargo installs it under the Rust target
directory and subsequent builds reuse it. Set `WASM_BINDGEN` to supply
your own matching executable.

Open
`http://localhost:8787/poi/41525622` and check the address, fix link, pin
and install button. Resize the browser. Check that scrolling on the map
scrolls the page. Open the two example PNG paths above, check the pin and
boundary, and check a square center crop. Tests use fixtures. The local
preview uses public data.

## Release

- Keep the `ASSETS` binding for the preview font and logo. Check the Worker
  CPU budget for uncached image requests. Measure a dense city and a large
  area after deployment. Check a public POI and area link in Messages,
  WhatsApp, Slack, Discord, Facebook, LinkedIn and X. Look for the correct
  image, readable crop and a working tap through to the original link.

- Deploy the Worker from this directory with `wrangler deploy` before
  releasing the Android builds. On both `cardinal.place` and
  `open.cardinal.place`, verify that
  `/.well-known/assetlinks.json` and `/.well-known/apple-app-site-association`
  return 200 and JSON over HTTPS without redirects before testing on phones.
- Android has separate associations for the GitHub/Obtainium APK
  (`com.cardinalcarto.cardinal.direct`) and Google Play
  (`com.cardinalcarto.cardinal`). Keep the signing certificates separate.
  Check the direct APK with `apksigner verify --print-certs`. For Play,
  use the SHA-256 fingerprints under **App signing key certificate** in
  Play Console. Include all active signing keys, including any separate
  classical key for Android 16 and earlier. Exclude upload and debug keys.
- Check each production install with `adb shell pm get-app-links --user 0 PACKAGE`.
  Expect both hosts to be verified. Test each package separately because
  Android chooses one default handler per domain.
- Enable Associated Domains for the Runner App ID in Apple Developer and
  refresh its provisioning profile before signing. The association uses
  Runner's team and bundle ID. Both hosts serve the same association file.
  Safari follows the second associated hostname to open a link from the
  web page. If the app doesn't open, the Worker redirects to the original
  page without receiving the fragment.
- Test the link from a message with the app closed and with a different
  card open. Test the web fallback on a device without the app.
- **Open in app** and **Install voice** use `open.cardinal.place` so the
  OS can choose the installed app. If Android returns to the web preview,
  select Google Play or Obtainium/GitHub to target that package directly.
  For testing in the Android browser, add `?app=play`, `?app=direct` or
  `?app=test` before the `#` (or after the ID for a place). The last
  option targets `.test.direct`. Leave public links free of these parameters.

## Voice sharing

The app generates a fresh AES-256-GCM key per share. A link looks like
`https://cardinal.place/voice/<32 lowercase hex digits>#<base64url key>`.
**Create link** uploads the encrypted voice before the share sheet opens.
Canceling that sheet leaves the link active. The app omits the local voice
name. Both clients ignore any old `&name=` suggestion.

The voice encodes up to eight seconds of speech. Cardinal's previews play
only sample directions. Anyone with the full link can save a copy, forward
the link or use other software that may recover words from the recording.
Treat the file as audio. Keep full links, keys and request bodies out of
logs, diagnostics, screenshots and support tickets.

Links expire 7 days after upload. Deleting a link in **My shared links**
stops new downloads. Neither deletion nor expiry erases a pending report
or a recipient's copy.

The encrypted voice is at most 16 KiB, including the original version byte
0x01, 12-byte nonce and 16-byte tag. The additional authenticated data is
the UTF-8 string `cardinal.place/voice/v1`. Both clients validate the English
speaker tensor before use.

Before sharing, the user confirms speaker permission and sees what happens
if the voice is reported. A report deliberately discloses the symmetric key
to Cardinal. The Worker verifies the AES-GCM tag before suspending the link.

### Identity and access

The app generates independent Ed25519 and ML-DSA-65 seeds on the first
signed operation. They live in private application support storage. Anyone
with the seed file can act as that installation. A backup may restore it.
Clearing app data can lose access to deletions and notices and can evade a
ban. This is an installation identity, independent of billing and device IDs.

For all signed POSTs the octet-stream body is the concatenation of both
public keys (32 and 1952 bytes), both signatures (64 and 3309 bytes), a
big-endian u64 Unix time in milliseconds, a random 16-byte nonce and payload.
Both algorithms sign the same bytes, in order, with no negotiation.

1. UTF-8 `cardinal.place/voice/auth/v1` followed by a zero byte
2. Both public keys in the order above
3. The absolute API path followed by LF
4. The timestamp, nonce and exact payload bytes

The Worker verifies both signatures and a five-minute clock window, then
claims the nonce using conditional creation in private S3 storage. The
publisher ID is the hex SHA-256 digest of the combined public keys. The
same digest is visible to recipients for local blocking, so links from
one installation are linkable. No caller-supplied ID selects an inbox.

| Route under `/api/voices` | Behavior |
| --- | --- |
| POST at the root | Signed encrypted upload. The stored object starts with 0x02 and the authenticated public keys, followed by the original envelope. During the 0.7.0 transition, unsigned uploads store only the original 0x01 envelope. |
| GET `/<id>` | Return the original envelope after checking suspension and ban status. New links include `X-Voice-Creator`. |
| GET `/<id>/identified` | Also require the stored publisher. iOS uses this route and refuses responses missing the publisher header. Other clients may still play legacy objects. |
| POST `/<id>/report` | Signed JSON containing the key, reason and optional details. The Worker records the verified reporter ID and public keys. |
| POST `/<id>/web-report` | Anonymous browser equivalent with an exact Origin check. Origin can be spoofed by a non-browser and is not proof of identity. |
| POST `/actions` | Signed empty payload. Returns this installation’s ban status and last 20 moderation notices. |
| POST `/delete` | Signed JSON array of 1–16 voice IDs. Check ownership of the whole batch before deleting. Retrying missing objects is safe. |

In **Settings → Navigation voice → My shared links**, select one, several
or all links for deletion. The app keeps the handles and local names apart
from the original voices. The list hides expired links on refresh using
the device clock. Losing the installation data also loses these handles.
Legacy links have no authenticated owner. A holder can still report one
before it expires. Deletion cannot recall installed copies. Imported voices keep the source
ID, key and publisher in their private metadata for reporting and blocking
until removed. Old installs without that metadata need the original link.

### Operator setup

Until `LEGACY_VOICE_UPLOADS_UNTIL` in `wrangler.toml` (UTC), the Worker also
accepts unsigned uploads from Cardinal 0.7.0 on both platforms. Removing the
setting and redeploying closes the exception early. The cutoff affects only
new uploads. Updated iOS clients still require an identified publisher.

The version header is spoofable. Anyone who imitates the old client can
upload without a publisher identity during this window. Rate limits and
link reports still apply, but publisher bans and owner deletion require
signed uploads.

Deploy the finished stack together. Do not roll back to a Worker that
bypasses the moderation checks. Use a separate private test bucket with
ignored `.dev.vars` locally. Set the following Worker secrets interactively.

```sh
wrangler secret put VOICE_BUCKET
wrangler secret put VOICE_ACCESS_KEY_ID
wrangler secret put VOICE_SECRET_ACCESS_KEY
```

Use a strongly consistent Tigris bucket with conditional writes, ETags
and conditional deletes. Verify that missing objects return 404 with the
deployed permissions. Use separate scoped credentials for the Worker and CLI.

| Private prefix | Worker | Operator |
| --- | --- | --- |
| `voices/v1/` | Get, put and delete | Delete and configure a seven-day expiration |
| `voices/nonces/` | Conditional put | Configure a one-day expiration |
| `voices/reports/` | Head, get and conditional put | List, get and conditional delete |
| `voices/actions/` | Get and conditional put | Get and conditional put |

### Shared voice expiration

Set a bucket lifecycle rule to **expire objects after 7 days** with the
exact prefix **`voices/v1/`** (include the trailing slash). This covers both
legacy and signed uploads, including links nobody opens. Keep the one-day
rule for `voices/nonces/` separate. A rule on all of `voices/` would also
erase pending reports, bans and notices. Check version retention, soft
deletes and backups for retained copies.

The Worker rejects downloads and new reports 168 hours after the object's
`Last-Modified` time, even if lifecycle deletion is still pending. Verify
in staging that GET returns this header and that the rule removes old
objects. Never rewrite a share in place, which would restart its clock.
Neither dismissal nor unbanning extends a link. Expiration can't recall
copies recipients have saved.

### Pending reports

Reports include a copy of the envelope, **the decryption key**, optional
free text and any verified reporter identities. There is no extra application
encryption on reports. Restrict reads accordingly. Each pending case holds
up to 16 submissions, each with up to 1,000 UTF-16 code units of detail.
The case itself suspends the link. Do not expire pending cases automatically.
Resolution deletes the case, including its key. Configure version retention
and backups accordingly. A publisher deleting the original while under
review does not erase the case. Dismissal cannot restore a deleted object.

### Review reports

Run from `deploy/cardinal-place` with Node 22.12+. Supply operator credentials
through your secret manager. Keep the Worker on its existing voice bucket.

- `VOICE_BUCKET`, `VOICE_ACCESS_KEY_ID` and `VOICE_SECRET_ACCESS_KEY` cover
  voice cases and the signed inbox for **all** warnings.
- Set `MAP_REPORTS_BUCKET` to the delivery service's `DELIVERY_REPORTS_S3_BUCKET`
  (`cardinal-maps-db-moderation` on OVH). Give `MAP_REPORTS_ACCESS_KEY_ID`
  and `MAP_REPORTS_SECRET_ACCESS_KEY` a dedicated operator key with list,
  get and conditional put on `voices/map-reports/`. Keep this key out of
  the Worker and separate from the delivery service's write credentials.

`list` needs both configurations. Use `list voices` or `list maps` for one
queue. Map review and dismissal need only the map credentials. Warning a
member also requires access to `voices/actions/` in the voice bucket.
See [map reports](../../delivery_service/README.md#review-shared-map-reports)
for case types and retry behavior.

Build the local speech WASM
with `npm ci --ignore-scripts` and `npm run build` before using `listen`.
No admin endpoint is exposed. Use a protected directory for previews.

```sh
node moderate.js list
node moderate.js show "$voice_id"
node moderate.js listen "$voice_id" "$private_dir/preview.wav"
node moderate.js dismiss "$voice_id" "Review complete. The report was dismissed."
node moderate.js remove "$voice_id" "Removed because permission was missing."
node moderate.js ban "$voice_id" "Voice sharing suspended for impersonation."
node moderate.js warn "$reporter_id" "Please use reports only for genuine concerns."
node moderate.js unban "$creator_id" "Appeal accepted. Sharing restored."
```

Review the queue and report@cardinalcarto.com regularly. Aim to respond
within 48 hours. Check the reason, details and history before acting. Treat
report text as untrusted and never forward it to the creator. The CLI shows
fingerprints and escaped details without printing keys. Listening downloads
only the two public, digest-checked model files and renders a fixed navigation
sample locally into a new owner-only WAV. Dispose of the WAV after review.

Choose one disposition per case. Dismissal lifts that suspension. Removal
deletes the link. A ban also prevents new uploads and hides all other links
from the same publisher until unbanned. Legacy links can only be dismissed
or removed. Warnings can go to any verified fingerprint, including an app
reporter. Anonymous web reporters have no inbox. Keep messages under
400 UTF-8 bytes after JSON escaping.

After an installation has created a voice identity by sharing or reporting,
the app checks its signed inbox on launch, resume, leaving offline mode and
once an hour in the foreground. Automatic checks pause during trips
and in offline mode. A new notice triggers one short in-app alert with a
**View** button. The full message appears only in **My shared links**, which
updates in place if already open. A local marker suppresses repeated alerts
across launches. No device push token is needed. A successful CLI command
records a notice without confirming delivery or that the recipient read it.

Use one reviewer per case. Storage operations are individually conditional,
not a transaction across objects. If a write fails or the report changed,
inspect the current case and action status before retrying. A decision may
already have deleted the voice or issued a notice. The remaining report
continues to suspend the link. A failure posting the initial suspension
notice can also leave a queued case. Check the queue even after errors.

### Release checks

Run `npm test` and `wrangler deploy --dry-run` before release. In staging,
verify duplicate nonce rejection, conditional report updates and deletion,
cross-platform playback, blocking, dismissal, bans and private notices.
Test an older link on iOS and Android, installation without speech data,
offline mode and multi-link deletion. Update the release in `voices.js` and
both SHA-256 digests in `public/voice-model.js` together. The build reads
the app's 100 sample directions.

Before submission, verify that the [privacy policy](https://cardinalcarto.com/privacy.html#voices)
and [terms](https://cardinalcarto.com/terms.html) explain speech recovery,
installation keys, retained reports, installed copies, enforcement, appeals
and contact information. Open **How we handle reports** in both report
forms and check that it reaches the [report section](https://cardinalcarto.com/privacy.html#voice-reports).
Give App Review disposable links and the paths to reporting, blocking and
moderation notices. Use a separate link per test because a valid report
immediately suspends it.
