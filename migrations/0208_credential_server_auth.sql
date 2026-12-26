-- 0208_credential_server_auth - whether a CLI login is checked by an authentication server
-- (ADR-240 decision 20).
--
-- reversible: additive only - one column, NOT NULL with a constant default, nothing narrowed. An
-- older core never names it; rolling the binary back only counts every login's failures across all
-- devices again, which is the careful side. No `schema_compat` floor, for the reason 0108 records.
--
-- TRUE is a TACACS+ or RADIUS account, which one device's failures can lock for all of them, so its
-- failures are counted across the fleet. FALSE is an account each device keeps for itself. Read only
-- for a `cli_login`.
--
-- A login added from here on is FALSE unless it is said to be checked by a server. The ones stored
-- already have been counted across the fleet until now, and nobody has said which of them a server
-- can lock, so they stay counted until a person says otherwise.
ALTER TABLE credentials
    ADD COLUMN server_auth BOOLEAN NOT NULL DEFAULT FALSE;

UPDATE credentials SET server_auth = TRUE WHERE kind = 'cli_login';
