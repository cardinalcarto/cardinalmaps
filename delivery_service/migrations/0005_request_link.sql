-- Old invitation secrets were per issuer. No editor can recover another
-- editor's link from those grants. Retire them together when switching to
-- one group-wide request link. Keep memberships and admitted Welcomes.
UPDATE invites SET revoked = true WHERE NOT revoked;
UPDATE requests SET state = 'revoked' WHERE state = 'pending';

ALTER TABLE invites ADD CONSTRAINT request_links_only
    CHECK (revoked OR mode = 'request');
CREATE UNIQUE INDEX one_active_link_per_map ON invites (map) WHERE NOT revoked;
