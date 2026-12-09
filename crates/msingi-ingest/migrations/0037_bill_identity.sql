-- A bill is its printed number and name, not its name alone (#213).
--
-- bill_key_of() reads a printed bill number in any spelling ("National
-- Assembly Bills No.56 of 2024", "Senate Bill No. 12 of 2025") as
-- "na-56-2024" / "senate-12-2025". It mirrors BillKey::parse in
-- bill_identity.rs; the database tests check the two agree.
CREATE OR REPLACE FUNCTION bill_key_of(number TEXT) RETURNS TEXT
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE WHEN m IS NULL THEN NULL ELSE
        (CASE WHEN lower(m[1]) LIKE 'senate%' THEN 'senate' ELSE 'na' END)
        || '-' || (m[2]::int)::text || '-' || m[3]
    END
    FROM (SELECT regexp_match(
        number,
        '\y(national\s+assembly|senate)\s+bills?\s*(?:no\.?|number)?\s*(\d{1,4})\s*(?:of|/)\s*(\d{4})\y',
        'i'
    ) AS m) parsed
$$;

-- Generated, so every writer of bill_number keeps it right.
ALTER TABLE bills ADD COLUMN IF NOT EXISTS bill_key TEXT
    GENERATED ALWAYS AS (bill_key_of(bill_number)) STORED;
CREATE INDEX IF NOT EXISTS bills_bill_key_idx ON bills (bill_key)
    WHERE bill_key IS NOT NULL;

-- Who moved the bill in this appearance: the first member to say "I beg to
-- move", presiding officers aside. The bill's sponsor is derived from these.
ALTER TABLE bill_mentions ADD COLUMN IF NOT EXISTS mover_id UUID
    REFERENCES speakers(id) ON DELETE SET NULL;
