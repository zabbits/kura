-- The first three indexes also provide descending rowid order on reverse scans.
CREATE INDEX library_added ON photos(source, status, created_at);
CREATE INDEX library_taken ON photos(source, status, json_extract(item, '$.dateTaken'));
CREATE INDEX library_views ON photos(source, status, views);
CREATE INDEX library_name ON photos(source, status, key COLLATE NOCASE);
DROP INDEX library;
