-- 0200_report_schedule_weekdays_and_delivery - a weekly report schedule on several weekdays, and a
-- scheduled report sent to notification channels (ADR-279).
--
-- reversible: additive only - nullable or defaulted columns. An older core names its columns in
-- both its INSERT and its SELECT, so it writes schedules that leave these at their defaults and
-- reads past them. No `schema_compat` floor, for the reason 0108 records: every release from 0.2.2
-- on tolerates a database carrying migrations it does not embed. Known cost: an older core fires a
-- weekly schedule only on `day_of_week`, which the newer core keeps set to the first day of the set.
--
-- WHY
-- A schedule could only fire on one weekday, so "every weekday morning" took five schedules, and a
-- scheduled report was only kept, never sent: nobody saw it unless they opened Reports.
--
-- * `report_schedules.days_of_week` is the set of weekdays (0=Sun .. 6=Sat) a weekly schedule fires
--   on. NULL on every older row; such a row fires on `day_of_week` alone, as before. A set that no
--   longer contains `day_of_week` was left behind by an older core's edit and is ignored.
-- * `report_schedules.channel_ids` are the notification channels a scheduled run is sent to. No
--   foreign key, as for `notification_deliveries.channel_id`: a deleted channel is skipped.
-- * `report_schedules.message_language` is the language the message is written in (`en` / `ja`).
-- * `report_runs.schedule_id` is the schedule that started a run, NULL for every other run.
-- * `report_runs.delivery_state` is `sent` / `partial` / `failed`, NULL when nothing was sent.
--   `delivery_error` says why, without the channel's URL or address.

ALTER TABLE report_schedules
    ADD COLUMN IF NOT EXISTS days_of_week SMALLINT[] NULL,
    ADD COLUMN IF NOT EXISTS channel_ids UUID[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS message_language TEXT NOT NULL DEFAULT 'en';

ALTER TABLE report_runs
    ADD COLUMN IF NOT EXISTS schedule_id UUID NULL,
    ADD COLUMN IF NOT EXISTS delivery_state TEXT NULL,
    ADD COLUMN IF NOT EXISTS delivery_error TEXT NULL;
