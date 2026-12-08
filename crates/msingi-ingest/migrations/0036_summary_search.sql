-- Search bills and topics by their AI summaries as well as their names.
--
-- A bill's name rarely holds the words people search for: "housing levy"
-- matched no bill name but 20 bill summaries, and 2 topic titles against 38
-- topic summaries. Each table gets a full-text vector of its name (weight A)
-- and summary (weight B), so a title match still ranks above a match that
-- only the summary makes.
--
-- The columns are generated, so Postgres keeps them current whenever a name
-- is corrected or enrichment writes a summary; nothing in the pipeline writes
-- them. Adding a stored generated column rewrites the table once, which takes
-- seconds at this size. Both statements are no-ops on later startups.
ALTER TABLE bills ADD COLUMN IF NOT EXISTS search_vector tsvector
    GENERATED ALWAYS AS (
        setweight(to_tsvector('english'::regconfig, coalesce(name, '')), 'A') ||
        setweight(to_tsvector('english'::regconfig, coalesce(summary, '')), 'B')
    ) STORED;

CREATE INDEX IF NOT EXISTS bills_search_vector_idx ON bills USING gin (search_vector);

ALTER TABLE topics ADD COLUMN IF NOT EXISTS search_vector tsvector
    GENERATED ALWAYS AS (
        setweight(to_tsvector('english'::regconfig, coalesce(title, '')), 'A') ||
        setweight(to_tsvector('english'::regconfig, coalesce(summary, '')), 'B')
    ) STORED;

CREATE INDEX IF NOT EXISTS topics_search_vector_idx ON topics USING gin (search_vector);
