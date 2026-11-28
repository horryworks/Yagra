-- 0195_topology_map_placements — where an operator placed the boxes of one network-map level by
-- hand (ADR-274).
--
-- One row per placed box, per level. `group_id` is the folder the level draws; NULL is the whole
-- network. A deleted folder takes its rows with it. `box_id` is the map's own box id
-- (`node:<uuid>`, `folder:<uuid>`, `external:<uuid>`) for a box, whose `x`/`y` are its top-left
-- corner; or `hang:<box id>` for the access point or bundle hanging from that box, whose `x`/`y`
-- are the offset of its centre from the parent's centre. Keyed by the parent so one access point
-- becoming a bundle keeps its place. A box no longer on the level is simply not drawn; the next
-- save of that level replaces every row of it.
--
-- Two partial unique indexes rather than one `NULLS NOT DISTINCT`, which needs PostgreSQL 15. The
-- first leads on `group_id`, so it is also the index the foreign key wants.
--
-- reversible: additive only - one new table that no older core names. No `schema_compat` floor,
-- for the reason 0108 records.
CREATE TABLE IF NOT EXISTS topology_map_placements (
    group_id   UUID REFERENCES node_groups (id) ON DELETE CASCADE,
    box_id     TEXT NOT NULL,
    x          INTEGER NOT NULL,
    y          INTEGER NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX IF NOT EXISTS topology_map_placements_folder
    ON topology_map_placements (group_id, box_id) WHERE group_id IS NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS topology_map_placements_root
    ON topology_map_placements (box_id) WHERE group_id IS NULL;
