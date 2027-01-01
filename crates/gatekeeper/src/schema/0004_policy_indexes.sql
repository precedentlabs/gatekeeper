-- v0.3.5 added these indexes to `base.sql` at version 3; IF NOT EXISTS handles both 0.3.0 and 0.3.5.
CREATE INDEX IF NOT EXISTS policy_block_policy ON policy_block (policy_id);
CREATE INDEX IF NOT EXISTS policy_edge_policy ON policy_edge (policy_id);
CREATE INDEX IF NOT EXISTS policy_edge_to ON policy_edge (to_block);
