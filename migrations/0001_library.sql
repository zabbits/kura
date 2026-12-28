CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL CHECK(json_valid(value))
);

CREATE TABLE people (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    avatar TEXT,
    password TEXT
);

CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
);

CREATE TABLE photos (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    key TEXT NOT NULL,
    stamp TEXT NOT NULL,
    item TEXT NOT NULL CHECK(json_valid(item)),
    edits TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(edits)),
    status TEXT NOT NULL DEFAULT 'visible' CHECK(status IN ('visible', 'removed', 'missing')),
    views INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER DEFAULT (unixepoch()) NOT NULL,
    UNIQUE(source, key)
);
CREATE INDEX library ON photos(source, status);

CREATE TABLE reactions (
    photo_id TEXT NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    emoji TEXT NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (photo_id, emoji)
);

CREATE TABLE comments (
    id TEXT PRIMARY KEY,
    photo_id TEXT NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES people(id),
    parent_id TEXT REFERENCES comments(id) ON DELETE SET NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX discussion ON comments(photo_id, created_at);

CREATE TABLE likes (
    comment_id TEXT NOT NULL REFERENCES comments(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    PRIMARY KEY (comment_id, user_id)
);

CREATE TABLE jobs (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN ('queued','running','done','failed')),
    payload TEXT NOT NULL,
    done INTEGER NOT NULL DEFAULT 0,
    total INTEGER NOT NULL DEFAULT 0,
    failed INTEGER NOT NULL DEFAULT 0,
    message TEXT NOT NULL DEFAULT '',
    created INTEGER NOT NULL DEFAULT (unixepoch()),
    updated INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX work_queue ON jobs(state, created);

CREATE TABLE oauth_pending (
    state_hash TEXT PRIMARY KEY,
    redirect TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
