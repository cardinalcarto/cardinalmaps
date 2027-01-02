# Shared maps delivery service

Cardinal clients create an OpenMLS group for each shared map. This Rust
service orders messages for that group, routes invitations and Welcomes,
and queues abuse reports for the [operator CLI](../deploy/cardinal-place/moderate.js).
It stores opaque MLS messages. The phones manage private keys, validate
membership changes and merge Loro updates. See the [wire contract](PROTOCOL.md).
The [demo guide](../docs/shared-maps.md) covers the Flutter build, two
installations and the disposable end-to-end test.

## Container image

The [Images workflow](../.github/workflows/images.yml) publishes
`ghcr.io/cardinalcarto/cardinal-delivery` with `main` and `sha-<short commit>`
tags. Pin the tag from a successful build in the backend deployment.
The same image runs migrations and serves requests. It includes `psql` and
`/opt/maps/runtime-grants.sql` for the migration init container.

Build from the repository root to include the shared installation verifier.

```sh
docker build -f delivery_service/Dockerfile -t cardinal-delivery .
```

## Run locally

Use the repository's Rust toolchain and a dedicated PostgreSQL database.
Build from this checkout with `cargo build --locked` in `delivery_service/`.
The service uses [the same installation verifier as the app](../crates/sharing_identity/).
Include `crates/sharing_identity/` alongside `delivery_service/` in an isolated
build context. The service runs SQLx migrations at startup. Run these commands
from `delivery_service/`. With a local database already available, set
`DATABASE_URL` and skip the temporary cluster setup.

```sh
# Private, disposable PostgreSQL on a Unix socket. Run as an unprivileged user.
work=$(mktemp -d)
initdb -D "$work/db" --auth-local=trust --auth-host=reject --username=deliverytest
pg_ctl -D "$work/db" -l "$work/postgres.log" -o "-k $work -c listen_addresses=''" start
createdb -h "$work" -U deliverytest maps
export DATABASE_URL="postgres://deliverytest@localhost/maps?host=$work"

cargo run --locked -- --postgres-only
```

The default address is `127.0.0.1:8788`. Use `--bind` or `DELIVERY_BIND` to
change it. Check `GET /health` from a second terminal. A successful response
confirms PostgreSQL connectivity. The client API starts at `/v1/maps/`.

```sh
curl --fail http://127.0.0.1:8788/health
```

In local `--postgres-only` mode every payload stays in the database and
the moderation queue stays local. No report reaches a moderator in this
mode. Use a fresh local database for this mode. An installation that has
already moved payloads to object storage needs its bucket to read them.

After stopping the service and completing any tests with the disposable
cluster, shut down the private server in the shell that started it.

```sh
pg_ctl -D "$work/db" stop
```

## Separate migration and serving roles

For a public deployment use a dedicated database and separate jobs. The
default `DELIVERY_MIGRATIONS=auto` keeps local startup convenient.

1. As the schema owner, run `delivery_service --migrations only` with just
   its own `DATABASE_URL`. This exits without binding a port or opening a
   bucket. Apply the migration-specific prerequisites below first.
