-- A sitting's YouTube captions as one JSONB array of [start_ms, text] pairs
-- in start order, in place of a row per caption line (#179). Captions are
-- only read whole, by the section-timestamp alignment, and a row per line
-- cost 390 MB in prod (2.4 million rows plus their index) against about
-- 62 MB stored this way.
--
-- A re-fetch replaces the sitting's array wholesale, as it replaced its rows:
-- captions are a source-fetched cache, so the fresh fetch is the truth.
CREATE TABLE IF NOT EXISTS sitting_captions (
    sitting_id UUID  PRIMARY KEY REFERENCES sittings(id) ON DELETE CASCADE,
    segments   JSONB NOT NULL
);

-- Move what 0021's table holds, then drop it. 0021 runs before this on every
-- migration, so later runs find it empty and drop it again.
INSERT INTO sitting_captions (sitting_id, segments)
SELECT sitting_id, jsonb_agg(jsonb_build_array(start_ms, text) ORDER BY start_ms)
FROM sitting_transcript_segments
GROUP BY sitting_id
ON CONFLICT (sitting_id) DO NOTHING;

DROP TABLE IF EXISTS sitting_transcript_segments;
