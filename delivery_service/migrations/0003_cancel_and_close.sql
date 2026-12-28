ALTER TABLE requests DROP CONSTRAINT requests_state_check,
    ADD CONSTRAINT requests_state_check CHECK
        (state IN ('pending', 'admitted', 'declined', 'revoked', 'cancelled'));

-- Closing uses an idempotent operation ID but has no MLS message or next
-- sequence. Preserve both the last delivered head and the operation log.
ALTER TABLE operations DROP CONSTRAINT operations_action_check,
    DROP CONSTRAINT operations_check,
    DROP CONSTRAINT operations_check1,
    ADD CONSTRAINT operation_sequence CHECK (
        CASE action
            WHEN 'create' THEN seq IS NOT DISTINCT FROM 0
            WHEN 'append' THEN seq IS NOT NULL AND seq > 0
            WHEN 'join' THEN seq IS NULL
            WHEN 'close' THEN seq IS NULL
            ELSE false
        END
    );
CREATE UNIQUE INDEX one_close_per_map ON operations (map) WHERE action = 'close';
ALTER TABLE maps ADD COLUMN closed boolean NOT NULL DEFAULT false;
