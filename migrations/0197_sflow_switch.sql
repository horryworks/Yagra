-- 0197_sflow_switch - whether this deployment receives sFlow, as the operator last set it in
-- Settings > Monitoring defaults (ADR-278).
--
-- The switch itself acts through the updater sidecar, which rewrites YAGRA_SFLOW_BIND and
-- YAGRA_SFLOW_PUBLISH in the host's .env and recreates the poller. Core cannot see either variable,
-- so this column is what the screen shows as the switch's position. Every existing deployment starts
-- at false, which is also what the composition now does by default: the sFlow port is published on
-- loopback only until the switch is turned on.
--
-- Declares a floor because an older core does not embed this migration and refuses to start once it
-- has been applied.

ALTER TABLE app_settings ADD COLUMN sflow_enabled BOOLEAN NOT NULL DEFAULT FALSE;

INSERT INTO schema_compat (migration_version, min_core, reason)
VALUES (
    197,
    '0.3.95',
    'app_settings.sflow_enabled holds the sFlow switch (ADR-278). A core older than 0.3.95 does not '
    'embed this migration and refuses to start against a database that has applied it.'
);
