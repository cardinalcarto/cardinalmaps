# Live traffic fetcher

One always-running Fly Machine queries each enabled traffic provider's API on a
schedule, turns every response into a provider-neutral document, and publishes it
to object storage. It is the only thing that queries the providers, because they
limit request rates; the conflator beside each router reads what it publishes and
never asks a provider itself.

The program is `valinor-live-traffic-fetch`, in the valinor workspace. The
documents, the manifest, and the provider modules are defined in
`valinor-live-traffic`, which is also what the conflator reads them with. The
fetcher only parses JSON: it has no map data and does no matching, so the
smallest machine is enough (measured below).

A provider is enabled by its credential being in the environment:

| Provider | Credential | Feeds (kind, interval) |
|---|---|---|
| WSDOT Traveler Information API | `WSDOT_ACCESS_CODE` | `flow` (readings, 90 s), `travel-times` (corridors, 120 s), `alerts` (events, 60 s) |
| ODOT TripCheck API | `ODOT_SUBSCRIPTION_KEY` | `detectors` (readings, 120 s), `incidents` (events, 60 s) |

With no provider enabled the program exits with an error.

Each feed has its own refresh schedule. A healthy feed is due again one interval
after its last refresh started, without waiting for other feeds. A failed refresh
is retried with exponential backoff from 15 seconds to 5 minutes, and a feed the
provider refuses (HTTP 403) or throttles (429) waits the full 5 minutes at once.
Requests time out after 30 seconds, responses over 32 MiB are refused, and
redirects are not followed (one would carry the credential with it).

A refresh either publishes a whole new document or changes nothing. A failed
download, a response that isn't what the provider documents (an error page, or an
empty list from a feed that always has hundreds of entries), and a failed upload
all leave the previous object in place, to expire, and so does a panic (a bug): one
in a provider module counts as a response the module rejected, and any other fails
the refresh at stage `panic`; either way the feed backs off and tries again. Within a
good response, a
record the provider module can't use is dropped and counted, and the rest is
published; which is which is documented at the top of each provider module.

ODOT's detector readings name a station by number, and its location is in a
separate inventory that ODOT refreshes daily. The fetcher keeps the inventory in
memory, asks for it again every 6 hours, and joins the two, so every reading in
the document carries its location. If the inventory can't be refreshed, or comes
back malformed, the copy in hand keeps serving. Each response is checked on its
own first, so a failure is put down to the right one: while the roadway data is
failing, the inventory isn't downloaded again, and a new inventory that doesn't fit
the data is set aside and asked for again with backoff.

## Object layout

```
<prefix>/manifest.json
<prefix>/<provider>/<feed>.json
```

The prefix is `live-traffic` unless `--prefix` (or `LIVE_TRAFFIC_PREFIX`) says
otherwise. The manifest lists every document, so consumers discover providers
without configuration. It is written at start; it changes only when the set of
enabled providers does, which takes a restart.

```json
{"format": "valinor_live_traffic_manifest", "version": 1, "documents": [
  {"provider": "wsdot", "feed": "flow", "kind": "readings",
   "key": "wsdot/flow.json", "interval_s": 90}
]}
```

Keys in the manifest are relative to the manifest. A feed stays in the manifest
while its provider is enabled, whether or not it has been published yet: a
document may be missing just after a first start, or forever if its provider
never answers.

## Freshness contract for consumers

Every document carries `fetched_at`, the Unix time (seconds) of the successful
upstream download it was made from. The object's `x-amz-meta-fetched-at` header
carries the same number, so freshness can be checked with a `HEAD`.
`Cache-Control: no-cache` allows revalidation without serving an outdated object
as a fresh one.

- `fetched_at` says the fetcher is alive, not that the data is new. Each reading
  and corridor has its own `observed_at`, and each event its `updated_at`, from
  the provider; a station can report a reading that is hours old in a document
  fetched seconds ago. Judge each record by its own time.
- Checking more often than a document's `interval_s` gains nothing.
- A consumer should stop trusting a document a few intervals after `fetched_at`
  (the conflator's choice; 5 minutes leaves room for two failed refreshes of the
  slowest feed and one backoff), and treat a missing object the same way.
- Readers reject a `format` or `version` they don't know.

## Logs

