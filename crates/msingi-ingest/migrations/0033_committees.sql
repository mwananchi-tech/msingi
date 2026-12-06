-- Committees from parliament.go.ke, with their members and reports (#152).
-- The committees target refreshes them. Rows a refresh no longer sees are
-- marked inactive, never deleted, like the other derived tables.

-- parliament.go.ke shows only the sitting Parliament's committees, so each
-- committee belongs to the Parliament it was read in.
CREATE TABLE IF NOT EXISTS committees (
    id            UUID        PRIMARY KEY DEFAULT uuid_generate_v4(),
    house         TEXT        NOT NULL,
    parliament    TEXT        NOT NULL,
    name          TEXT        NOT NULL,
    -- The menu group: "Departmental Committees", "Standing Committees", ...
    category      TEXT,
    url           TEXT        NOT NULL,
    -- The page's Drupal node ("node/10155"), or its URL when it has none.
    external_key  TEXT        NOT NULL,
    active        BOOLEAN     NOT NULL DEFAULT true,
    first_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (parliament, house, external_key)
);

CREATE TABLE IF NOT EXISTS committee_members (
    id            UUID        PRIMARY KEY DEFAULT uuid_generate_v4(),
    committee_id  UUID        NOT NULL REFERENCES committees(id) ON DELETE CASCADE,
    -- The member the printed name was matched to; NULL when no member of
    -- the House could be told apart by name.
    member_id     UUID        REFERENCES members(id) ON DELETE SET NULL,
    printed_name  TEXT        NOT NULL,
    -- chairperson, vice_chairperson or member
    role          TEXT        NOT NULL,
    profile_url   TEXT,
    active        BOOLEAN     NOT NULL DEFAULT true,
    first_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (committee_id, printed_name)
);

CREATE INDEX IF NOT EXISTS committee_members_member_idx
    ON committee_members (member_id) WHERE member_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS committee_reports (
    id             UUID        PRIMARY KEY DEFAULT uuid_generate_v4(),
    committee_id   UUID        NOT NULL REFERENCES committees(id) ON DELETE CASCADE,
    title          TEXT        NOT NULL,
    url            TEXT        NOT NULL,
    file_name      TEXT,
    -- The month the file was uploaded, as the first of that month.
    uploaded_month DATE,
    active         BOOLEAN     NOT NULL DEFAULT true,
    first_seen_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (committee_id, url)
);

CREATE INDEX IF NOT EXISTS committee_reports_uploaded_idx
    ON committee_reports (uploaded_month DESC);
