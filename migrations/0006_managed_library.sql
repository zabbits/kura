ALTER TABLE photos ADD COLUMN original_name TEXT NOT NULL;
ALTER TABLE photos ADD COLUMN video TEXT;
ALTER TABLE photos ADD COLUMN revision TEXT NOT NULL;
ALTER TABLE photos ADD COLUMN checksum TEXT AS (json_extract(item,'$.digest')) VIRTUAL NOT NULL;
-- A still image has an empty companion digest, so uniqueness applies to it too.
ALTER TABLE photos ADD COLUMN video_checksum TEXT NOT NULL DEFAULT '';
DROP INDEX library_name;
CREATE INDEX library_name ON photos(source,status,original_name COLLATE NOCASE);
CREATE UNIQUE INDEX library_content ON photos(source,checksum,video_checksum);

-- Removing a failed processing task keeps its unpublished originals. A
-- later upload can reclaim the exact pair without listing the backend.
CREATE TABLE retained_originals (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    checksum TEXT NOT NULL,
    video_checksum TEXT NOT NULL,
    key TEXT NOT NULL,
    video TEXT,
    UNIQUE(source,checksum,video_checksum)
);

ALTER TABLE job_files ADD COLUMN original_name TEXT NOT NULL;
ALTER TABLE job_files ADD COLUMN photo_id TEXT NOT NULL;
ALTER TABLE job_files ADD COLUMN checksum TEXT NOT NULL;
ALTER TABLE job_files ADD COLUMN video_checksum TEXT NOT NULL DEFAULT '';
ALTER TABLE job_files ADD COLUMN duplicate INTEGER NOT NULL DEFAULT 0;
ALTER TABLE job_files ADD COLUMN added_tags INTEGER NOT NULL DEFAULT 0;
ALTER TABLE job_files ADD COLUMN tags TEXT NOT NULL DEFAULT '[]';
-- A selection is only a grouping key. Each position has its own durable
-- upload and at most one processor, even if the HTTP response is lost.
ALTER TABLE jobs ADD COLUMN batch_id TEXT;
ALTER TABLE jobs ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX batch_positions ON jobs(source,batch_id,kind,position);
CREATE UNIQUE INDEX one_photo_per_job ON job_files(job_id);
-- Keep the exact processor identity even if it is later dismissed.
ALTER TABLE job_files ADD COLUMN processor_id TEXT;
CREATE INDEX pending_content ON job_files(checksum,video_checksum) WHERE state!='done';
CREATE INDEX processing_photo ON job_files(photo_id) WHERE duplicate=0;

CREATE TABLE tags (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    source TEXT NOT NULL,
    name TEXT NOT NULL,
    UNIQUE(source,name)
);
CREATE TABLE photo_tags (
    photo_id TEXT NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY(photo_id,tag_id)
);
CREATE INDEX tagged_photos ON photo_tags(tag_id,photo_id);

CREATE VIEW library_photos AS
SELECT p.*,p.rowid AS sequence,
    json_set(json_patch(p.item,p.edits),'$.tags',json((
        SELECT json_group_array(t.name ORDER BY pt.rowid) FROM photo_tags pt
        JOIN tags t ON t.id=pt.tag_id WHERE pt.photo_id=p.id
    ))) AS photo
FROM photos p;
