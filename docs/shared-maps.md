# Shared maps proof of concept

Each shared map is a separate OpenMLS group with one editable Loro document.
Maps contain places and nested lists. Private lists stay in the existing
Saved store. Adding a saved place or list makes a one-time copy after
review. Changing a private list later never publishes an edit.

This is a development build. Use disposable test data. The post-quantum MLS
suite follows an [IETF draft](https://datatracker.ietf.org/doc/draft-ietf-mls-pq-ciphersuites/).
The application protocol and encrypted file format have not had an independent
security review or a compatibility release.

## Try the full flow without phones

Run from the repository root with the project's Rust and Flutter toolchains
and PostgreSQL utilities (including `initdb`, `createdb`, `psql` and `pg_ctl`) on `PATH`.
Use an unprivileged account.

```sh
scripts/test-shared-maps --flutter
```

This creates a temporary PostgreSQL cluster on a private Unix socket, tests
the service including a loopback S3 fixture, applies migrations as the owner,
and starts delivery with the [restricted serving role](../delivery_service/README.md#separate-migration-and-serving-roles).
It exercises real Rust clients and Flutter controllers through the native
bridge. A screen test also creates a map, shares it through a test share sheet,
requests access from a second installation, cancels the upgrade prompt,
restores Premium using a test store and approves the request as an Editor.
It adds a saved place and reports the whole map from the first. Another test queues
deletion on the invited editor's device while offline, then reconnects and
checks both devices. The script shuts down the service and cluster when it
finishes. Omit `--flutter` for the Rust-only run. Widget tests are in
[flutter/cardinal/test/shared_maps](../flutter/cardinal/test/shared_maps/).

To render the main screens in light and dark mode with sample data, run
`flutter test test/screenshots/shared_maps_screens.dart` from
`flutter/cardinal`. The renderer writes PNGs to `CARDINAL_SCREENSHOTS_DIR`
or to `cardinal-screenshots` in the system's temporary directory.

## Try two installations

1. Start a dedicated local server using the
   [delivery service runbook](../delivery_service/README.md#run-locally).
   The default loopback port is 8788. In `--postgres-only` mode the server
   retains reports locally. Use its [object storage settings](../delivery_service/README.md#private-s3-compatible-storage)
   for the configurable upload threshold and private moderation queue.
2. Set `CARDINAL_DELIVERY_URL` to the same base URL in both builds. Leave off
   `/v1/maps`. Release builds require HTTPS. Debug and profile also allow
   HTTP on loopback. Without a valid address, debug builds allow local
   drafts only. Other builds hide shared maps. Use
   Cardinal's usual tile and release settings. For example, with a physical
   ARM64 Android device connected by USB, run the following commands from
   `flutter/cardinal`. Use a separate test application ID to preserve your
   usual installation.

   ```sh
   adb reverse tcp:8788 tcp:8788
   flutter run --profile --flavor sideload \
     --android-project-arg=cardinalAppIdSuffix=.sharedmaps \
     --dart-define=CARDINAL_DELIVERY_URL=http://127.0.0.1:8788
   ```

   Use `adb -s SERIAL reverse` and `flutter run -d SERIAL` when multiple
   devices are connected. Two different suffixes on one device also give
   independent installations. Never copy the app's data directory.

   The command above runs without a store. You can approve a Viewer and
   check the upgrade prompt for Editor access. To edit from both devices,
   configure [Premium](../flutter/cardinal/docs/premium.md) on A and use
   a test entitlement. B can receive Editor access without a subscription.
3. On A open **My Maps → Shared maps → New map**. Use **+** to choose
   **Add saved place** or **Add saved list**. You can also choose **Add to
   shared map** from a place sheet. Review the name and add an optional
   shared note. List copies include only checked names and coordinates plus
   public POI identifiers where available. Private aliases, notes, emojis,
   list paths and nested lists stay local. An address or custom pin gets a
   fresh ID. A name or coordinate can still identify a private location.
   A map made without delivery, by an earlier build with no record of the
   service, or for a different server stays local until you choose **Enable
   sync** on that map. The app remembers the configured base URL per map.
   Normal offline edits sync automatically when you reconnect to that service.
   Editing with sync off clears any previous approval, including for an
   earlier delivery address. Returning to that build requires fresh approval.
   **People and sharing → Discard draft** erases an unpublished local map
   without enabling delivery. A past setup attempt that lost its response
   can leave the map ID and owner on the service.
4. Select **Share** on A. The first share publishes the map's request link.
   The system share sheet includes the current map name and URL. After that,
   any editor can reuse the same link. **People and sharing → Copy link**
   copies just the URL. On B, **Join with link** accepts the full message
   or the URL with its fragment. This works before the website is deployed
   and for builds with unregistered test IDs. On registered builds the
   [cardinal.place Worker](../deploy/cardinal-place/worker.js) also supports
   opening the URL in the app. Opening it does not submit a request.
5. On B, select **Request access**. On A, open **People and sharing → Review**
   and **Approve as Editor** with Premium or **Approve as Viewer** for free.
   Any editor can decline. Compare the
   request code with the applicant if needed. Both devices show the submitted
   code, name and avatar. Profile changes take effect on admission. Only the
   reviewer sees the name warning, until the first approval with a profile.
   Use **Sync now** on A, then B, to skip the 20-second foreground poll.
6. Enable offline mode on A, add different places on both devices, reconnect A
   and sync both. Open **Edit place** from a place's menu in a shared list
   or its Social section. Try a long note and check that only that list's
   copy changes. Turn on a POI in both Saved and a shared map. The Saved
   marker wins even with the default star. Hide it to see the shared icon.
7. To try read-only access, change B to **Viewer**. To try a reset, leave
   a request pending and choose **Reset link** on A. After syncing, the
   applicant must ask again using the new link.
8. On a disposable map, give B the **Editor** role. From the map's top level
   on B, choose **Map options → Delete map**. Confirm, then sync both
   installations. The map disappears from both and its invitation stops
   working. Private Saved copies stay in place.

## Access and privacy

| In the app | In code | Permissions |
| --- | --- | --- |
| Viewer | `viewer` | Read and sync, set own display name, report, block and leave |
| Editor | `admin` | Also edit places and title, share and reset the link, approve or decline requests, change roles, remove people and delete the map |

Every editor has the same power, including over the creator. Keep at least one
editor. Promote another member before leaving as the last editor. **Leave
map** affects only your membership. **Delete map** permanently ends sharing
for everyone when the deletion syncs.

Cardinal checks [Premium](../flutter/cardinal/docs/premium.md) on the device
granting Editor access or editing a map that will have more than 10 places.
Each copy in a different list counts separately. Everyone can still sync
and view the map. Editors can always delete individual places, demote or
remove members, decline requests, reset the link or delete the whole map.

A link only lets someone request access.
**Reset link** replaces the URL and clears pending requests in one transaction.
Current members keep access. The link also expires if its original issuer
leaves, is removed or becomes a viewer. If two editors share for the first
time or reset concurrently, both adopt the first accepted link.

Upgrade the local delivery service and all test clients together. Migration
0005 retires the previous per-issuer links and pending requests. Existing
memberships and encrypted maps are preserved. Migration 0006 lets the
service delete payloads. Grant the worker DELETE on the map payload
prefix as described in the [storage setup](../delivery_service/README.md#private-s3-compatible-storage).
Migration 0007 tracks aggregate daily write counts and upload bytes by
installation. Its cleanup removes rows from earlier UTC days.

There are no accounts or key recovery. The
[installation identity](../crates/sharing_identity/src/lib.rs) is the one used
by voice sharing. It requires both Ed25519 and ML-DSA-65 signatures. Its stable
public fingerprint makes activity linkable across maps and voices. Reinstalling
or clearing data can lose access and reset the identity. The app checks the
existing signed moderation inbox while online. This still applies with a local
delivery service. For fully isolated tests use the automated fixture above.

Blocking is installation-wide and local. It hides the person's profile and
items whose latest content edit is theirs. A later edit by someone else can
make an item visible again. Reordering does not change authorship. The client
keeps processing group traffic to stay in sync, filters new interactions, and
does not approve a blocked applicant. Other editors can still admit them.
Blocking alone leaves them able to read a shared group. Use **Remove member**
or **Leave map** separately.

**Report** in a shared place's menu opens **Report map**. This also works
from the map menu. The reporter chooses a reason and may type an explanation
before sending. The service and moderators can read this text. Cardinal
attaches no names, coordinates, notes, invitations, ciphertext or keys.
The case identifies the map and reporter. It does not assign blame to an
individual. The [moderation CLI](../delivery_service/README.md) can display
or dismiss the case.

List, access request and member reports refer to an operation, its author
and the reporter. They carry a reason and no free text. Operators can warn
the subject or dismiss the report. Reports cannot establish what an
encrypted message said.
Voice reporting remains separate and retains its existing consent flow.

When a member loses access, the app drops the group keys, shared document
and links. It keeps the member's final unconfirmed map name and place edits
as encrypted local drafts to copy before dismissal. Deletes and reordering
have no draft text. Pending reports keep retrying for activity
before removal. The app shows unsuccessful reports, including private
join requests that require current editor access. Dismissing the map
deletes these drafts and stops retries. Review them before rejoining.

## Implementation boundaries

- The [native client](../crates/shared_maps/src/) owns the group, policy,
  Loro state, pending changes and delivery cursor. The
  [Flutter controller](../flutter/cardinal/lib/shared_maps/controller.dart)
  serializes local actions and transports signed requests outside that queue.
  Delivery pauses in offline mode and outside the foreground. Opening My Maps
  alone does not generate an identity.
- The [group](../crates/shared_maps/src/group.rs) pins OpenMLS 0.10.0 to
  `MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44`. It requires private
  handshake messages, fresh map-specific signing keys and an installation
  signature binding the key to this map. There is no classical fallback.
  The [OpenMLS suite list](https://docs.rs/openmls/0.10.0/openmls/prelude/enum.Ciphersuite.html)
  and [MLS architecture](https://www.rfc-editor.org/rfc/rfc9750.html#section-6.4)
  describe the underlying primitives and delivery model.
- The URL fragment carries a capability for signing a join request and a
  commitment to a nonce kept by the group. It contains no map decryption key.
  All editors derive the same link secret from that nonce using HKDF.
  The app limits sharing to editors, but every MLS member has the nonce
  and can derive a request link. Possession never grants membership.
  The issuer, map and invitation are bound to the proof. An incoming
  installation supplies a fresh KeyPackage, then checks the group, full roster,
  grant and encrypted snapshot when processing its Welcome. The website
  presents a generic handoff with no map lookup. Treat recipients, clipboard,
  browsers, share targets and the script serving that handoff as capable of
  seeing a link. An encrypted profile preview travels in
  the applicant's signed KeyPackage. Anyone who obtains both the request and
  the link or grant can read the submitted profile. The delivery service
  alone has no preview key.
- The [wire contract](../delivery_service/PROTOCOL.md) defines a per-map
  ordered log with compare-and-append, replay protection and retry-safe
  operation IDs. Clients check the MLS sender, authenticated metadata and role
  before merging. They persist the exact attempted ciphertext and candidate
  group state before a send, including the advanced sender ratchet. A lost
  acknowledgement can be retried across app restarts. A stale write fetches
  the winning sequence and rebases. While someone is leaving, the service
  denies them reads and allows only further departures or removal Commits.
  An editor completes the epoch change before publishing new content.
- [Loro](../crates/shared_maps/src/document.rs) handles the title and movable
  list. A place value, last editor and operation ID travel together.
  Concurrent edits to different places merge independently. Two concurrent
  writes to the same place resolve to a single whole-place value. Adding the
  same POI twice in a list displays one copy. Different lists can each have
  their own note for the same POI. Admission builds a fresh document
  from current values to exclude deleted history. Pending offline edits are
  replayed across that boundary. The proof of concept caps a map at 2,000 list
  entries and 4 MiB of encoded place values. A concurrent limit or permission
  change that drops a queued edit is flagged in the app.
- The [vault](../crates/shared_maps/src/vault.rs) atomically replaces an
  encrypted file per map. The XChaCha20-Poly1305 key derives from the existing
  installation seed. Android and iOS exclude the sharing directories from
  normal backups. An attacker with the whole application directory can also
  obtain the seed. The design assumes a single writer per installation.
- The [marker layer](../flutter/cardinal/lib/map/shared_layer.dart) receives
  filtered places and sends coordinates and temporary numeric hit IDs to
  Sparkle. A marker opens the place sheet at minimum expansion. Its Social
  section shows each shared copy and its list path. The app does not insert
  shared content into private Saved data, public lookup URLs or
  personal exports. Viewing a shared place saves the same camera position
  for app restoration and the car's fallback view as any other place.
  Normal basemap tile requests can reflect the viewed area when online.

## What the delivery service can change

The [MLS delivery model](https://www.rfc-editor.org/rfc/rfc9750.html#section-8.4.2)
separates message authenticity from availability. Here an existing member
checks the MLS sender and local role policy before publishing a page. The
authenticated header covers the map, operation, sequence and action, including
the target and role of a grant. An admission also requires the matching
membership Commit and encrypted snapshot. Joiners check the roster and
invitation and rely on the admitting editor for the history they receive.
The [client tests](../crates/shared_maps/tests/delivery.rs) exercise altered
edits, role changes and admissions across restarts.

The service can delay delivery, present inconsistent histories or falsely
tell a device it has lost access. A matching request ID on rejections
guards against unrelated HTTP errors. It does not prove another member
approved removal. Other members continue to require an MLS Commit.
Anyone with a live link can submit an access request. An editor must
approve it and publish an MLS Commit and Welcome before the applicant
can read the map.

## Before a public rollout

Delivery sees stable identifiers, membership, roles, link changes, timing,
traffic sources and encrypted sizes. A service can delay or withhold messages.
This prototype has no independent log consistency check across clients.
An editor can disrupt a group, share data, grant access or issue a malformed
control message that stops sync. Removal protects subsequent epochs. It
cannot erase copies already received. Deletion clears the service's
PostgreSQL payloads and queues deletion of any objects. The service retains
membership and operation metadata, request status and moderation cases.
Offline devices keep their local copy until they sync. Backup and object
version retention depend on the deployment.

The [service budgets](../delivery_service/README.md#resource-budgets) cover
per-process traffic and daily writes by installation. Tune these for the
deployment and set separate ingress and storage limits. A 429 or 503
preserves queued work. The app delays polling that map while other maps
continue syncing. Explicit actions can still try delivery.

Before reopening after a restore, verify that acknowledged edits,
membership changes and deletions survived. Clients can retry pending
writes but cannot reconstruct a lost server history. Plan backup retention,
history compaction, recovery from corrupt state, protocol upgrades,
independent security review, privacy disclosures and device-level tests
before using this with sensitive locations.
