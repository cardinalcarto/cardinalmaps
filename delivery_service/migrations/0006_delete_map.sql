-- Keep the minimal event and request metadata needed to honor offline
-- reports and terminal request status, without keeping the map payloads.
ALTER TABLE events ALTER COLUMN body DROP NOT NULL,
    ADD CONSTRAINT retired_event CHECK (
        body IS NOT NULL OR (welcome IS NULL AND snapshot IS NULL AND
            (fields = '{}'::jsonb OR fields->>'kind' = 'remove'))
    );
ALTER TABLE invites ALTER COLUMN verifier DROP NOT NULL,
    ADD CONSTRAINT retired_link CHECK (verifier IS NOT NULL OR revoked);
ALTER TABLE requests ALTER COLUMN package DROP NOT NULL,
    ALTER COLUMN proof DROP NOT NULL,
    ADD CONSTRAINT retired_request CHECK (
        (package IS NOT NULL AND proof IS NOT NULL) OR
        (package IS NULL AND proof IS NULL AND state <> 'pending')
    );

-- Avoid scanning all maps on each payload deletion and when cleaning up
-- the entire request history of one map.
CREATE INDEX events_body ON events (body) WHERE body IS NOT NULL;
CREATE INDEX events_welcome ON events (welcome) WHERE welcome IS NOT NULL;
CREATE INDEX events_snapshot ON events (snapshot) WHERE snapshot IS NOT NULL;
CREATE INDEX requests_package ON requests (package) WHERE package IS NOT NULL;
CREATE INDEX requests_map ON requests (map);

-- The object worker and map deletion lock the same row. A scheduled row
-- with no local bytes is a DELETE, including after an uncertain PUT.
ALTER TABLE payloads DROP CONSTRAINT payloads_check2,
    ADD COLUMN deleting boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT object_schedule CHECK (
        (next_attempt IS NOT NULL) = (object_key IS NOT NULL AND (body IS NOT NULL OR deleting))
        AND (NOT deleting OR (object_key IS NOT NULL AND body IS NULL))
    );
