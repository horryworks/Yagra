-- 0198_netflow_switch - whether this deployment receives NetFlow / IPFIX, as the operator last set
-- it in Settings > Monitoring defaults (ADR-278 Inc.2).
--
-- The composition keeps NetFlow open by default, so every existing deployment carries on receiving
-- it: the column defaults to TRUE. A database with no account in it has just been created by this
-- very start-up, so it is a fresh install, which is meant to begin closed: it gets FALSE and a
-- pending close, which core hands to the updater once the updater says it knows the command.
--
-- Declares a floor because an older core does not embed this migration and refuses to start once it
-- has been applied.

ALTER TABLE app_settings
    ADD COLUMN netflow_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN netflow_close_pending BOOLEAN NOT NULL DEFAULT FALSE;

INSERT INTO app_settings (id, netflow_enabled, netflow_close_pending, updated_at)
SELECT TRUE, FALSE, TRUE, now()
WHERE NOT EXISTS (SELECT 1 FROM users)
ON CONFLICT (id) DO UPDATE SET netflow_enabled = FALSE, netflow_close_pending = TRUE;

INSERT INTO schema_compat (migration_version, min_core, reason)
VALUES (
    198,
    '0.3.95',
    'app_settings.netflow_enabled holds the NetFlow switch (ADR-278 Inc.2). A core older than 0.3.95 '
    'does not embed this migration and refuses to start against a database that has applied it.'
);
