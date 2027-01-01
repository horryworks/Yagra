-- 0219_rca_report_scope - what the caller an RCA report was written for could see (ADR-172).
--
-- reversible: additive only - one nullable column. An older core does not name it and writes rows
-- without it. No `schema_compat` floor, for the reason 0108 records.
--
-- A report is served again for 15 minutes to whoever asks about the same alert. It is written from
-- what its caller may see, so a caller limited to some folders must not get one written for the whole
-- fleet. NULL = written before this; it is served to nobody.

ALTER TABLE rca_reports ADD COLUMN IF NOT EXISTS scope_key TEXT;
