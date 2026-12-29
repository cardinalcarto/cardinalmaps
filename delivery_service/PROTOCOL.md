# Shared maps delivery v1

The client sends `POST /v1/maps/<action>` with `Content-Type: application/octet-stream`.
Use HTTPS outside local development. No query parameters or content encoding.
Each request has the voice installation identity's public keys and signatures,
with a separate signing domain for maps. The binary message has these fields in order.

| Field | Bytes |
| --- | ---: |
| Ed25519 public key | 32 |
| ML-DSA-65 public key | 1952 |
| Ed25519 signature | 64 |
| ML-DSA-65 signature | 3309 |
| Unix time in milliseconds, unsigned big endian | 8 |
| Fresh random nonce | 16 |
| UTF-8 JSON request | remaining |

Both signatures authenticate exactly the same byte string. In the notation
below, `||` is concatenation and `\0` is one zero byte.

```
"cardinal.place/maps/auth/v1\0" || ed_public || ml_public ||
"/v1/maps/<action>\n" || timestamp || nonce || json
```

The service accepts a five-minute clock difference and claims each nonce once
per installation. To retry, keep the same operation ID and payload but sign
a new envelope. The signed path starts at `/v1` even behind a prefix-stripping
reverse proxy. An installation ID is the lowercase hex SHA-256 digest of
`ed_public || ml_public`. Map, operation, invitation and request IDs each use
16 random bytes rendered as 32 lowercase hex digits. Binary fields in JSON use
unpadded base64url. Counters are nonnegative integers. Roles are `viewer` and
`admin` (Editor in the app). Every admin has the same authority.

## Actions

All successes return HTTP 200 and a JSON object. The braces below list fields.
Every request includes `map`. The service rejects unknown fields.

| Action | Request | Response |
| --- | --- | --- |
| `create` | `{map,op}` | `{head:0}` and the creator becomes an admin. The creation op can be reported. |
| `close` | `{map,op,expected}` | `{}`. Any active admin can delete the map for everyone. Exact retries succeed. |
| `append` | `{map,expected,op,kind,body,...}` | `{seq}` for the accepted event. See the event table. |
| `withdraw` | `{map,op}` | `{seq}` if this installation's append succeeded, otherwise `{seq:null}` and block a delayed copy. |
| `fetch` | `{map,after}` | `{head,events:[{seq,op,kind,body,sender,...}]}`, in ascending sequence order. |
| `join` | `{map,invite,request,package,proof}` | `{}`. The request ID doubles as its reportable op. |
| `waiting` | `{map}` | `{requests:[{invite,request,applicant,package,proof}]}` for pending joins. Admin only. |
| `decline` | `{map,request}` | `{}`. Admin only. |
| `cancel` | `{map,request}` | `{}`. Applicant only. An admission that already succeeded returns 409. |
| `status` | `{map,request}` | `{state}` for `pending`, `cancelled`, `declined` or `revoked`. For `admitted`, also `seq,welcome,snapshot,sender,role`. Applicant only. |
| `report` | `{map,op,reason}` | `{}`. The service looks up the submitter of the referenced operation. |
| `report` | `{map,submission,reason,details?}` | `{}`. Whole-map report. The client generates one submission ID per report and reuses it on retries. |

## Event kinds

An append's `body` is always an opaque MLS message. It contains a Commit for
`admit` and `remove`. The other kinds carry application ciphertext. Every
accepted append advances the per-map head exactly once, starting with 1.
The authenticated installation determines `sender`. All event-specific fields
are returned on fetch except `welcome`, which only its recipient gets via
`status`. Edits, role changes and admission decisions must also be validated
by clients before applying them.

For `profile` and `leave` only, the fetch response's `body` carries the
original signed append request, base64url encoded. Its JSON contains the
MLS ciphertext in the usual `body` field. Bound either signed request to
32 KiB. Peers verify both signatures for `/v1/maps/append`, the installation
ID against the MLS roster, the map, opcode, operation and `expected + 1 == seq`.
The ordered position supplies freshness on replaying the log. A bad signature
or header stops sync. An authenticated member's unreadable profile has no
effect, and a signed leave still requests that installation's own removal.
This keeps a broken viewer from locking the group's log. Only a valid MLS
application message can set a profile, and only an MLS Commit can remove a
member. No other event kind can be skipped this way.

