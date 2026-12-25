-- 0206_config_fetch_asked - fetches of a node's configuration that a person asked for wait their
-- turn, so many can be asked for at once and "Poll now" can ask for one (ADR-222 Inc.14
-- decision 41).
--
-- reversible: additive only - one nullable column, nothing narrowed and nothing rewritten. An older
-- core never names it; rolling the binary back only leaves the waiting fetches unasked. No
-- `schema_compat` floor, for the reason 0108 records.
--
-- `fetch_asked_at` is when the fetch was asked for, NULL when none is waiting. It is cleared when the
-- fetch is handed to oxidized, not when it ends: from then on `requested_at` says it is out.
ALTER TABLE node_config_backup
    ADD COLUMN fetch_asked_at TIMESTAMPTZ;
