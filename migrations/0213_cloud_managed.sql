-- 0213_cloud_managed - organizations of a cloud service, and what each one holds (ADR-299).
--
-- reversible: additive only - four new tables. An older core names none of them and loses no data.
-- No `schema_compat` floor, for the reason 0108 records.
--
-- WHY
-- Juniper Mist is the first service read this way. The tables are the shared ones: `provider` says
-- which service a row is of, and nothing else here is a service's own. Cisco Meraki keeps its own
-- tables (0038 onwards).
--
-- * `cloud_orgs.api_host` is one host out of the provider's fixed list, never a URL. Core checks it
--   before it is stored and again before the token is sent.
-- * `cloud_orgs.interval_secs` is how often the organization is read. `sync_requested_at` is a
--   "Sync now" that has not been answered.
-- * `last_sync_error` is a closed token, never the service's own text.
-- * `api_requests` / `api_limit` are the token's own allowance as the service last gave it.
-- * `cloud_inventory` keeps the three timestamps `meraki_inventory` has, with the same meaning
--   (0124): `first_online_at` once it has been seen connected, `missing_since` only from a complete
--   listing, `imported_at` kept when an operator deletes the node, so it is not put back.
-- * `cloud_inventory.kind` is the service's own word. A word this build does not know is still a
--   device in the listing.
-- * `address` is TEXT and always a parsed address, as `meraki_inventory.lan_ip` is.

CREATE TABLE IF NOT EXISTS cloud_orgs (
    id                UUID PRIMARY KEY,
    provider          TEXT NOT NULL,
    org_id            TEXT NOT NULL,
    name              TEXT NOT NULL,
    api_host          TEXT NOT NULL,
    credential_id     UUID NOT NULL REFERENCES credentials (id) ON DELETE RESTRICT,
    interval_secs     INTEGER NOT NULL DEFAULT 300 CHECK (interval_secs BETWEEN 60 AND 3600),
    import_devices    BOOLEAN NOT NULL DEFAULT true,
    file_by_prefix    BOOLEAN NOT NULL DEFAULT true,
    max_devices       INTEGER NOT NULL DEFAULT 10000 CHECK (max_devices > 0),
    devices_over_cap  INTEGER NOT NULL DEFAULT 0,
    enabled           BOOLEAN NOT NULL DEFAULT true,
    sync_requested_at TIMESTAMPTZ,
    last_sync_at      TIMESTAMPTZ,
    last_sync_ok      BOOLEAN,
    last_sync_error   TEXT,
    api_requests      INTEGER,
    api_limit         INTEGER,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (provider, org_id)
);

CREATE INDEX IF NOT EXISTS cloud_orgs_credential_idx ON cloud_orgs (credential_id);

CREATE TABLE IF NOT EXISTS cloud_sites (
    org_id  UUID NOT NULL REFERENCES cloud_orgs (id) ON DELETE CASCADE,
    site_id TEXT NOT NULL,
    name    TEXT NOT NULL,
    PRIMARY KEY (org_id, site_id)
);

CREATE TABLE IF NOT EXISTS cloud_inventory (
    org_id          UUID NOT NULL REFERENCES cloud_orgs (id) ON DELETE CASCADE,
    device_id       TEXT NOT NULL,
    name            TEXT NOT NULL DEFAULT '',
    kind            TEXT NOT NULL DEFAULT '',
    model           TEXT,
    serial          TEXT,
    mac             TEXT,
    site_id         TEXT,
    address         TEXT,
    first_seen_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    first_online_at TIMESTAMPTZ,
    missing_since   TIMESTAMPTZ,
    imported_at     TIMESTAMPTZ,
    PRIMARY KEY (org_id, device_id)
);

-- The node a device was imported as. Goes with the node; `cloud_inventory` does not.
CREATE TABLE IF NOT EXISTS cloud_devices (
    node_id    UUID PRIMARY KEY REFERENCES nodes (id) ON DELETE CASCADE,
    org_id     UUID NOT NULL REFERENCES cloud_orgs (id) ON DELETE CASCADE,
    device_id  TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (org_id, device_id)
);
