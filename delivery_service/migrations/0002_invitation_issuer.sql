-- Recover the issuer of any links already present in the ordered log.
ALTER TABLE invites ADD COLUMN issuer text;
UPDATE invites i SET issuer = o.sender
FROM events e JOIN operations o USING (map, seq)
WHERE e.map = i.map AND e.fields->>'kind' = 'invite'
  AND e.fields->>'invite' = i.invite;
ALTER TABLE invites ALTER COLUMN issuer SET NOT NULL;
ALTER TABLE invites ADD FOREIGN KEY (map, issuer) REFERENCES members (map, installation);
CREATE INDEX active_links_by_issuer ON invites (map, issuer) WHERE NOT revoked;

UPDATE invites i SET revoked = true
FROM members m WHERE m.map = i.map AND m.installation = i.issuer
  AND (m.removed OR m.leaving OR m.role <> 'admin');
UPDATE requests r SET state = 'revoked'
FROM invites i WHERE i.map = r.map AND i.invite = r.invite
  AND i.revoked AND r.state = 'pending';
