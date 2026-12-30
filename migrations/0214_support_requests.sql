-- 0214_support_requests - requests sent to the developers from the Support screen (ADR-300).
--
-- reversible: additive only - one new table. An older core does not name it: it cannot show the
-- replies, and loses no data. No `schema_compat` floor, for the reason 0108 records.
--
-- WHY
-- A reply is written days after its request, and only the token made for the request can read it.
-- Lost, the replies are lost with it, so it is kept here, sealed like every other secret.
--
-- * A row is written when the intake has taken the request, not before: a row means there is
--   something to ask about.
-- * `id` is the support file's id. The receipt people talk about is made from it, on both sides.
-- * `file_sent` is false while the file is on its way, and stays false when it did not arrive.

CREATE TABLE IF NOT EXISTS support_requests (
    id          UUID PRIMARY KEY,
    kind        TEXT NOT NULL,
    title       TEXT NOT NULL,
    is_public   BOOLEAN NOT NULL,
    file_sent   BOOLEAN NOT NULL DEFAULT false,
    created_by  TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    key_id      INTEGER NOT NULL,
    wrapped_dek BYTEA NOT NULL,
    dek_nonce   BYTEA NOT NULL,
    ciphertext  BYTEA NOT NULL,
    ct_nonce    BYTEA NOT NULL
);

-- The list on the screen is newest first.
CREATE INDEX IF NOT EXISTS support_requests_created_idx
    ON support_requests (created_at DESC);
