-- 0217_endpoint_location - which port a MAC address is behind, and which MAC an IP address has
-- (ADR-303).
--
-- reversible: additive only - three new tables and two defaulted columns. An older core names none
-- of them, so rolling the binary back leaves them in place and unread. No `schema_compat` floor,
-- for the reason 0108 records.
--
-- WHY ROWS AND NOT ONE DOCUMENT PER NODE
-- The question is asked from the other end: an operator has an address and wants the switch. That
-- needs an index over every node's entries, which a document per node cannot give.
--
-- A ROW IS A FACT, AND `last_seen_at` IS NULL WHILE IT IS TRUE
-- NULL means "in this node's latest read". When a later read no longer has it, the column takes the
-- time of the read that last did. So a table that did not change writes no row at all; only
-- `node_endpoint_reads` moves. Rows are deleted seven days after they were last seen.
CREATE TABLE IF NOT EXISTS node_fdb (
    node_id      UUID NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    mac          MACADDR NOT NULL,
    -- 0 = the device did not say which VLAN. In the key, so it cannot be NULL.
    vlan         INTEGER NOT NULL DEFAULT 0 CHECK (vlan BETWEEN 0 AND 4094),
    ifindex      BIGINT NOT NULL,
    last_seen_at TIMESTAMPTZ,
    PRIMARY KEY (node_id, mac, vlan, ifindex)
);
CREATE INDEX IF NOT EXISTS node_fdb_mac_idx ON node_fdb (mac);
CREATE INDEX IF NOT EXISTS node_fdb_gone_idx ON node_fdb (last_seen_at)
    WHERE last_seen_at IS NOT NULL;

CREATE TABLE IF NOT EXISTS node_arp_hosts (
    node_id      UUID NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    ip           INET NOT NULL,
    mac          MACADDR NOT NULL,
    last_seen_at TIMESTAMPTZ,
    PRIMARY KEY (node_id, ip, mac)
);
CREATE INDEX IF NOT EXISTS node_arp_hosts_ip_idx ON node_arp_hosts (ip);
CREATE INDEX IF NOT EXISTS node_arp_hosts_mac_idx ON node_arp_hosts (mac);
CREATE INDEX IF NOT EXISTS node_arp_hosts_gone_idx ON node_arp_hosts (last_seen_at)
    WHERE last_seen_at IS NOT NULL;

-- When each node's two tables were last read, and whether that read was whole. What separates "not
-- found" from "never looked".
CREATE TABLE IF NOT EXISTS node_endpoint_reads (
    node_id   UUID NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    kind      TEXT NOT NULL CHECK (kind IN ('fdb', 'arp')),
    read_at   TIMESTAMPTZ NOT NULL,
    truncated BOOLEAN NOT NULL,
    entries   INTEGER NOT NULL,
    PRIMARY KEY (node_id, kind)
);

-- Off by default, like the ARP walk and for its reason: the table is sized by the network, not by
-- the device, and it was measured to cost a busy switch CPU.
ALTER TABLE app_settings
    ADD COLUMN IF NOT EXISTS fdb_discovery_enabled BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE app_settings
    ADD COLUMN IF NOT EXISTS fdb_interval_secs INTEGER NOT NULL DEFAULT 21600
        CHECK (fdb_interval_secs BETWEEN 300 AND 86400);
