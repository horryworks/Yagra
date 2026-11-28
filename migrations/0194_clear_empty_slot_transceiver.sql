-- 0194_clear_empty_slot_transceiver — drop transceiver "models" that say the slot is empty.
--
-- ADR-273. An HP ProVision switch (measured on a 2530) describes each empty SFP slot in ENTITY-MIB
-- as `HP  No Card`. The entity is field-replaceable, so the ENTITY-MIB fallback took the text as a
-- part number and stored it as the port's transceiver model. The poller now refuses a text whose
-- last two words are "no card" (`mau::is_empty_slot`), but the interface upsert COALESCEs each
-- column, so a NULL from the poller keeps the stored value: the same pair of fixes migrations 0086
-- and 0088 needed.
--
-- The predicate is the poller's rule: the last two words, case and runs of spaces folded. A part
-- number never ends in those words, so nothing real is at risk; a slot that gains a module is
-- written again on the next hourly walk.
--
-- reversible: a one-time data correction, no schema change. An older core reads NULL as "no module
-- reported", which is what an empty slot is, so a rollback runs unchanged.

UPDATE interfaces
   SET transceiver_model = NULL
 WHERE transceiver_model IS NOT NULL
   AND lower(regexp_replace(btrim(transceiver_model), '\s+', ' ', 'g')) ~ '(^| )no card$';
