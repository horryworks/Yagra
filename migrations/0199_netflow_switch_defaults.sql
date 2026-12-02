-- 0199_netflow_switch_defaults - repairs what 0198 did to a fresh install (ADR-278 Inc.2).
--
-- 0198 marked a fresh install by inserting the app_settings row itself. The start-up seeder writes
-- a new deployment's defaults (the poll interval, the flow retention taken from the environment)
-- only into a row it creates, so with the row already there it wrote nothing, and a fresh install
-- would have kept the column defaults instead of what its environment asked for.
--
-- The fresh-install values become the column defaults instead: the row the seeder creates starts
-- with NetFlow off and one close pending. An existing deployment's row keeps what 0198 gave it
-- (on, nothing pending). The row 0198 inserted is removed from a database with no account in it -
-- the same test 0198 used for "fresh" - so the seeder creates it again, properly, on this start.
--
-- Declares a floor because an older core does not embed this migration and refuses to start once it
-- has been applied.

ALTER TABLE app_settings
    ALTER COLUMN netflow_enabled SET DEFAULT FALSE,
    ALTER COLUMN netflow_close_pending SET DEFAULT TRUE;

DELETE FROM app_settings WHERE NOT EXISTS (SELECT 1 FROM users);

INSERT INTO schema_compat (migration_version, min_core, reason)
VALUES (
    199,
    '0.3.95',
    'app_settings.netflow_enabled starts off on a fresh install (ADR-278 Inc.2). A core older than '
    '0.3.95 does not embed this migration and refuses to start against a database that has applied it.'
);
