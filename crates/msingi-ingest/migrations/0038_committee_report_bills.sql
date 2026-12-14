-- The bill a committee report is about, matched from its title (#221).
-- Set by link_committee_reports after every committee refresh; a bill
-- merge moves it to the surviving bill.
ALTER TABLE committee_reports
    ADD COLUMN IF NOT EXISTS bill_id UUID REFERENCES bills(id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS committee_reports_bill_idx
    ON committee_reports (bill_id) WHERE bill_id IS NOT NULL;
