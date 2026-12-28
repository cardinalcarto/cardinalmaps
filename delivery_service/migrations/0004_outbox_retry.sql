-- Order by the next eligible time. A failed item moves behind work already
-- waiting. Successful uploads leave no retry state or payload timestamp.
ALTER TABLE payloads ADD COLUMN next_attempt timestamptz,
    ADD COLUMN retry_seconds integer NOT NULL DEFAULT 0;
ALTER TABLE reports ADD COLUMN next_attempt timestamptz,
    ADD COLUMN retry_seconds integer NOT NULL DEFAULT 0;

UPDATE payloads SET next_attempt = now()
    WHERE object_key IS NOT NULL AND body IS NOT NULL;
UPDATE reports SET next_attempt = received WHERE submission IS NOT NULL;
ALTER TABLE reports ALTER COLUMN next_attempt SET DEFAULT now();
ALTER TABLE reports ADD CHECK ((next_attempt IS NOT NULL) = (submission IS NOT NULL));
ALTER TABLE payloads ADD CHECK ((next_attempt IS NOT NULL) =
    (object_key IS NOT NULL AND body IS NOT NULL));

DROP INDEX pending_uploads;
DROP INDEX pending_cases;
CREATE INDEX pending_uploads ON payloads (next_attempt, id) WHERE next_attempt IS NOT NULL;
CREATE INDEX pending_cases ON reports (next_attempt, id) WHERE next_attempt IS NOT NULL;

-- Grant monitoring roles access to the totals alone. Reading these numbers
-- needs neither bucket credentials nor access to messages or case details.
CREATE VIEW delivery_outbox_health AS
SELECT 'payloads' AS queue, count(*) AS pending,
       count(*) FILTER (WHERE retry_seconds > 0) AS retrying,
       count(*) FILTER (WHERE next_attempt <= statement_timestamp()) AS ready,
       greatest(statement_timestamp() - min(next_attempt), interval '0') AS oldest_overdue
FROM payloads WHERE next_attempt IS NOT NULL
UNION ALL
SELECT 'reports', count(*),
       count(*) FILTER (WHERE retry_seconds > 0),
       count(*) FILTER (WHERE next_attempt <= statement_timestamp()),
       greatest(statement_timestamp() - min(next_attempt), interval '0')
FROM reports WHERE next_attempt IS NOT NULL;
REVOKE ALL ON delivery_outbox_health FROM PUBLIC;
