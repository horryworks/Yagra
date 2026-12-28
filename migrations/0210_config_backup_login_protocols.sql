-- 0210_config_backup_login_protocols - SSH and telnet are chosen per login (ADR-242 decision 11).
--
-- reversible: additive only - two columns, NOT NULL with a constant default, nothing narrowed and
-- nothing rewritten. No `schema_compat` floor, for the reason 0108 records.
--
-- `ssh_only` and `telnet_only` hold the CLI logins a node tries over that protocol alone; a login in
-- neither is tried over both. They are read only while `input` is `per_login`, the token a core
-- writes whenever either of them names a login.
--
-- That token is the safe side of a rollback. An older core does not know it, reads it as an input it
-- must not use and hands the node no login at all, so a login kept off telnet is never sent over
-- telnet by a core that cannot read the lists. Saving the node there writes a token it knows, and
-- from then on the lists count for nothing.
ALTER TABLE node_config_backup
    ADD COLUMN ssh_only UUID[] NOT NULL DEFAULT '{}',
    ADD COLUMN telnet_only UUID[] NOT NULL DEFAULT '{}';