One line per refresh: provider, feed, sizes in and out, counts of readings,
corridors, and events, dropped and skipped records with their reasons, and
download, parse, and upload durations. A failure names the stage (`request`,
`download`, `parse`, `serialize`, `upload`), the HTTP status if there was one, how
many failures in a row, and when the retry is due. Once a minute a `status` line
gives the number of feeds, how many have never been refreshed or are failing, the
oldest document's age and name, the longest interval between two publishes,
outcomes by stage since the last line, CPU seconds, and peak RSS.

Provider URLs and request headers are never logged: they carry the credentials.
Errors from the HTTP client are reduced to a kind (`timeout`, `connect`, `tls`),
and the client's own logging is off at every `RUST_LOG` level.

`dropped` above zero means a provider sent records this build doesn't understand:
look at the reasons, and at the provider module's documentation of them.

What healthy logs look like across the whole pipeline (fetcher, conflator, and router),
and what to check when traffic is missing or wrong, is in the
[live traffic runbook](../../valinor/docs/live-traffic-runbook.md).

## Deploy

`fly.toml` and the `Dockerfile` here are examples. Build the image with the
valinor workspace as its context:

```sh
podman build -f deploy/live-traffic-fetch/Dockerfile -t cardinal-live-traffic-fetch valinor
```

Set the image in `fly.toml` to an immutable tag, set `app` and `BUCKET_NAME` to
your own, create the application, and configure the provider credentials and
write credentials for the bucket:

```sh
fly apps create example-live-traffic-fetch
fly secrets set WSDOT_ACCESS_CODE=... ODOT_SUBSCRIPTION_KEY=... -a example-live-traffic-fetch
fly secrets set AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=... -a example-live-traffic-fetch
fly deploy -c deploy/live-traffic-fetch/fly.toml --ha=false
fly scale count 1 -a example-live-traffic-fetch
```

There is no listening service; the machine must stay running, and only one
instance should run: two would double the requests to every provider. Use a
bucket-scoped credential with permission to put objects under the prefix.

`BUCKET_NAME`, `AWS_ENDPOINT_URL_S3`, and `AWS_REGION` (default `auto`) name the
bucket; `LIVE_TRAFFIC_S3_URL_STYLE` is `path` (default) or `virtual-host`.

A WSDOT access code is issued for an email address at
<https://wsdot.wa.gov/traffic/api/>. An ODOT subscription key comes from
subscribing to the "TripCheck Data" product at
<https://apiportal.odot.state.or.us/>, which means agreeing to its terms of use:
read them before publishing ODOT's data from a bucket others can read (they ask
republishers to credit the agency providing the data and to repeat ODOT's
disclaimer).

With both providers enabled, the five feeds download about 0.8 MB a minute and
publish about 0.5 MB. A ten-minute trial on a development machine (not on Fly)
used 0.15 CPU seconds in all and 25 MB of memory at its peak, so a shared-cpu-1x
machine with 256 MB has ample room.

## Run locally

`--output-dir` writes the same keys as files instead of to a bucket (each file
is written whole and renamed into place, so readers never see part of one):

```sh
WSDOT_ACCESS_CODE=... cargo run --release -p valinor-live-traffic-fetch -- --output-dir /tmp/live-traffic
```

Tests use synthetic fixtures only; real provider responses are not kept in the
repository. To check the parsers against responses you have saved elsewhere:

```sh
WSDOT_SAMPLES=/path/to/wsdot ODOT_SAMPLES=/path/to/odot \
  cargo test -p valinor-live-traffic -- --ignored real_samples --nocapture
```

## Add a provider

1. Write its module in `valinor/valinor-live-traffic/src/providers/`, beside
   `wsdot.rs` and `odot.rs`, implementing `Provider`: its feeds and intervals
   (inside the provider's rate limits), the request for each input (URL and
   headers), and a pure parser from response bytes to a `Document`. Decide, and
   document at the top of the module, what fails a whole response and what drops
   one record. Never infer a road closure from free text.
2. Test it on synthetic fixtures (`valinor-live-traffic/fixtures/<provider>/`),
   with snapshots, and add an ignored test over real responses saved outside the
   repository.
3. Add one entry to `REGISTRY` in
   `valinor/valinor-live-traffic-fetch/src/registry.rs`, naming the environment
   variable that holds its credential.
4. Set the credential with `fly secrets set`, and deploy.

The fetcher, the manifest, and the object layout need no change.
