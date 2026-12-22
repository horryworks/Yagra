-- 0203_ping_only_means_ping_only — keep SNMP running where it runs today, before a ping-only
-- profile starts turning it off (ADR-287).
--
-- Until now the credential alone decided whether a node was polled over SNMP, so a node on
-- "Generic ping" with a credential bound was walked like any other. The core that ships this file
-- stops doing that. Without the two statements below, every such node would lose its interface and
-- neighbour data on the upgrade, with nothing on screen saying why.
--
--   1. Nodes on the built-in "Generic ping" with a credential move to the built-in "Generic SNMP",
--      which collects what they are collecting now (an empty template set fell back to the same
--      standard items). `profile_locked` is left as it is.
--   2. An operator's own ping-only profile keeps its nodes and changes category instead: moving the
--      nodes would drop the thresholds, interval and templates attached to that profile.
--
-- Not reachable from here: a node polled only through YAGRA_SNMP_COMMUNITY has no credential row,
-- and the variable is not in the database. The release note says so.
--
-- reversible: a one-time data correction, no schema change. An older core polls both kinds of row
-- exactly as it did, because it reads the credential and never the category.

UPDATE nodes n
   SET profile_id = g.id
  FROM (SELECT id FROM profiles WHERE name = 'Generic SNMP' ORDER BY id LIMIT 1) g
 WHERE n.credential_id IS NOT NULL
   AND n.profile_id IN (SELECT id FROM profiles
                         WHERE name = 'Generic ping' AND category = 'ping-only');

UPDATE profiles p
   SET category = 'generic-snmp', updated_at = now()
 WHERE p.category = 'ping-only'
   AND p.name <> 'Generic ping'
   AND EXISTS (SELECT 1 FROM nodes n
                WHERE n.profile_id = p.id AND n.credential_id IS NOT NULL);
