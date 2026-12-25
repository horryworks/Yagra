-- 0205_config_auto_save_test - a node switched on for automatic save is fetched and saved once to
-- show that the save works, rather than on the day something is first left unsaved (ADR-222 Inc.13
-- decision 30).
--
-- reversible: additive only - two nullable columns, nothing narrowed and nothing rewritten. An older
-- core never names them; rolling the binary back only leaves the waiting tests unrun. No
-- `schema_compat` floor, for the reason 0108 records.
--
-- `auto_save_test_at` is when the test was asked for, NULL when none is waiting. NULL for every node
-- already on: an upgrade must not write to a device nobody pressed a button for.
-- `auto_save_test_sent_at` is when Yagra asked for the fetch in front of it, which is what lets a
-- fetch that never reached the save be given up instead of asked for again for ever.
ALTER TABLE node_config_backup
    ADD COLUMN auto_save_test_at      TIMESTAMPTZ,
    ADD COLUMN auto_save_test_sent_at TIMESTAMPTZ;
