-- Per-user provider tokens.

ALTER TABLE provider ADD COLUMN per_user_token INTEGER NOT NULL DEFAULT 0;
-- 'delete' or 'keep': what a new host of the provider does to its user tokens. NULL until the
-- switch is first turned on; it never changes after that.
ALTER TABLE provider ADD COLUMN tokens_on_new_host TEXT;

-- AUTOINCREMENT: a token is replaced by deleting its row and inserting a new one, so the id names
-- the token's value in caches. A reused id would let one user's cached answers stand for another.
CREATE TABLE user_token (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES user (id) ON DELETE CASCADE,
    provider_id INTEGER NOT NULL REFERENCES provider (id) ON DELETE CASCADE,
    token_enc   TEXT NOT NULL,
    set_at      INTEGER NOT NULL,
    UNIQUE (user_id, provider_id)
) STRICT;