2. Provision a separate login for the server with no schema ownership,
   role management, database creation or membership in the owner role.
   Check that untrusted roles cannot create objects in the search path.
   In a dedicated database, revoke public creation rights on the public
   schema if needed. See [PostgreSQL schema privileges](https://www.postgresql.org/docs/current/ddl-schemas.html#DDL-SCHEMAS-PRIV).
3. After each migration, connect `psql` to that database as the owner.
   Run `psql -X -v ON_ERROR_STOP=1 -v runtime_role=delivery_runtime -f runtime-grants.sql`
   from this directory with the actual role name. The script grants data
   access and read-only access to migration receipts. It does not remove
   existing privileges.
4. Give the server only the runtime login and set
   `DELIVERY_MIGRATIONS=verify`. Startup checks all migration versions,
   checksums and completion flags before listening. All replicas should
   use the same build and budget settings.

The serving pool waits up to five seconds for a connection. Its sessions
set a five-second lock timeout, a 20-second statement timeout and a
45-second idle-in-transaction timeout. The outbox can wait up to 30
seconds for a bucket operation. Migration jobs use their own connection.

## Private S3-compatible storage

Without `--postgres-only`, supply both sets of environment variables from a
secret manager. Use separate credentials for payloads and reports. Neither
bucket needs public access.

| Setting | Map ciphertext | Moderation cases |
| --- | --- | --- |
| Endpoint | `DELIVERY_S3_ENDPOINT` | `DELIVERY_REPORTS_S3_ENDPOINT` |
| Bucket | `DELIVERY_S3_BUCKET` | `DELIVERY_REPORTS_S3_BUCKET` |
| Region | `DELIVERY_S3_REGION` | `DELIVERY_REPORTS_S3_REGION` |
| Access key ID | `DELIVERY_S3_ACCESS_KEY_ID` | `DELIVERY_REPORTS_S3_ACCESS_KEY_ID` |
| Secret access key | `DELIVERY_S3_SECRET_ACCESS_KEY` | `DELIVERY_REPORTS_S3_SECRET_ACCESS_KEY` |
| Optional virtual-host addressing | `DELIVERY_S3_VIRTUAL_HOST=true` | `DELIVERY_REPORTS_S3_VIRTUAL_HOST=true` |

Both default to path-style addressing. Use HTTPS outside loopback. For the
existing operator workflow, the reports endpoint is `https://t3.storage.dev`,
the region is `auto` and the bucket matches the CLI's `MAP_REPORTS_BUCKET`.
Grant the delivery process only GET, PUT and DELETE on `maps/payloads/` in the
ciphertext bucket and conditional PUT on `voices/map-reports/` in the
moderation bucket. Keep these credentials separate from the Worker and CLI.

Set `DELIVERY_INLINE_BYTES` or `--inline-bytes` to control the threshold
(default 65,536). Exact-size and smaller MLS payloads stay in PostgreSQL.
Above it, the same transaction that accepts the operation stages the bytes
and a random object key. A background worker writes them to S3 and clears
the database copy after a successful PUT. During an upload outage the
staged copy remains readable. The worker retries on restart using the same
key. Once offloaded, a payload needs a working bucket. Reads check both
length and digest before returning it. The threshold applies to new writes.

The service serializes competing updates by locking the map row. One
transaction records the operation ID, sequence, ACL changes, payloads and
any recipient-specific Welcome. A retry with the original JSON and a new
signed nonce receives the original sequence. Clients must still verify the
authenticated MLS sender and reject unauthorized or malformed updates.

## Monitor queued storage operations

Stop older delivery processes before applying migration 0004 at startup.
The migration schedules existing staged payloads and reports. The worker
drains the queues independently so a slow payload upload cannot hold up
new moderation reports. Each queue serves the earliest eligible item first.
Failed uploads and deletes keep their object keys. The worker retains
any staged bytes and retries after five seconds. Delays double on each failure up to five minutes and persist
across restarts. Retries continue indefinitely while other items proceed.

`GET /health` checks database connectivity only. For private monitoring,
grant a restricted database role `SELECT` on the aggregate view and run

```sql
SELECT queue, pending, retrying, ready, oldest_overdue
FROM delivery_outbox_health;
```

`pending` counts all staged items in each queue. `retrying` counts those
with a previous failure, including ones waiting for their next attempt.
`ready` counts eligible items and `oldest_overdue` shows how long the oldest
eligible item has waited. Investigate sustained retries or growing overdue
time. In `--postgres-only` mode reports stay pending by design.

## Cancel, leave or close

An applicant can withdraw a pending request with `cancel`. A concurrent
admission may win. After a 409, check `status` and leave as a member if
admitted. An accepted `leave` immediately blocks further fetches and Welcome
retrieval by that installation. A remaining editor completes the member's
departure by committing their MLS removal. While departure is pending they
still possess the current epoch's keys and count as a member.
Each map can have one invitation link. Anyone holding it can request access.
An editor must approve the request and choose a role. Resetting the link
revokes pending requests and leaves existing members in place. Demotion,
departure or removal of the issuer also retires the link. Migration 0005
retires all previous per-issuer invitations and their pending requests.

Any editor can delete a map for everyone with `close` at the current
sequence number. This invalidates all access, invitations and pending
requests. The service clears the map's PostgreSQL payloads and queues
object deletions in the payload outbox. Existing reports and the metadata
needed for retries and offline reports survive. Members' devices drop
shared content when they next sync. Previously saved copies can remain.
The original close operation can safely be retried after a timeout.

Before migration 0006, stop older workers and grant DELETE on the payload
prefix. Check the bucket's version retention and backup lifecycle separately.
The migration changes the handling of future deletions. It leaves maps
closed under the earlier retention policy untouched.

The database serializes uploads and deletes while the worker holds the
payload row lock. If a provider finishes a timed-out PUT after acknowledging
a later DELETE, an unreferenced encrypted object can remain. The outbox
cannot see it. A guarantee of physical erasure requires provider ordering
guarantees or reconciliation of the private payload prefix with PostgreSQL.

## Review shared map reports

The service checks membership and queues a private case with a random case
ID, a reason, the reporter's installation fingerprint and the receipt time.
A report does not include a copy of the encrypted map or a decryption key.

- **Whole map** cases use the map's creation operation for correlation. They
  can contain up to 4,096 UTF-8 bytes of plain text written by the reporter.
  Treat it as sensitive, unverified input. The case has no subject. The CLI
  can display or dismiss it. It cannot issue a warning against the creator
  or last editor on this basis.
- **Specific activity** cases include the operation and its submitter's
  installation fingerprint. These reports contain no free text. They identify
  an upload but cannot establish its contents.

Former members can still submit a map report or finish reporting an event
or admitted profile that predates their removal. This does not restore map
access. Reports of pending join requests require a current editor.

The [voice moderation operator](../deploy/cardinal-place/README.md#review-reports)
needs a dedicated key with list, get and conditional PUT on `voices/map-reports/`
in the reports bucket. Configure the CLI's `MAP_REPORTS_*` variables for that
bucket and keep `VOICE_*` on the existing inbox bucket for warnings. The
Worker does not need access to map cases. After installing the CLI
dependencies, run from `deploy/cardinal-place/`.

```sh
node moderate.js list maps
node moderate.js show "map:$case_id"
node moderate.js dismiss "map:$case_id"
# For specific activity only, send a private warning and close the case.
node moderate.js warn "map:$case_id" "Please respect other members."
```

The CLI only accepts the typed map commands for these cases. Dismiss clears
the case. A warning goes to the subject's existing signed inbox. Neither
operation suspends a map, changes its membership or affects a voice link.
The service clears the staged report, including any explanation, after queue
delivery and keeps a retry digest for one day. Closing a case replaces its
contents with a zero-byte object using the original ETag. Keep this empty
object so an interrupted upload cannot recreate a dismissed report. The CLI
omits it from listings. Check the bucket's version and backup retention
separately. If closing fails, retry the command. The newest 20 inbox notices
are checked to avoid duplicate warnings on retries.

## Privacy and operational limits

Use an HTTPS reverse proxy that preserves the signed API path or strips
only an external prefix. Disable request tracing, body logging and caching
at every hop. Keep database statement parameters, errors with row values,
presigned URLs and credentials out of logs. The service emits startup and
aggregate failure messages only.

The shared installation identity makes map membership and uploads linkable
across maps and voice shares. The service learns that identifier, roles,
membership changes, link resets, message sizes and timing. It does
not need map names, coordinates, notes, display names or link secrets.
Blocking stays on the device. Clearing installation data can change the ID.

### Resource budgets

| Setting | Default | Scope |
| --- | ---: | --- |
| `DELIVERY_REQUESTS_PER_SECOND` | 128 | API requests per process, with a two-second burst |
| `DELIVERY_MIB_PER_SECOND` | 16 | Per process, independently for incoming bytes and payload reads |
| `DELIVERY_MAPS_PER_DAY` | 64 | New maps per installation |
| `DELIVERY_UPLOAD_MIB_PER_DAY` | 128 | Signed bytes in new joins and appends per installation, minimum 32 |
| `DELIVERY_REPORTS_PER_DAY` | 64 | New moderation cases per installation |

These starting values have not been sized against production traffic.
The server admits eight concurrent API calls. It meters incoming body
frames before verifying signatures. It allows 30 seconds to read a body,
then up to 25 seconds for database and storage work after verification.
Health checks use a separate slot. A map accepts up to 64 pending requests.

Each process also meters verified installations at eight requests per
second with a burst of 128 for catch-up. Each gets 4 MiB/s in each
direction. Byte budgets allow two seconds of burst or 32 MiB, whichever
is greater. Reads reserve the page's decoded bytes before any bucket GET,
with a minimum total of 32 KiB times the number of payloads. These
short-lived meters use a bounded cache of 16,384 active installation IDs.
Five-minute cleanup passes drop entries idle for at least a minute.

Migration 0007 adds a counter row per writing installation per UTC day.
It stores the installation ID and aggregate counts, with no map IDs or
request contents. Cleanup drops previous days. Only newly committed
writes count against daily budgets across replicas. Exact retries still
use traffic capacity. Leave and removal events use no daily upload
allowance. Deletion, cancellations and withdrawals remain available.
Daily limits return 429 with `Retry-After` in seconds until UTC midnight.

Before opening ingress, restrict origin access to the proxy and keep
`/health` private. Forward only the documented API paths and methods.
Set connection, header, body and response deadlines, a 32 MiB maximum
body, and aggregate and per-source limits **at the edge**. Ensure proxy
error pages and diagnostics omit bodies, request parameters and access
identifiers. Track aggregate 429/503 rates and outbox depth.
Installation keys are disposable, and each replica has its own traffic
budget. Set fleet limits independently of these application controls.

Open maps retain their event logs, requests and encrypted payloads for
catch-up. There is no history compaction or automatic expiry. Monitor
PostgreSQL disk and WAL space, object storage growth and bucket costs.
Configure capacity alerts and a retention policy before public rollout.

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The default test command skips integration tests that require PostgreSQL.
Run all of them with a **disposable** `DATABASE_URL` whose user can create
databases, for example the temporary cluster above. SQLx creates isolated
test databases. The S3 fixture binds only to loopback and uses fake credentials.

```sh
cargo test --locked -- --include-ignored
```

Coverage includes signature verification, nonce replay, simultaneous
editor decisions, admissions, cancellation races, revocation, removal,
re-entry, closing a map, pagination, private reports, threshold boundaries,
storage corruption, lost upload responses, per-object rejection, backlog
monitoring and retry after restart. For the operator tests, prepare the
[Worker dependencies](../deploy/cardinal-place/README.md#local-checks)
and run `node moderation.test.js` from `deploy/cardinal-place/`.
