-- Independent of OSM replication, checkpoints and public identity releases.
CREATE TABLE poi_enrichment (
    poi_id bigint PRIMARY KEY,
    osm text NOT NULL,
    version integer NOT NULL,
    sources jsonb NOT NULL,
    fields jsonb NOT NULL
);
CREATE TABLE enrichment_snapshot (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    digest text NOT NULL
);