| Kind | More fields | Rules |
| --- | --- | --- |
| `edit` | none | Admin only. |
| `profile` | none | Any member. |
| `link` | `invite,previous,verifier` | Any admin creates or replaces the map's request link. Pass null for the first link, or its current ID in `previous` for a reset. The verifier is an ML-DSA-65 public key. |
| `admit` | `request,target,role,welcome,snapshot` | An admin chooses the role when approving a pending request. Target must match the applicant. |
| `role` | `target,role` | Change another active member's role. Preserve at least one admin. |
| `remove` | `target` | An admin removes another member with a new MLS epoch. Preserve at least one admin. |
| `leave` | none | Any member with another admin available. A remaining admin completes removal. |

A stale `expected` conflicts. The same authenticated operation retried with
the same payload returns the original result even if the head has advanced.
IDs cannot be reused for a different operation. On conflict fetch, validate,
and rebase before issuing a new operation. A fetch page can contain fewer
events than the head indicates. Continue from the last delivered `seq` while
it is below `head`. A new member starts with their admission snapshot and
fetches strictly after the admission sequence. A removed installation cannot
fetch the map or recover the old Welcome by retrying status.

## Joins and reports

The database permits one active link per map. Replacing it under the map
lock revokes the previous link and its pending requests in the same transaction.
A stale replacement or concurrent creation returns 409. Fetch and use the
winner's link. Existing members keep access. Demoting or removing the issuer
or accepting their leave request also retires the link. A member awaiting
removal can no longer append or approve requests. Their fetch and Welcome
retrieval return 410.

Migration 0005 retires the old per-issuer links and pending requests.
Clients still authenticate historical `invite` and `revoke` events when
catching up. New appends must use `link`.

While any installation awaits removal, only `leave` and `remove` can be
appended. An admin automatically commits removals before publishing queued
edits. This prevents sharing new content under a departing member's epoch.

The applicant creates a fresh KeyPackage and supplies its encoded,
installation-bound bytes in `package`.
The `https://cardinal.place/map/join#` fragment encodes 130 bytes in
unpadded base64url. The first 98 bytes concatenate version 1, byte 0
(request access), raw map and invite IDs, the issuer's raw
installation ID and the SHA-256 digest of a random 32-byte nonce kept in
the MLS group. The last 32 bytes are derived from the group nonce with
HKDF-SHA256, no salt and `"cardinal.place/maps/request-link/v1\0"` as info.
The app offers the URL to admins. All members with the group grant can
derive it and anyone holding it can forward it. Every request still needs
an admin's approval. The client derives the 32-byte ML-DSA-65 seed with
HKDF-SHA256 using that secret as
input key material, no salt and `"cardinal.place/maps/link/v1\0" || first_98_bytes`
as info. This binds the invitation and issuer to the
registered verifier. The recipient checks the group nonce after admission.

The link's private signing material never goes to the service. Its ML-DSA-65
`proof` authenticates the following bytes, using ASCII hex for every ID and
the raw decoded package bytes.

```
"cardinal.place/maps/join/v1\0" || map || invite || request || applicant || package
```

The signed KeyPackage can carry the
applicant's profile in private-use extension `0xff01`. It appears only on
the KeyPackage. The leaf advertises support for the extension.
Requests without a profile still have a matching code.

The preview uses XChaCha20-Poly1305. Derive 32 bytes with HKDF-SHA256
using the 32-byte nonce digest from the fragment as input key material,
no salt, and the following info with fixed-width ASCII hex identifiers.

```
"cardinal.place/maps/request-profile/v1\0" || map || invite || applicant
```

The extension contains a random 24-byte nonce followed by the ciphertext
and 16-byte tag. The plaintext is the UTF-8 profile (avatar, space, name)
padded on the right with zero bytes to 512 bytes. There is no additional
authenticated data. Verify the link proof, KeyPackage signature and
installation binding before displaying a preview. The service sees neither
the fragment nor the group nonce. A party with the link or the group grant
and a copy of the request can read that request's preview. Only current
admins can fetch pending requests through the delivery API.

Admins verify the invitation, proof and package before admitting the device.
The successful Commit, recipient Welcome, snapshot and ACL change publish
together. Any competing decision must re-read the latest state.

