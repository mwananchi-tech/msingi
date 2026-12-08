-- A member's party by its initials, as people and the Hansard name it: "ODM"
-- for "Orange Democratic Movement". mzalendo's profiles give only the full
-- name, so search for "ODM" found nobody.
--
-- The initials are the ones the Hansard prints after members' seats, as in
-- "(Molo, UDA)", counted across the 13th Parliament's linked speakers: Wiper
-- is "WDM" there (164 times, against 18 for "WDM-K"), Maendeleo Chap Chap is
-- "MCCP". A party not listed falls back to a trailing "(XYZ)" in its name, and
-- independents have none.
--
-- To add a party, add it here. Replacing the function does not recompute
-- stored values, so the UPDATE at the end refreshes any that changed.
CREATE OR REPLACE FUNCTION party_abbreviation(party TEXT)
RETURNS TEXT
LANGUAGE sql
IMMUTABLE
AS $$
    SELECT CASE lower(regexp_replace(trim(party), '\s*-\s*', '-', 'g'))
        WHEN 'united democratic alliance' THEN 'UDA'
        WHEN 'orange democratic movement' THEN 'ODM'
        WHEN 'jubilee party' THEN 'JP'
        WHEN 'wiper democratic movement-kenya' THEN 'WDM'
        WHEN 'united democratic movement' THEN 'UDM'
        WHEN 'forum for restoration of democracy-kenya' THEN 'FORD-K'
        WHEN 'ford-kenya' THEN 'FORD-K'
        WHEN 'amani national congress' THEN 'ANC'
        WHEN 'kenya african national union' THEN 'KANU'
        WHEN 'democratic action party-kenya' THEN 'DAP-K'
        WHEN 'kenya union party' THEN 'KUP'
        WHEN 'pamoja african alliance' THEN 'PAA'
        WHEN 'democratic party kenya' THEN 'DP'
        WHEN 'democratic party of kenya' THEN 'DP'
        WHEN 'maendeleo chap chap' THEN 'MCCP'
        WHEN 'the service party' THEN 'TSP'
        WHEN 'national agenda party of kenya' THEN 'NAP-K'
        WHEN 'movement for democracy and growth' THEN 'MDG'
        WHEN 'chama cha mashinani' THEN 'CCM'
        WHEN 'national ordinary people empowerment union' THEN 'NOPEU'
        WHEN 'united progressive alliance' THEN 'UPA'
        WHEN 'grand dream development party' THEN 'GDDP'
        WHEN 'national reconstruction alliance' THEN 'NRA'
        WHEN 'independent' THEN NULL
        ELSE substring(trim(party) FROM '\(([A-Z][A-Z\-]{1,9})\)$')
    END
$$;

ALTER TABLE members
    ADD COLUMN IF NOT EXISTS party_abbreviation TEXT
    GENERATED ALWAYS AS (party_abbreviation(party)) STORED;

-- Recompute rows whose stored initials predate the function's current body.
UPDATE members
SET party = party
WHERE party_abbreviation IS DISTINCT FROM party_abbreviation(party);
