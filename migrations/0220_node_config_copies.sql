-- 0220_node_config_copies - the newest backed-up configuration of each node, secrets blanked, for the
-- search across every device (ADR-301).
--
-- reversible: additive only - one new table. An older core does not name it. No `schema_compat` floor,
-- for the reason 0108 records.
--
-- The versions themselves stay in oxidized's Git repository; reading them one by one took 20 seconds
-- for 5,000 nodes, so the search reads this instead.
--
-- * `body` is blanked before it is stored, so a search can never find a secret by trying words.
-- * `rules` is the revision of the blanking rules it was written with. A row of another revision is
--   not searched, and is written again.
-- * Observed state, rebuilt from oxidized at any time: the configuration bundle does not carry it.

CREATE TABLE IF NOT EXISTS node_config_copies (
    node_id     UUID PRIMARY KEY REFERENCES nodes (id) ON DELETE CASCADE,
    version_oid TEXT NOT NULL,
    rules       INTEGER NOT NULL,
    body        TEXT NOT NULL,
    copied_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
