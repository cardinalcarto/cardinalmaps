# Example deployment

This directory is an example of hosting Cardinal's backend: a tileserver, a
geocoder and a router serving data built by `data_pipeline/`, the POI database that
gives POIs their stable identifiers, and the endpoint that receives the phones' trace
reports for traffic priors. Adapt it to your own cluster; nothing
else in the project depends on how it's deployed.

It assumes:

- a single-node [k3s](https://k3s.io/) cluster, for its Helm controller and
  `local-path` storage;
- the [Tailscale Kubernetes operator](https://tailscale.com/kb/1236/kubernetes-operator)
  with Funnel, to expose the services publicly;
- that data builds run on the node itself, so they can write releases straight
  into the volume the services read.

Everything runs in the `cardinal` namespace, behind one public hostname:

| Path | Service |
| --- | --- |
| `/tiles/basemap/{z}/{x}/{y}` | [Martin](https://maplibre.org/martin/) serving the release's `tiles.mbtiles` (TileJSON at `/tiles/basemap`) |
| `/geocoder/v1/search?q=…` | `airmail_service` serving the release's `index/`, `categories/` and `tagger.model` ([API](../airmail/airmail_service/openapi.yaml)) |
| `/routing/route`, `/routing/status`, … | `valinor-server` ([Valinor](../valinor/docs/routing.md)) serving the release's `routing/`, with Valhalla's API under the prefix |
| `/traces/v1/trace-report` | [`trace_ingest`](../trace_ingest/README.md), which stores the phones' trace reports in a bucket (opt-in, see "Trace reports") |

A Caddy proxy ([cardinal/proxy/Caddyfile](cardinal/proxy/Caddyfile)) routes
the paths, so clients only need one base URL. Behind it, a
[CloudNativePG](https://cloudnative-pg.io/) database tracks POI identifiers,
and `poi-updater` applies OSM's daily diffs to it.

## Adapting it

`k8s/cardinal` is the example; a deployment is a kustomize overlay of it in
`k8s/local/`, which git ignores. `k8s/release.sh init [TAG]` creates one that
pins the images to `TAG` and holds the release being served in
`releases.env`. Apply the overlay, not `k8s/cardinal`, so the pins and the
release stay in effect:

```sh
kubectl apply -k k8s/local
```

Set `CARDINAL_SITE` to keep the overlay somewhere else. To change anything
else for your cluster, edit the example or patch it in the overlay:

| What | Where |
| --- | --- |
| Data directory | [cardinal/data-volume.yaml](cardinal/data-volume.yaml); set `CARDINAL_DATA` for `release.sh` if it isn't `/var/lib/cardinal` |
| Image registry | `newName` in [cardinal/kustomization.yaml](cardinal/kustomization.yaml)'s `images` |
| Image tags | `newTag` in `k8s/local/kustomization.yaml` |
| Public hostname and exposure | [cardinal/proxy/ingress.yaml](cardinal/proxy/ingress.yaml); replace it with your own ingress if you don't use Tailscale |
| Database storage and memory | [cardinal/poi/database.yaml](cardinal/poi/database.yaml) |
| Storage class | `local-path` in [cardinal/poi/database.yaml](cardinal/poi/database.yaml) and [cardinal/trace-ingest/deployment.yaml](cardinal/trace-ingest/deployment.yaml) |
| Trace reports' bucket | the `trace-ingest-storage` secret (see "Trace reports") |
| Traffic priors | a `routing-priors` ConfigMap in the overlay (see "Traffic priors") |

The data directory is a `hostPath` volume, which only suits a single node.
On a cluster with more, replace it with a `local` volume whose node affinity
names the build node, or put the releases on shared storage.

## Images

[.github/workflows/images.yml](../.github/workflows/images.yml) publishes
`cardinal-poi-service`, `cardinal-airmail`, `cardinal-valinor` (from
`valinor/Containerfile`) and `cardinal-trace-ingest` to the GitHub Container
Registry of the repository's owner on pushes to `main` that change
`poi_service/`, `airmail/`, `valinor/` or `trace_ingest/`, tagged
`sha-<short commit>` and `main`. To deploy a build, set `newTag` in
`k8s/local/kustomization.yaml` to its `sha-` tag and apply the overlay. `release.sh` uses the same images.

## Data releases

A release is a directory built from one OSM extract by the data pipeline
(`data_pipeline/README.md`), with POIs tagged from the POI database:

```
/var/lib/cardinal/
  planets/                 extracts, including the one the POI database was bootstrapped from
  wof/                     Who's On First databases for builds
  qrank/qrank.csv.gz       QRank, for POI importance (https://qrank.wmcloud.org)
  speeds/default_speeds.json  default speeds for routing tiles, if you use them
  releases/<id>/           tiles.mbtiles, index/, routing/, categories/, tagger.model, manifest.json
```

The tileserver, geocoder and router serve the release named by `MAP_RELEASE`
in `k8s/local/releases.env`. The tileserver and geocoder must serve the same
release, since the tiles and the index agree on POI identifiers, and the
router's tiles come from the same extract. Changing it rolls all three
deployments, and each new pod is ready before the old one stops.

```sh
k8s/release.sh build /var/lib/cardinal/planets/planet-261102.osm.pbf
k8s/release.sh promote planet-20261102
```

`build`:

1. checks that the POI database has applied diffs up to the extract's
   timestamp (`poi_service covers`), since POIs it hasn't seen would get no
   identifiers;
2. runs the pipeline's `build` against the database, through a port-forward
   on `localhost:5433` (`CARDINAL_DB_PORT`), into `releases/.<id>.partial`;
3. checks the outputs, writes `manifest.json` (extract, POI checkpoint, the
   index's schema version, where the models came from, the Valhalla image
   and default speeds the routing tiles were built with, git commit), and
   renames the directory to `releases/<id>`.

The ID defaults to the extract's name and date (`planet-20261102`,
`washington-20261101`); pass `--id` to choose another. `--wof-db` defaults to
`wof/whosonfirst-data-admin-latest.spatial.db` in the data directory, whose
administrative areas are all indexed, `--qrank` to `qrank/qrank.csv.gz`,
and `--routing-speeds` to `speeds/default_speeds.json`; those two are used if
they're there. The project doesn't ship default speeds; see "Routing tiles" in
`data_pipeline/README.md` for the format and a source. `--categories` and `--tagger` are the categorical
search models and the query tagger, which are trained by hand; they default to
the live release's `categories/` and `tagger.model`. Set
`DAGGER_ENGINE` if the pipeline's README says you need to. Only one build or
prune runs at a time.

`promote` only accepts finished releases (with a `manifest.json`, models in
`categories/` and a `tagger.model`, without which the geocoder won't start,
and `routing/tiles.tar`, without which the router won't). It writes the
overlay's `releases.env`, applies the overlay, waits for the rollout, and
checks that `/tiles/catalog` lists `basemap`, that `/geocoder/v1/search`
finds something for `--query` (default `park`), and that `/routing/status`
answers. To roll back, promote the
previous release.

The geocoder only reads indexes of the schema version it was built for, which
the manifest records, and exits at startup with any other. When a change
bumps the version, deploy the new image and promote a release built at that
commit together; the old pods keep serving until both are ready.

`list` shows finished releases and which one is live. `prune --keep N`
deletes all but the newest N (default 2), never the live one or the one the
overlay names, plus partial builds, after asking.

## Setting up

Once:

```sh
sudo mkdir -p /var/lib/cardinal/{planets,wof,releases}
sudo chown -R "$USER": /var/lib/cardinal
kubectl apply -f k8s/operators/cloudnative-pg.yaml
kubectl -n kube-system wait --for=condition=complete job/helm-install-cloudnative-pg --timeout=300s
kubectl -n cnpg-system rollout status deploy/cloudnative-pg
k8s/release.sh init sha-<short commit>
kubectl apply -k k8s/local
```

Martin, the geocoder and the router fail until a release is promoted, and `poi-updater`
until the POI database is bootstrapped.

### Bootstrapping the POI database

The POI database starts from a planet with element metadata (see
`poi_service/README.md`), which must be in the data directory's `planets/`:

```sh
k8s/release.sh bootstrap-pois /var/lib/cardinal/planets/planet-261005.osm.pbf
kubectl -n cardinal logs -f job/poi-bootstrap
```

For a quick test, use a Geofabrik extract and its updates:

```sh
k8s/release.sh bootstrap-pois /var/lib/cardinal/planets/washington-latest.osm.pbf \
  https://download.geofabrik.de/north-america/us/washington-updates/
```

Identifiers depend on the planet and replication URL, so changing either
means a new database: delete the `pois` cluster (which deletes its volume),
apply the overlay again, and bootstrap.

## Trace reports

`trace-ingest` stores the rows of the phones' trace reports in an S3-compatible bucket
(Tigris, for Cardinal), pooled by week, for the nightly job that learns traffic priors
(see [trace_ingest/README.md](../trace_ingest/README.md)). It is a kustomize component,
[cardinal/trace-ingest](cardinal/trace-ingest/kustomization.yaml), which `k8s/cardinal`
doesn't include, so an overlay runs it only if it adds it, with an image tag of its own
(`release.sh init` doesn't pin this one):

```yaml
components:
  - ../cardinal/trace-ingest
images:
  - name: ghcr.io/ellenhp/cardinal-trace-ingest
    newTag: sha-<short commit>
```

Without it, Caddy still routes `/traces/*`, and answers 502. The bucket, its endpoint, and
a key that may write under `trace-priors/rows/` come from a secret you create, without
which the pod doesn't start:

```sh
kubectl -n cardinal create secret generic trace-ingest-storage \
  --from-literal=endpoint=https://<s3 endpoint> \
  --from-literal=bucket=<bucket> \
  --from-literal=access-key-id=<key id> \
  --from-literal=secret-access-key=<secret>
```

Accepted uploads wait in the `trace-ingest-spool` volume until they're written, so it must
persist across restarts, and must not be backed up: the times of its files say when each
upload arrived. Nothing records requests to `/traces/`: Caddy skips its access log for the
path and passes on neither the client's address nor its user agent, and the service logs
nothing per request. Keep it that way in front of Caddy too: if you replace the Tailscale
ingress, turn off its access logging for the path, and leave the tailnet's network flow logs
off for this node.

## Traffic priors

The router can take the speeds its tiles lack from traffic priors: by region, road class,
and time of week (see
[valinor/docs/traffic-priors-from-schedules.md](../valinor/docs/traffic-priors-from-schedules.md)).
Priors are published as dated images with a pointer to the one to serve
(`cardinal-publish schedule-priors` and `schedule-priors-latest`, in
[publish/README.md](../publish/README.md)). Without any, the router uses the tiles' speeds
alone, which is what `k8s/cardinal` does. To serve priors, give the router the pointer's
URL in the overlay:

```yaml
configMapGenerator:
  - name: routing-priors
    namespace: cardinal
    literals:
      - SPEED_PROFILE=https://<bucket's public host>/releases/schedule-priors/latest.json
```

and apply the overlay. The `namespace` matters: without it kustomize doesn't connect the
ConfigMap to the router, which then starts without priors and says nothing
(`k8s/release.sh priors` refuses to run in that state, and the router's log names the
speed profile it loaded when it has one). The router fetches the pointer and the image it names as it starts,
checks every file in the image, and only then answers `/status`; it holds the image in
memory and writes nothing. It never reads the pointer again, so:

- **A new image is rolled out by restarting the router,** once the pointer names it:

  ```sh
  cardinal-publish schedule-priors-latest --target s3://BUCKET --date DATE
  sleep 60  # the bucket's public host may serve the earlier pointer for a minute
  k8s/release.sh priors DATE
  ```

  `priors` restarts the router's pods one at a time and prints the image the new pod
  loaded, from that pod's log. Given the date, it fails unless that is the image loaded:
  a pod started within a minute of the pointer's move can get the earlier pointer, load
  the earlier image, and become ready all the same. Run it again then. If the image can't
  be fetched or fails a check, the new pod never becomes ready, the old pods keep serving
  the image they have, and `priors` says so and prints the end of the new pod's log.
- **Going back is the same:** point the pointer at the earlier release, wait the minute,
  and run `k8s/release.sh priors` with its date.
- **Every start of a pod needs the bucket.** A pod that starts for any other reason (a new
  release of the tiles, a node restart) loads whatever the pointer names then, and can't
  start while the bucket can't be reached.
- **To stop serving priors,** remove the ConfigMap from the overlay and apply it.

The pods need to reach the bucket over HTTPS, and nothing else changes: the image is about
half a megabyte for the planet and loads in a fraction of a second.

## Notes

- Martin labels tiles `application/x-protobuf` even though they're MLT.
  Clients must not pick a decoder from the response's content type.
- The database isn't backed up. Losing it costs a bootstrap, not
  correctness: the same planet and diffs give the same identifiers. See
  CloudNativePG's documentation to add backups to object storage.
