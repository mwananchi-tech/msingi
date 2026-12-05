-- ── Speaker seat checks ──────────────────────────────────────────────────────
--
-- A transcript prints most speakers with their seat: "Hon. Alice Ng'ang'a
-- (Thika Town, UDA)". Mzalendo's profile links and our fuzzy name match have
-- both linked speakers to the wrong member (Alice Ng'ang'a to Abdi Ali Abdi,
-- Ruku GK to Rozaah Buyu). The printed seat catches these. A link is
-- rejected when the seat disagrees with the member's and the name does not
-- vouch for it. Transcripts misspell seats ("Daadab", "Endebes") and
-- sometimes print the wrong one for the right person, so a disagreeing seat
-- alone never rejects a link.

-- A seat reduced to lowercase letters, without the words that vary between
-- the transcript and mzalendo ("Thika Town" vs "Thika", "Nairobi CWR" vs
-- "Nairobi"). NULL when nothing is left.
CREATE OR REPLACE FUNCTION normalize_seat(raw TEXT)
RETURNS TEXT
LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT nullif(
        regexp_replace(
            regexp_replace(
                regexp_replace(lower(raw), '\m(county|constituency|town|cwr|city)\M', '', 'g'),
                '\mmt\M\.?', 'mount', 'g'),
            '[^a-z]', '', 'g'),
        '')
$$;

-- The seat a speaker's name states, from its trailing "(Seat, Party)".
-- Handles the party first ("(UDA, Nakuru Town East)"). NULL for a name with
-- no seat, and for a presiding officer's "(Hon. Name, Party)".
CREATE OR REPLACE FUNCTION speaker_seat(raw TEXT)
RETURNS TEXT
LANGUAGE sql IMMUTABLE STRICT AS $$
    WITH tag AS (
        SELECT regexp_match(raw, '\(([^(),]+),\s*([^()]*)\)\s*\)?\s*$') AS parts
    )
    SELECT normalize_seat(
        CASE
            WHEN trim(parts[1]) ~* '^(hon|sen|the)\M' THEN NULL
            WHEN trim(parts[1]) ~ '^[A-Z][A-Z-]{1,6}$' OR trim(parts[1]) ~* '^independent$'
                THEN split_part(parts[2], ',', 1)
            ELSE parts[1]
        END)
    FROM tag
$$;

-- The seat a member holds, from mzalendo's "MP for X constituency" or
-- "Woman Representative for X". NULL for nominated members, senators and
-- presiding officers, which never conflict.
CREATE OR REPLACE FUNCTION member_seat(constituency TEXT)
RETURNS TEXT
LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT normalize_seat(coalesce(
        substring(constituency from '(?:MP|MNA) for (.+) constituency'),
        substring(constituency from 'Woman Representative for (.+)$')))
$$;

-- True when the speaker states a seat, the member holds one, and the two are
-- different places. Misspellings of the same place stay above the
-- similarity cut-off.
CREATE OR REPLACE FUNCTION seats_conflict(speaker_name TEXT, constituency TEXT)
RETURNS BOOLEAN
LANGUAGE sql IMMUTABLE AS $$
    SELECT coalesce(
        speaker_seat(speaker_name) <> member_seat(constituency)
        AND similarity(speaker_seat(speaker_name), member_seat(constituency)) < 0.3,
        false)
$$;

-- How well a speaker's printed name matches a member's name: the score the
-- name linker has always used.
CREATE OR REPLACE FUNCTION speaker_name_score(speaker_name TEXT, member_name TEXT)
RETURNS FLOAT
LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT greatest(
        word_similarity(clean_speaker_name(speaker_name), member_name),
        similarity(clean_speaker_name(speaker_name), member_name)
    )::FLOAT
$$;

-- Whether linking this speaker to this member would be wrong. Only a
-- conflicting seat can reject a link, and then only when:
--   * the name barely matches the member: below 0.45 for a profile link
--     (mzalendo linked someone else's profile), below 0.75 for a name match
--     (a shared first name such as "Alice" or "Peter" carried it), or
--   * a member who holds the stated seat matches the name better.
CREATE OR REPLACE FUNCTION speaker_link_rejected(
    speaker_name TEXT,
    by_url       BOOLEAN,
    candidate    UUID
)
RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT coalesce((
        SELECT seats_conflict(speaker_name, m.constituency)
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
        FROM members m
        WHERE m.id = candidate
    ), false)
$$;
