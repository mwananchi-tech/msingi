-- Search bills and topics by their AI summaries, not only their names.
--
-- A bill's name rarely holds the words people search for: "housing levy"
-- matches no bill name, but the Finance Bill's summary discusses it. Titles
-- keep their own English full-text indexes; this adds one for summaries.
--
-- The summary vector uses the 'simple' configuration, which does not stem.
-- English stemming reduces "housing" to "hous", which also matches "House",
-- and nearly every parliamentary summary mentions the House: "housing"
-- matched 1,634 of 3,822 topic summaries stemmed, and 151 unstemmed. The cost
-- is that plurals do not fold ("levies" does not find "levy").
--
-- The columns are generated, so Postgres keeps them current whenever
-- enrichment writes a summary; nothing in the pipeline writes them. Adding a
-- stored generated column rewrites the table once, which takes seconds at
-- this size. Every statement is a no-op on later startups.
ALTER TABLE bills ADD COLUMN IF NOT EXISTS summary_search_vector tsvector
    GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, coalesce(summary, ''))) STORED;

CREATE INDEX IF NOT EXISTS bills_summary_search_vector_idx
    ON bills USING gin (summary_search_vector);

ALTER TABLE topics ADD COLUMN IF NOT EXISTS summary_search_vector tsvector
    GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, coalesce(summary, ''))) STORED;

CREATE INDEX IF NOT EXISTS topics_summary_search_vector_idx
    ON topics USING gin (summary_search_vector);
