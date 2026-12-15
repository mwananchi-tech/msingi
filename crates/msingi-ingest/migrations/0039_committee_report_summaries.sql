-- AI summaries of committee reports about bills (#223). The reports are
-- mostly scans, read by OCR; one that cannot be read records why in
-- summary_skip_reason, and summary_checked_at keeps it from being fetched
-- again for 30 days.
ALTER TABLE committee_reports
    ADD COLUMN IF NOT EXISTS summary              TEXT,
    ADD COLUMN IF NOT EXISTS summary_model        TEXT,
    ADD COLUMN IF NOT EXISTS summary_input_hash   TEXT,
    ADD COLUMN IF NOT EXISTS summary_generated_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS summary_checked_at   TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS summary_skip_reason  TEXT;
