-- 0196_unreachable_severity - a node that does not answer raises an alert of its own severity,
-- `unreachable`, ranked above `critical` (ADR-277).
--
-- No column and no constraint changes: every place that stores an alert's severity holds it as
-- TEXT without a CHECK (alert_history, notification_deliveries, routing_rules, and the alert JSON
-- in held_notifications). event_rules.severity keeps its CHECK from 0042, because an event rule
-- cannot carry `unreachable` - only the liveness check can say a node does not answer.
--
-- Declares a floor all the same, because what a newer core writes from now on is a value an older
-- core cannot read, and each way it misreads it is worse than refusing:
--   * alert_history: an `unreachable` row reads as `info`, so an alert open across a rollback is
--     restored as `info` and its resolve sends a dedup key ending `:info` - the PagerDuty/JSM
--     incident opened under `:unreachable` never closes.
--   * routing_rules: an `unreachable` rule reads as "any severity", so a rule meant for node-down
--     alone takes, or holds, every alert.
--   * held_notifications: a held node-down page fails to decode and the release loop deletes it.
-- The floor stops the upgrade page from offering a rollback to such a core. It cannot stop a mixed
-- active/passive pair during a rolling upgrade (YAGRA_ENABLE_HA, off by default).

INSERT INTO schema_compat (migration_version, min_core, reason)
VALUES (
    196,
    '0.3.94',
    'Alerts may carry the severity `unreachable` (ADR-277). A core older than 0.3.94 reads it as '
    'info in alert history, as "any severity" on a routing rule, and drops a held notification '
    'carrying it.'
);