Only the applicant can cancel their own request. Cancellation and admission
are mutually exclusive. Cancelling again after a cancellation, decline or
revocation leaves that terminal state untouched. If admission won the race,
read `status` and use the normal member departure flow.

If the client blocked someone after sending a request but before learning
its outcome, it cancels a join or withdraws its own approval or role
change. Both actions serialize with the original write. A cancellation can
arrive before a delayed join. In that case the service remembers a digest
bound to the map, installation and operation in the replay cache for eleven
minutes, longer than any in-flight signed request can remain valid. A
withdrawal uses the same mechanism. Neither action cancels a different
editor's decision. An already committed membership requires separate removal.

Any active admin can delete a map with `close`. Permission and the expected
head are checked under the map lock. A stale head returns 409. A successful
close revokes all memberships, invitations and pending requests. Subsequent
fetches and joins return 410. An exact retry with the original operation ID
returns 200. There is no next MLS epoch.

The same transaction drops stored messages, Welcomes, snapshots and join
packages, and queues deletion of objects from the payload bucket. The service
retains the closed map ID, membership and operation metadata, terminal request
status and moderation cases. This supports retries and offline reports.

Report reasons are `consent`, `impersonation`, `offensive` and `other`.
Members may report older operations represented in their initial snapshot.
An offline report can arrive after the reporter was removed, even if the map
has since closed. In that case the referenced event or profile admission
must precede the reporter's removal from their most recent membership.
Members present at deletion can report through the final event.
Unaccepted requests still require a current admin. A former member receives
410 for every ineligible reference, including unknown operations. Reporting
does not restore read or write access or suspend a map. An operation
report identifies the submitter and reporter. It has no text field.

A whole-map report requires current or past membership. It uses a fresh
16-byte hex `submission` ID and cannot specify an operation or member.
The service uses the map creation operation to correlate cases. It records
no subject for the case. The optional `details` field is reporter-supplied
plain text, limited to 4,096 UTF-8 bytes. LF is allowed. Other control
characters, line and paragraph separators and bidi controls are rejected.
The service deduplicates retries by reporter, map creation operation and
submission ID. It retains no digest of the explanation.

The client attaches no names, places, notes, ciphertext or keys to either
report type. Treat explanations as sensitive, unverified user input.

## Errors and bounds

| Status | Meaning |
| --- | --- |
| 400 | Invalid fields, encoding or shape. |
| 401 | Invalid signature, stale timestamp or replayed nonce. |
| 403 | Caller lacks authority or the invitation proof is invalid. |
| 404 | Missing map, request, invite or operation. |
| 409 | Stale head, conflicting decision, invalid transition or reused ID. |
| 410 | Membership removed, invitation revoked or map closed. |
| 413 | Request too large. |
| 415 | Unsupported media type or encoding. |
| 429 | Pending request, traffic or daily write limit reached. Retry later. |
| 503 | Storage unavailable. Retry with a fresh nonce. |

For a verified, nonce-claimed request the application returns a JSON object
with numeric `status` and string `request` on 403, 404, 409 and 410. The latter
is lowercase hex SHA-256 of `ed_public || ml_public || nonce`, the existing
replay-cache digest. Both must match before the client retires local state.
An unrecognized response is retryable. This catches proxy errors and crossed
responses. The service still controls availability and can return a false
removal decision to the departing device. Peers require an authenticated
MLS Commit for roster changes. Upgrade the service before the clients.

The signed request is at most 32 MiB. Each decoded MLS event body, Welcome
or snapshot is nonempty and at most 8 MiB. KeyPackages are at most 128 KiB.
Fetch returns up to 64 events with a total of 2 MiB of decoded payloads
per page, or one larger event by itself. The largest admission carries a
body and snapshot on fetch, or a Welcome and snapshot on status. Either
response stays under 22 MiB after base64url encoding. A map can have up to
64 pending requests, keeping the encoded waiting response under 12 MiB.
The service never echoes submitted values in errors.

Treat 429 and 503 as temporary. Preserve pending work and use a fresh
envelope when retrying the same operation. A 429 with `Retry-After` gives
the delay in seconds until a daily writing allowance resets. Map creation,
uploads and reports have independent allowances. See the
[deployment budgets](README.md#resource-budgets).
