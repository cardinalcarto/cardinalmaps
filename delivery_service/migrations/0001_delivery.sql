-- Opaque IDs and routing data only. Large inserts are durably staged in
-- the same transaction as their references. A worker moves them to S3.
CREATE TABLE payloads (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    body bytea,
    object_key text UNIQUE,
    size_bytes integer NOT NULL CHECK (size_bytes > 0),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    CHECK (body IS NOT NULL OR object_key IS NOT NULL),
    CHECK (octet_length(body) = size_bytes)
);
CREATE INDEX pending_uploads ON payloads (id)
    WHERE object_key IS NOT NULL AND body IS NOT NULL;

CREATE TABLE nonces (
    digest bytea PRIMARY KEY,
    expires timestamptz NOT NULL
);
CREATE INDEX nonce_expiry ON nonces (expires);

-- Lock this row while assigning a sequence number or making a decision
-- about membership. Different maps can advance independently.
CREATE TABLE maps (
    id text PRIMARY KEY,
    head bigint NOT NULL DEFAULT 0 CHECK (head >= 0)
);
CREATE TABLE members (
    map text NOT NULL REFERENCES maps (id),
    installation text NOT NULL,
    role text NOT NULL CHECK (role IN ('admin', 'viewer')),
    admitted bigint NOT NULL CHECK (admitted >= 0),
    removed boolean NOT NULL DEFAULT false,
    leaving boolean NOT NULL DEFAULT false,
    PRIMARY KEY (map, installation)
);

-- One namespace for creation, admission requests and ordered events. Keep
-- the submitting identity for reports, even after a member has left.
CREATE TABLE operations (
    op text PRIMARY KEY,
    map text NOT NULL REFERENCES maps (id),
    sender text NOT NULL,
    action text NOT NULL CHECK (action IN ('create', 'join', 'append')),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    seq bigint,
    CHECK ((action = 'create' AND seq = 0) OR
           (action = 'append' AND seq > 0) OR
           (action = 'join' AND seq IS NULL)),
    CHECK ((seq IS NULL) = (action = 'join')),
    UNIQUE (map, seq)
);
CREATE TABLE events (
    map text NOT NULL,
    seq bigint NOT NULL CHECK (seq > 0),
    fields jsonb NOT NULL,
    body bigint NOT NULL REFERENCES payloads (id),
    welcome bigint REFERENCES payloads (id),
    snapshot bigint REFERENCES payloads (id),
    PRIMARY KEY (map, seq),
    FOREIGN KEY (map, seq) REFERENCES operations (map, seq),
    CHECK ((welcome IS NOT NULL) = (fields->>'kind' = 'admit')),
    CHECK ((snapshot IS NOT NULL) = (fields->>'kind' = 'admit'))
);

CREATE TABLE invites (
    map text NOT NULL REFERENCES maps (id),
    invite text NOT NULL,
    mode text NOT NULL CHECK (mode IN ('request', 'admin', 'viewer')),
    verifier bytea NOT NULL CHECK (octet_length(verifier) = 1952),
    revoked boolean NOT NULL DEFAULT false,
    PRIMARY KEY (map, invite)
);
CREATE TABLE requests (
    request text PRIMARY KEY REFERENCES operations (op),
    map text NOT NULL,
    invite text NOT NULL,
    applicant text NOT NULL,
    package bigint NOT NULL REFERENCES payloads (id),
    proof bytea NOT NULL CHECK (octet_length(proof) = 3309),
    state text NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'admitted', 'declined', 'revoked')),
    admitted bigint,
    FOREIGN KEY (map, invite) REFERENCES invites (map, invite),
    FOREIGN KEY (map, admitted) REFERENCES events (map, seq) DEFERRABLE INITIALLY DEFERRED,
    CHECK ((admitted IS NOT NULL) = (state = 'admitted'))
);
CREATE UNIQUE INDEX one_pending_join_per_installation ON requests (map, applicant)
    WHERE state = 'pending';

-- Clear the case payload once it reaches the private moderation queue.
-- A digest remains briefly to deduplicate retries of an accepted report.
CREATE TABLE reports (
    id text PRIMARY KEY,
    dedup bytea NOT NULL UNIQUE,
    submission jsonb,
    received timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX pending_cases ON reports (received) WHERE submission IS NOT NULL;
