-- Times are unix milliseconds, prices micro-USD per 1M tokens (NULL = not priced), money nano-USD.
-- AUTOINCREMENT where `usage`, a sealed API key or the export cursor refers to an id without a
-- foreign key, or an open editor holds it: a new row must never be taken for a deleted one.
-- `audit_event` does without: its ids go on from the anchor.

CREATE TABLE user (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    username     TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    enabled      INTEGER NOT NULL,
    created_at   INTEGER NOT NULL
) STRICT;

CREATE TABLE user_key (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES user (id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    public_key   TEXT NOT NULL,
    fingerprint  TEXT NOT NULL UNIQUE,
    is_admin     INTEGER NOT NULL,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER
) STRICT;

CREATE TABLE invite (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES user (id) ON DELETE CASCADE,
    code_hash  BLOB NOT NULL UNIQUE,
    is_admin   INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER
) STRICT;

CREATE TABLE grp (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE grp_member (
    group_id INTEGER NOT NULL REFERENCES grp (id) ON DELETE CASCADE,
    user_id  INTEGER NOT NULL REFERENCES user (id) ON DELETE CASCADE,
    PRIMARY KEY (group_id, user_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE provider (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE endpoint (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    provider_id INTEGER NOT NULL REFERENCES provider (id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL,
    base_url    TEXT NOT NULL,
    api_key_enc TEXT,
    auth_style  TEXT NOT NULL,
    apis        TEXT NOT NULL, -- JSON array
    priority    INTEGER NOT NULL,
    weight      INTEGER NOT NULL,
    max_running INTEGER, -- NULL = unlimited
    enabled     INTEGER NOT NULL,
    UNIQUE (provider_id, name)
) STRICT;

CREATE TABLE discovered_model (
    endpoint_id   INTEGER NOT NULL REFERENCES endpoint (id) ON DELETE CASCADE,
    upstream_name TEXT NOT NULL,
    last_seen     INTEGER NOT NULL,
    PRIMARY KEY (endpoint_id, upstream_name)
) STRICT, WITHOUT ROWID;

CREATE TABLE model (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    provider_id  INTEGER NOT NULL REFERENCES provider (id) ON DELETE CASCADE,
    public_name  TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    description  TEXT NOT NULL,
    published    INTEGER NOT NULL
) STRICT;

CREATE TABLE model_endpoint (
    model_id          INTEGER NOT NULL REFERENCES model (id) ON DELETE CASCADE,
    endpoint_id       INTEGER NOT NULL REFERENCES endpoint (id) ON DELETE CASCADE,
    upstream_name     TEXT NOT NULL,
    price_in          INTEGER,
    price_cache_read  INTEGER,
    price_cache_write INTEGER,
    price_out         INTEGER,
    PRIMARY KEY (model_id, endpoint_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE policy (
    id       TEXT NOT NULL PRIMARY KEY,
    name     TEXT NOT NULL UNIQUE,
    timezone TEXT NOT NULL,
    enabled  INTEGER NOT NULL,
    sort     INTEGER NOT NULL,
    version  INTEGER NOT NULL
) STRICT;

CREATE TABLE policy_block (
    id          TEXT NOT NULL PRIMARY KEY,
    policy_id   TEXT NOT NULL REFERENCES policy (id) ON DELETE CASCADE,
    kind        TEXT NOT NULL,
    user_id     INTEGER REFERENCES user (id) ON DELETE CASCADE,
    group_id    INTEGER REFERENCES grp (id) ON DELETE CASCADE,
    provider_id INTEGER REFERENCES provider (id) ON DELETE CASCADE,
    model_id    INTEGER REFERENCES model (id) ON DELETE CASCADE,
    settings    TEXT NOT NULL, -- JSON object
    x           REAL NOT NULL,
    y           REAL NOT NULL
) STRICT;

CREATE TABLE policy_edge (
    policy_id  TEXT NOT NULL REFERENCES policy (id) ON DELETE CASCADE,
    from_block TEXT NOT NULL REFERENCES policy_block (id) ON DELETE CASCADE,
    to_block   TEXT NOT NULL REFERENCES policy_block (id) ON DELETE CASCADE,
    PRIMARY KEY (from_block, to_block)
) STRICT, WITHOUT ROWID;

-- No foreign keys: usage outlives the users, models and endpoints it names.
CREATE TABLE usage (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    ts              INTEGER NOT NULL,
    user_id         INTEGER NOT NULL,
    username        TEXT NOT NULL,
    key_id          INTEGER NOT NULL,
    model_id        INTEGER NOT NULL,
    model_name      TEXT NOT NULL,
    provider_name   TEXT NOT NULL,
    endpoint_id     INTEGER, -- NULL when no endpoint was reached
    endpoint_name   TEXT,
    api             TEXT NOT NULL,
    status          INTEGER NOT NULL,
    error_code      TEXT,
    duration_ms     INTEGER NOT NULL,
    ttfb_ms         INTEGER,
    queued_ms       INTEGER NOT NULL,
    tok_in          INTEGER NOT NULL,
    tok_cache_read  INTEGER NOT NULL,
    tok_cache_write INTEGER NOT NULL,
    tok_out         INTEGER NOT NULL,
    cost_nusd       INTEGER NOT NULL,
    estimated       INTEGER NOT NULL,
    conn_id         INTEGER NOT NULL,
    ip              TEXT NOT NULL,
    user_agent      TEXT,
    bytes_in        INTEGER NOT NULL,
    bytes_out       INTEGER NOT NULL
) STRICT;

CREATE INDEX usage_ts ON usage (ts);
CREATE INDEX usage_user_ts ON usage (user_id, ts);

-- Rows are added and removed only by `audit/chain.rs`, never updated: each hash covers the entry
-- before it.
CREATE TABLE audit_event (
    id              INTEGER PRIMARY KEY,
    ts              INTEGER NOT NULL,
    severity        TEXT NOT NULL,
    kind            TEXT NOT NULL,
    user_id         INTEGER,
    username        TEXT,
    key_fingerprint TEXT,
    conn_id         INTEGER,
    ip              TEXT,
    target          TEXT,
    detail          TEXT NOT NULL, -- JSON object
    count           INTEGER NOT NULL,
    hash            TEXT NOT NULL
) STRICT;

CREATE INDEX audit_event_ts ON audit_event (ts);
CREATE INDEX audit_event_kind_key_ts ON audit_event (kind, key_fingerprint, ts);

-- Always one row: the last entry that retention removed, where the chain now starts.
CREATE TABLE audit_anchor (
    id   INTEGER NOT NULL,
    hash TEXT NOT NULL
) STRICT;

INSERT INTO audit_anchor (id, hash) VALUES (0, '');

CREATE TABLE export_cursor (
    stream  TEXT NOT NULL PRIMARY KEY,
    last_id INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE setting (
    key   TEXT NOT NULL PRIMARY KEY,
    value TEXT NOT NULL -- JSON
) STRICT, WITHOUT ROWID;
