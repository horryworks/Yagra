-- 0202_census — Yagra Census becomes a second source the folder tree and its prefixes can be
-- pulled from, beside NetBox (ADR-286 Inc.1).
--
-- reversible: additive only — two new tables and one nullable column on `node_group_prefixes`,
-- nothing narrowed or rewritten. An older core never reads any of it: the folders a Census sync
-- wrote are ordinary `node_groups` rows, so rolling the binary back leaves a tree that keeps
-- working, now hand-maintained. The prefix rows a Census sync wrote carry `census_server_id` and a
-- NULL `netbox_server_id`, which an older core reads as hand-entered ranges — they stay on the
-- folder and keep filing nodes, and that older core's manual-range editor can then replace them,
-- which is the honest reading of "no integration owns them any more". No `schema_compat` floor,
-- for the reason 0108 records: every release from 0.2.2 on tolerates a database carrying
-- migrations it does not embed.
--
-- THE SAME SHAPE AS 0102 (NetBox), ON PURPOSE
-- Ownership lives in a join table (`census_groups`), never in `node_groups`, so a synced folder
-- and a hand-made one are indistinguishable everywhere but here. A Census place id is Census's own
-- key and never becomes a Yagra key: it lives only in `census_groups.place_id`.
--
-- ⚠️ ONE DIFFERENCE FROM 0102: THE FOLDER ID IS READ FROM THE JOIN TABLE, NOT RE-DERIVED
-- A NetBox sync derives every folder id (UUIDv5) on every run. A Census sync derives one only for a
-- place it has never seen; once `census_groups` holds a row, its `group_id` is the folder. ADR-286
-- Inc.2 re-links a folder NetBox made to a Census place, and that folder keeps its NetBox-derived
-- id — re-deriving would make a second folder beside it.
--
-- `level` IS STORED BECAUSE THE DEPTH IS A SETTING (ADR-286 decision 4)
-- Making the tree shallower deletes the Building / Room folders this server made, and a folder
-- whose place has since left Census still has to be found by level.

CREATE TABLE census_servers (
    id                 UUID PRIMARY KEY,
    name               TEXT NOT NULL,
    -- Operator-entered and SSRF-checked at the API edge, by the same rule as `netbox_servers`.
    base_url           TEXT NOT NULL,
    -- The sealed API token (`credentials.kind = 'census_token'`). NULL is allowed, unlike NetBox:
    -- Census has no inbound API token yet (Census ADR-006), so a lab deployment reads it without.
    -- RESTRICT for 0102's reason — a credential still in use must not vanish under a server.
    credential_id      UUID REFERENCES credentials (id) ON DELETE RESTRICT,
    -- PEM for a private CA. Public-key material, stored in the clear (0102 decision 8).
    ca_cert_pem        TEXT,
    enabled            BOOLEAN NOT NULL DEFAULT TRUE,
    sync_interval_secs INTEGER NOT NULL DEFAULT 3600,
    -- How deep the Census place tree becomes folders. Everything down to Site always does.
    folder_depth       TEXT NOT NULL DEFAULT 'site'
                            CHECK (folder_depth IN ('site', 'building', 'room')),
    -- Whether a Site's folder name starts with its Census site code ("TKY1 Tokyo").
    site_code_prefix   BOOLEAN NOT NULL DEFAULT FALSE,
    -- Advanced ONLY by a fully successful run — the "missing from Census" mark hangs off it (0102).
    last_sync_at       TIMESTAMPTZ,
    last_sync_ok       BOOLEAN,
    last_sync_error    TEXT,
    -- "Sync now" and the run in flight (0136's pair, for the same reason).
    sync_requested_at  TIMESTAMPTZ,
    sync_started_at    TIMESTAMPTZ,
    -- Active sites the last successful run wrote as folders.
    last_sync_sites    INTEGER CHECK (last_sync_sites >= 0),
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- The join between a Census place and the folder it produced.
CREATE TABLE census_groups (
    server_id    UUID NOT NULL REFERENCES census_servers (id) ON DELETE CASCADE,
    place_id     UUID NOT NULL,
    -- 'region' | 'country' | 'state' | 'site' | 'building' | 'room'. Not a CHECK, for the reason
    -- 0102 gives `netbox_groups.object_kind`: the Rust enum is the guard, and an older core meeting
    -- an unknown level should skip that row rather than fail the query.
    level        TEXT NOT NULL,
    -- CASCADE: a folder deleted by hand forgets its mapping; the next sync makes it again under the
    -- same derived id.
    group_id     UUID NOT NULL REFERENCES node_groups (id) ON DELETE CASCADE,
    last_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (server_id, place_id)
);
CREATE INDEX census_groups_server_seen_idx ON census_groups (server_id, last_seen_at);
CREATE INDEX census_groups_group_idx ON census_groups (group_id);

-- Which Census server wrote a prefix row. At most one integration owns a row: a NetBox row and a
-- Census row for the same folder and CIDR would sweep each other away.
ALTER TABLE node_group_prefixes
    ADD COLUMN census_server_id UUID REFERENCES census_servers (id) ON DELETE CASCADE;
ALTER TABLE node_group_prefixes
    ADD CONSTRAINT node_group_prefixes_one_writer
    CHECK (netbox_server_id IS NULL OR census_server_id IS NULL);
CREATE INDEX node_group_prefixes_census_idx ON node_group_prefixes (census_server_id);
