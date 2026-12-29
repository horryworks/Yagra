-- 0212_notification_retries - alert notifications that did not arrive and are owed again (ADR-295).
--
-- reversible: additive only - a new table and one nullable column with two partial indexes. An
-- older core names neither: it sends nothing again, shows a `retrying` row as an unknown result,
-- and loses no data. No `schema_compat` floor, for the reason 0108 records.
--
-- WHY
-- A notification was tried three times within about two seconds and then given up. A receiving
-- service that was down for a few minutes lost every page sent to it, and a lost resolve left its
-- incident open. What may still arrive now waits here, where a restart does not lose it.
--
-- * One row per target and alert (`subject`, `check_id`, `severity` - the identity PagerDuty and
--   JSM correlate on). A newer notification for the same alert replaces the waiting one, and takes
--   a new `id`, so the older one cannot be sent after it.
-- * `target` is the channel's id, or `default:webhook` / `default:email` for the environment
--   default route. `channel_id` repeats it for the foreign key: deleting a channel forgets what it
--   was owed.
-- * `alert` is the alert as it was. A waiting fire is sent as the alert is at that moment; this is
--   what is sent when the engine that sends it has not learned of the alert yet.
-- * `notification_deliveries.retry_id` ties a delivery-log row to the row here, so one delivery
--   stays one log row however often it is sent again. It is kept after the row here is gone.

CREATE TABLE IF NOT EXISTS notification_retries (
    id              UUID PRIMARY KEY,
    target          TEXT NOT NULL,
    channel_id      UUID NULL REFERENCES notification_channels (id) ON DELETE CASCADE,
    event           TEXT NOT NULL,
    subject         TEXT NOT NULL,
    check_id        UUID NOT NULL,
    severity        TEXT NOT NULL,
    alert           JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL,
    last_attempt_at TIMESTAMPTZ NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 1
);

CREATE UNIQUE INDEX IF NOT EXISTS notification_retries_target_alert_idx
    ON notification_retries (target, subject, check_id, severity);

-- A resolve withdraws the fires waiting for its alert, whatever their target and severity.
CREATE INDEX IF NOT EXISTS notification_retries_alert_idx
    ON notification_retries (subject, check_id);

-- Deleting a channel forgets what it was owed.
CREATE INDEX IF NOT EXISTS notification_retries_channel_idx
    ON notification_retries (channel_id)
    WHERE channel_id IS NOT NULL;

ALTER TABLE notification_deliveries
    ADD COLUMN IF NOT EXISTS retry_id UUID NULL;

-- The log row a retry updates.
CREATE INDEX IF NOT EXISTS notification_deliveries_retry_idx
    ON notification_deliveries (retry_id)
    WHERE retry_id IS NOT NULL;

-- The rows still waiting, which the retry loop reads every round.
CREATE INDEX IF NOT EXISTS notification_deliveries_retrying_idx
    ON notification_deliveries (retry_id)
    WHERE result = 'retrying';
