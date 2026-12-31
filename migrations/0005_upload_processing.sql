-- Uploads and their processing jobs keep independent outcomes. A retry of a
-- partial upload may add a second processing job to the same batch.
ALTER TABLE jobs ADD COLUMN upload_id TEXT;
CREATE INDEX processing_batch ON jobs(upload_id) WHERE upload_id IS NOT NULL;

CREATE TABLE job_files (
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    key TEXT NOT NULL,
    video TEXT,
    video_idx INTEGER,
    state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN
        ('queued','storing','stored','processing','saving','done','failed')),
    error TEXT,
    updated INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY(job_id,idx)
);

-- Older uploads retained just the unfinished entries and their on-disk
-- multipart indices. Leave those files in place until retry or discard.
INSERT INTO job_files(job_id,idx,key,video,video_idx,state,updated)
SELECT j.id, f.value->>'index', f.value->>'key',
       f.value->>'$.video[0]', f.value->>'$.video[1]',
       CASE WHEN j.state='failed' THEN 'failed' ELSE 'queued' END, j.updated
FROM jobs AS j, json_each(j.payload,'$.files') AS f
WHERE j.kind='upload' AND j.state!='done';
UPDATE jobs SET payload=json_remove(payload,'$.files') WHERE kind='upload';

-- Record ownership before touching storage. Recovery can then clean up
-- interrupted writes without enumerating or guessing ownership of bucket keys.
CREATE TABLE incoming_files (
    source TEXT NOT NULL,
    batch TEXT NOT NULL,
    idx INTEGER NOT NULL,
    PRIMARY KEY(source,batch,idx)
);
CREATE TABLE preview_revisions (
    source TEXT NOT NULL,
    revision TEXT NOT NULL,
    PRIMARY KEY(source,revision)
);
CREATE INDEX pending_files ON job_files(job_id) WHERE state != 'done';
