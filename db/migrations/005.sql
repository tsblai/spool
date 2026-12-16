-- Keep the original envelope (including publication evidence) and rowid ordering.
-- The partial indexes are the work queues. Finished rows stay in the paged archive.
ALTER TABLE jobs ADD COLUMN state TEXT;
ALTER TABLE jobs ADD COLUMN scheduled_at INTEGER;
ALTER TABLE jobs ADD COLUMN account TEXT;
ALTER TABLE jobs ADD COLUMN playlist TEXT;
ALTER TABLE jobs ADD COLUMN changed_seq INTEGER;
CREATE TABLE job_clock(singleton INTEGER PRIMARY KEY CHECK(singleton=1), seq INTEGER NOT NULL,
    layout INTEGER NOT NULL, sync INTEGER NOT NULL);
INSERT INTO job_clock VALUES(1,0,0,0);

CREATE VIEW job_fields AS
SELECT id,
 CASE json_type(payload,'$.value.state')
 WHEN 'text' THEN json_extract(payload,'$.value.state')
 ELSE (SELECT key FROM json_each(payload,'$.value.state') LIMIT 1) END AS state,
 json_extract(payload,'$.value.state.Retry.at') AS retry_at,
 json_extract(payload,'$.value.request.Publish.account') AS account,
 json_extract(payload,'$.value.request.Publish.snapshot.id') AS playlist
FROM jobs;

-- Preserve recipe membership across phase writes. A later completion or cancellation
-- must still supersede an older failure for the same recipe.
CREATE TABLE job_recipes(
 job TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
 account TEXT NOT NULL, recipe TEXT NOT NULL, PRIMARY KEY(job,recipe)
) WITHOUT ROWID;
CREATE VIEW job_tracks AS
 SELECT DISTINCT j.id AS job,json_extract(j.payload,'$.value.request.Publish.account') AS account,json_extract(t.value,'$.media.Local.recipe') AS recipe
 FROM jobs j,json_each(j.payload,'$.value.request.Publish.snapshot.chapters') c,
 json_each(c.value,'$.tracks') t
 WHERE json_extract(t.value,'$.media.Local.recipe') IS NOT NULL;

CREATE TRIGGER jobs_payload AFTER UPDATE OF payload ON jobs BEGIN
 UPDATE job_clock SET seq=seq+1;
 UPDATE jobs SET (state,scheduled_at,account,playlist,changed_seq)=
   (SELECT state,CASE state WHEN 'Queued' THEN 0 WHEN 'Retry' THEN retry_at END,
           account,playlist,(SELECT seq FROM job_clock) FROM job_fields WHERE id=NEW.id)
 WHERE id=NEW.id;
 UPDATE job_clock SET sync=seq WHERE (OLD.account IS NOT NULL OR
   (SELECT account FROM jobs WHERE id=NEW.id) IS NOT NULL)
   AND (OLD.state IS NOT (SELECT state FROM jobs WHERE id=NEW.id) OR OLD.state='Failed');
END;
UPDATE jobs SET payload=payload;
INSERT INTO job_recipes SELECT * FROM job_tracks;
CREATE TRIGGER jobs_insert AFTER INSERT ON jobs BEGIN
 UPDATE jobs SET payload=payload WHERE id=NEW.id;
 INSERT INTO job_recipes SELECT * FROM job_tracks WHERE job=NEW.id;
 UPDATE job_clock SET layout=seq;
END;
CREATE TRIGGER jobs_request AFTER UPDATE OF payload ON jobs
 WHEN json_extract(OLD.payload,'$.value.request') IS NOT json_extract(NEW.payload,'$.value.request')
BEGIN
 DELETE FROM job_recipes WHERE job=NEW.id;
 INSERT INTO job_recipes SELECT * FROM job_tracks WHERE job=NEW.id;
 UPDATE job_clock SET seq=seq+1, sync=seq+1, layout=seq+1;
END;
CREATE TRIGGER jobs_delete AFTER DELETE ON jobs BEGIN
 UPDATE job_clock SET seq=seq+1,layout=seq+1,sync=seq+1;
END;
CREATE INDEX jobs_due ON jobs(scheduled_at) WHERE scheduled_at IS NOT NULL;
CREATE INDEX jobs_state ON jobs(state);
CREATE INDEX jobs_owner ON jobs(account,playlist,state);
CREATE INDEX jobs_updates ON jobs(changed_seq);
CREATE INDEX jobs_pending ON jobs(account,playlist) WHERE state!='Completed';
CREATE INDEX jobs_by_recipe ON job_recipes(account,recipe,job);
-- Logical archival keeps IDs available for explicit history, recovery and account erasure.
CREATE VIEW job_archive AS SELECT id,payload FROM jobs WHERE state='Completed'
 AND rowid < (SELECT rowid FROM jobs ORDER BY rowid DESC LIMIT 1 OFFSET 199);
PRAGMA user_version=5;
