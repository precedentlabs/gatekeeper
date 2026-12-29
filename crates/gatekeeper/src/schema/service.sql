-- What the service's database has besides `base.sql`.

-- A deleted row stays, its contact fields emptied.
CREATE TABLE tenant (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    slug            TEXT NOT NULL,
    name            TEXT NOT NULL,
    company         TEXT NOT NULL,
    contact         TEXT NOT NULL,
    email           TEXT NOT NULL,
    note            TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    suspended       INTEGER NOT NULL,
    ends_at         INTEGER,
    deleted_at      INTEGER,
    max_users       INTEGER,
    max_connections INTEGER,
    max_providers   INTEGER,
    public_only     INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX tenant_slug ON tenant (slug) WHERE deleted_at IS NULL;

CREATE TABLE assignment (
    tenant_id    INTEGER NOT NULL REFERENCES tenant (id),
    provider_id  INTEGER NOT NULL REFERENCES provider (id) ON DELETE CASCADE,
    all_models   INTEGER NOT NULL,
    rpm          INTEGER, -- NULL = unlimited, as are the four below
    concurrency  INTEGER,
    budget       INTEGER,
    tokens_in    INTEGER,
    tokens_out   INTEGER,
    class        TEXT NOT NULL,
    warn_percent INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, provider_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE assignment_model (
    tenant_id   INTEGER NOT NULL,
    provider_id INTEGER NOT NULL,
    model_id    INTEGER NOT NULL REFERENCES model (id) ON DELETE CASCADE,
    PRIMARY KEY (tenant_id, model_id),
    FOREIGN KEY (tenant_id, provider_id) REFERENCES assignment ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- `day` in the server's timezone.
CREATE TABLE ledger (
    tenant_id       INTEGER NOT NULL,
    day             TEXT NOT NULL,
    provider_id     INTEGER NOT NULL,
    model_id        INTEGER NOT NULL,
    provider_name   TEXT NOT NULL,
    model_name      TEXT NOT NULL,
    requests        INTEGER NOT NULL,
    estimated       INTEGER NOT NULL,
    tok_in          INTEGER NOT NULL,
    tok_cache_read  INTEGER NOT NULL,
    tok_cache_write INTEGER NOT NULL,
    tok_out         INTEGER NOT NULL,
    cost_nusd       INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, day, provider_id, model_id)
) STRICT, WITHOUT ROWID;
