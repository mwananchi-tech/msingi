-- Kenya Law (kenyalaw.org) publishes every bill both Houses have printed
-- since 2013. The kenya-law-bills target links our bills to it and adds the
-- ones no Hansard we hold has debated (#151).
INSERT INTO data_sources (id, source_key, name, base_url)
VALUES
    ('00000000-0000-5000-8000-000000000004',
     'kenya-law', 'Kenya Law', 'https://kenyalaw.org')
ON CONFLICT (source_key) DO UPDATE SET
    name       = EXCLUDED.name,
    base_url   = EXCLUDED.base_url,
    updated_at = now();

-- kenya_law_work is the Akoma Ntoso work ("/akn/ke/bill/na/2024/45"), which
-- identifies the bill; kenya_law_url is its page. house is the House the
-- bill was published in, "National Assembly" or "Senate".
ALTER TABLE bills
    ADD COLUMN IF NOT EXISTS kenya_law_url  TEXT,
    ADD COLUMN IF NOT EXISTS kenya_law_work TEXT,
    ADD COLUMN IF NOT EXISTS kenya_law_date DATE,
    ADD COLUMN IF NOT EXISTS house          TEXT;

CREATE INDEX IF NOT EXISTS bills_kenya_law_work_idx
    ON bills (kenya_law_work) WHERE kenya_law_work IS NOT NULL;
