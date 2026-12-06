-- ── Speaker links checked against the name alone ────────────────────────────
--
-- 0029 checks a link against the seat printed with the speaker's name. Many
-- Senate names carry no seat ("Sen. Mumma"), and mzalendo has linked those to
-- the wrong profile too (Sen. Mumma to Boy Issa Juma, Sen. Kamar to Seki
-- Lenku Ole Kanar). This adds a second check that needs no seat: a profile
-- link is rejected when the name barely matches its member while another
-- member of the same House matches the name almost exactly. It also reads
-- seats printed without a party: "(Homa Bay Town)", "(Homa Bay Town (ODM)".

-- The seat a speaker's name states. Adds the forms without a party to 0029's
-- "(Seat, Party)" and "(Party, Seat)". A presiding officer's name never
-- states a seat: the brackets in "The Temporary Speaker (David Ochieng')"
-- hold a person.
CREATE OR REPLACE FUNCTION speaker_seat(raw TEXT)
RETURNS TEXT
LANGUAGE sql IMMUTABLE STRICT AS $$
    WITH tag AS (
        SELECT regexp_match(raw, '\(([^(),]+),\s*([^()]*)\)\s*\)?\s*$') AS parts,
               coalesce(
                   regexp_match(raw, '\(([^(),]+)\(\s*[^()]*\)\s*\)?\s*$'),
                   regexp_match(raw, '\(([^(),]+)\)\s*$')
               ) AS bare
    ), seat AS (
        SELECT CASE
            WHEN parts IS NOT NULL THEN
                CASE
                    WHEN trim(parts[1]) ~* '^(hon|sen|the)\M' THEN NULL
                    WHEN trim(parts[1]) ~ '^[A-Z][A-Z-]{1,6}$' OR trim(parts[1]) ~* '^independent$'
                        THEN split_part(parts[2], ',', 1)
                    ELSE parts[1]
                END
            -- "(Seat)" alone: not a presiding officer's "(Hon. Name)", a
            -- party, or a title such as "(Dr)".
            WHEN bare IS NOT NULL
                 AND trim(bare[1]) !~* '^(hon|sen|the|dr|prof|eng|rtd|ret|mrs?|ms|madam)\M'
                 AND trim(bare[1]) !~ '^[A-Z][A-Z-]{1,6}$'
                 AND trim(bare[1]) !~* '^independent$'
                 AND length(trim(bare[1])) >= 3
                THEN bare[1]
        END AS value
        FROM tag
    )
    SELECT CASE
        WHEN raw ~* '^\s*(the|hon\.?)\s+(temporary\s+)?(deputy\s+)?(speaker|chair(man|lady|person)?)\M'
            THEN NULL
        ELSE normalize_seat(value)
    END
    FROM seat
$$;

-- Whether linking this speaker to this member would be wrong. 0029's seat
-- checks, plus one that needs no seat: a profile link whose member scores
-- below 0.45 on the name, when another member of the same House scores 0.9
-- or more and holds no conflicting seat. A link the name matches reasonably
-- well is never overruled by the name alone, because transcripts misprint
-- names and seats ("Kimani Kuria (Kikuyu)" is the Member for Molo).
CREATE OR REPLACE FUNCTION speaker_link_rejected(
    speaker_name TEXT,
    by_url       BOOLEAN,
    candidate    UUID
)
RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT coalesce((
        SELECT (
            seats_conflict(speaker_name, m.constituency)
            AND (
                speaker_name_score(speaker_name, m.name)
                    < CASE WHEN by_url THEN 0.45 ELSE 0.75 END
                OR EXISTS (
                    SELECT 1
                    FROM members h
                    WHERE h.house = m.house
                      AND h.parliament = m.parliament
                      AND h.id <> m.id
                      AND member_seat(h.constituency) IS NOT NULL
                      AND NOT seats_conflict(speaker_name, h.constituency)
                      AND speaker_name_score(speaker_name, h.name) >= 0.45
                      AND speaker_name_score(speaker_name, h.name)
                          > speaker_name_score(speaker_name, m.name)
                )
            )
        ) OR (
            by_url
            AND speaker_name_score(speaker_name, m.name) < 0.45
            AND EXISTS (
                SELECT 1
                FROM members h
                WHERE h.house = m.house
                  AND h.parliament = m.parliament
                  AND h.id <> m.id
                  AND NOT seats_conflict(speaker_name, h.constituency)
                  AND speaker_name_score(speaker_name, h.name) >= 0.9
            )
        )
        FROM members m
        WHERE m.id = candidate
    ), false)
$$;
