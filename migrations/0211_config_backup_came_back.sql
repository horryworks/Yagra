-- 0211_config_backup_came_back - a device that stopped answering is tried again once monitoring sees
-- it back (ADR-242 decision 12).
--
-- reversible: additive only - one column with a constant default and one nullable column, nothing
-- narrowed and nothing rewritten. No `schema_compat` floor, for the reason 0108 records.
--
-- `seen_down` says monitoring saw the node gone (unreachable, or in a maintenance window) while its
-- login was still being looked for; `came_back_at` is when it next saw it there. Stored rather than
-- kept in memory so that a device that returns while core is down is still noticed. An older core
-- names neither.
ALTER TABLE node_config_backup
    ADD COLUMN seen_down BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN came_back_at TIMESTAMPTZ;
