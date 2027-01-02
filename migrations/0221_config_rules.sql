-- 0221_config_rules - saved checks over every node's backed-up configuration (ADR-301 stage 2): a
-- line that must be there, or must not be.
--
-- reversible: additive only - three new tables. An older core does not name them. No `schema_compat`
-- floor, for the reason 0108 records.
--
-- * A rule reads one line. `from_line_start` compares from the line's first word and up to the end of
--   a word; otherwise the words may stand anywhere in the line.
-- * `models` (oxidized's names) and `group_id` narrow the nodes it checks; empty and NULL are every
--   node. `ON DELETE CASCADE`, never `SET NULL`: a rule whose folder is deleted must not widen to the
--   whole fleet.
-- * `severity` NULL lists the violations and raises nothing.

CREATE TABLE IF NOT EXISTS config_rules (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name            TEXT NOT NULL,
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    line            TEXT NOT NULL,
    must_exist      BOOLEAN NOT NULL,
    from_line_start BOOLEAN NOT NULL DEFAULT TRUE,
    models          TEXT[] NOT NULL DEFAULT '{}',
    group_id        UUID REFERENCES node_groups (id) ON DELETE CASCADE,
    severity        TEXT CHECK (severity IN ('warning', 'critical')),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS config_rules_group_idx ON config_rules (group_id);

-- What the newest check of a node said. `passed` NULL: it could not be told, because the line goes on
-- behind a blanked secret. No row: not checked. Observed state, so the configuration bundle carries
-- the rules and not these. The matching lines are not stored: they are read from the blanked copy, so
-- a line blanked later does not survive here.
CREATE TABLE IF NOT EXISTS config_rule_results (
    rule_id UUID NOT NULL REFERENCES config_rules (id) ON DELETE CASCADE,
    node_id UUID NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    passed  BOOLEAN,
    PRIMARY KEY (rule_id, node_id)
);

CREATE INDEX IF NOT EXISTS config_rule_results_node_idx ON config_rule_results (node_id);

-- What a node was last checked with: its configuration version, the blanking rules and the config
-- rules that reached it, as one id. A node whose id still matches is not read again.
CREATE TABLE IF NOT EXISTS config_rule_checks (
    node_id      UUID PRIMARY KEY REFERENCES nodes (id) ON DELETE CASCADE,
    checked_with UUID NOT NULL,
    checked_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
