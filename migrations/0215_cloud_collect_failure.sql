-- 0215_cloud_collect_failure - whether an organization's devices are being answered for (ADR-299).
--
-- reversible: one nullable column is added to `cloud_orgs`. Nothing is dropped and nothing is
-- narrowed. A core from before it names its columns and never reads this one.
-- No `schema_compat` floor, for the reason 0108 records.
--
-- WHAT IT HOLDS
-- `{"reason": "auth", "since_unix_ms": 1790000000000, "failures": 4}` while the reads that say which
-- devices are up are failing, and NULL while they are answered. `reason` is the vocabulary
-- `last_sync_error` uses.
--
-- WHY IT IS ON THE ROW
-- For the reason 0127 gives for Meraki's: the leader knows it from the reports it has heard, any core
-- may be asked for the organization's page, and a restarted leader knows nothing until the next
-- round. It is cleared by an answer or by the configuration, never by silence.

ALTER TABLE cloud_orgs
    ADD COLUMN IF NOT EXISTS collect_failure JSONB;
