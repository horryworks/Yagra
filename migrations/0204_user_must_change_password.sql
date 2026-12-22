-- 0204_user_must_change_password - a local account made by somebody else has to change its password
-- before its first sign-in succeeds (ADR-288).
--
-- reversible: additive only - one column with a constant default, nothing narrowed and nothing
-- rewritten. An older core never reads it, so rolling the binary back only stops asking for the
-- change; rolling forward again finds the marks where they were. No `schema_compat` floor, for the
-- reason 0108 records: every release from 0.2.2 on tolerates a database carrying migrations it does
-- not embed.
--
-- FALSE FOR EVERY ACCOUNT THAT ALREADY EXISTS, on purpose: they are in use, and an upgrade must not
-- lock a script or a person out. The writers in `yagra-auth` set it on the accounts they create.
ALTER TABLE users
    ADD COLUMN must_change_password BOOLEAN NOT NULL DEFAULT FALSE;
