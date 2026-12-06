-- Parliament of Kenya's own site. Its Hansard listings and PDFs become a
-- source of sittings alongside mzalendo (#137). Sittings found there record
-- their identity in sitting_sources under this key.
INSERT INTO data_sources (id, source_key, name, base_url)
VALUES
    ('00000000-0000-5000-8000-000000000003',
     'parliament-go-ke', 'Parliament of Kenya', 'https://www.parliament.go.ke')
ON CONFLICT (source_key) DO UPDATE SET
    name       = EXCLUDED.name,
    base_url   = EXCLUDED.base_url,
    updated_at = now();
