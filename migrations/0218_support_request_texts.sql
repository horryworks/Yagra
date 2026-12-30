-- 0218_support_request_texts - what a request to the developers said (ADR-300 decision 28).
--
-- reversible: additive only - one new table. An older core does not name it and shows the request
-- without its first message. No `schema_compat` floor, for the reason 0108 records.
--
-- The Support screen shows a request as a ticket, and a ticket starts with what was asked. The
-- developers' server answers with the messages only, so core keeps the text of its own requests.
--
-- * It is what somebody wrote about their network, so it is sealed like the token beside it. A
--   table of its own, because the five sealed columns are one secret per row everywhere.
-- * No row: the request was sent before this, or had no text.

CREATE TABLE IF NOT EXISTS support_request_texts (
    request_id  UUID PRIMARY KEY REFERENCES support_requests (id) ON DELETE CASCADE,
    key_id      INTEGER NOT NULL,
    wrapped_dek BYTEA NOT NULL,
    dek_nonce   BYTEA NOT NULL,
    ciphertext  BYTEA NOT NULL,
    ct_nonce    BYTEA NOT NULL
);
