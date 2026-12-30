-- 0216_support_issue_url - where a request its sender published themselves can be read (ADR-300).
--
-- reversible: additive only - one nullable column. An older core does not name it and shows the
-- request without the link. No `schema_compat` floor, for the reason 0108 records.
--
-- The developers' server knows the address only of what the developers published, so core keeps the
-- address of an issue that was posted with the sender's own GitHub account.

ALTER TABLE support_requests ADD COLUMN IF NOT EXISTS issue_url TEXT;
