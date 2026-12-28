-- All CTEs see the same pre-deletion snapshot. Collect every reference,
-- including a pending applicant's KeyPackage and previous admissions.
WITH retired AS (
    SELECT unnest(ARRAY[body, welcome, snapshot]) AS id FROM events WHERE map = $1
    UNION ALL
    SELECT package FROM requests WHERE map = $1
), revoke_links AS (
    UPDATE invites SET revoked = true, verifier = NULL WHERE map = $1
), clear_requests AS (
    UPDATE requests
    SET state = CASE WHEN state = 'pending' THEN 'revoked' ELSE state END,
        package = NULL, proof = NULL
    WHERE map = $1
), clear_events AS (
    -- Removal sequence numbers and targets bound a former member's reports.
    UPDATE events
    SET fields = CASE WHEN fields->>'kind' = 'remove' THEN fields ELSE '{}'::jsonb END,
        body = NULL, welcome = NULL, snapshot = NULL
    WHERE map = $1
), erase_inline AS (
    DELETE FROM payloads p USING retired r
    WHERE p.id = r.id AND p.object_key IS NULL
)
-- Queue even an object whose PUT might have succeeded without a response.
-- Locking the payload row serializes this with the upload worker.
UPDATE payloads p
SET deleting = true, body = NULL, next_attempt = now(), retry_seconds = 0
FROM retired r
WHERE p.id = r.id AND p.object_key IS NOT NULL;
