-- 0209_wireless_ap_static_ip — the static address an access point is meant to have
-- (ADR-064 increment I).
--
-- reversible: additive only — three nullable columns, nothing narrowed or rewritten. An older core
-- never names them, so rolling the binary back leaves them unread and rolling forward finds them.
-- No `schema_compat` floor, for the reason 0108 records.
--
-- A Cisco AP that cannot join its controller from its static address restarts as a DHCP client. A
-- 9800 may then stop saying what the static address was, so the last one is kept here.
--
--   static_ip_enabled  what the serving controller last said; NULL ⇒ it has never said (every Huawei)
--   static_ip          the configured address while there is one, then the last one
--   static_ip_gone_at  when the AP was first seen without one; a day later `static_ip` is cleared
ALTER TABLE wireless_aps
    ADD COLUMN IF NOT EXISTS static_ip_enabled BOOLEAN,
    ADD COLUMN IF NOT EXISTS static_ip         INET,
    ADD COLUMN IF NOT EXISTS static_ip_gone_at TIMESTAMPTZ;
