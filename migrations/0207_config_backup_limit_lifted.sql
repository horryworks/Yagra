-- 0207_config_backup_limit_lifted - a person can send a node that waits for the shared login limit on
-- at once (ADR-240 decision 18).
--
-- reversible: additive only - one nullable column, nothing narrowed and nothing rewritten. An older
-- core never names it; rolling the binary back only puts the node back under the limit. No
-- `schema_compat` floor, for the reason 0108 records.
--
-- `limit_lifted_at` is when "Try now" was pressed. The node's next login is tried without waiting,
-- and until its search ends the fleet-wide cap on one login does not hold it; the device's own
-- limits still do. Cleared when a login works, when every login has failed, and when the search is
-- started again or the backup switched off.
ALTER TABLE node_config_backup
    ADD COLUMN limit_lifted_at TIMESTAMPTZ;
