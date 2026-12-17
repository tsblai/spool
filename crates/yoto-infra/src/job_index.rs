use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn ensure_lookup_indexes(c: &Connection) -> Result<()> {
    c.execute_batch("
        CREATE INDEX IF NOT EXISTS media_source_name ON media_items(json_extract(payload,'$.value.provenance.LocalFile.name'));
        CREATE INDEX IF NOT EXISTS import_source_path ON jobs(json_extract(payload,'$.value.request.Import.selection.LocalFile.path'))
        WHERE json_extract(payload,'$.value.request.Import.selection.LocalFile.path') IS NOT NULL;
        CREATE INDEX IF NOT EXISTS jobs_imported_media ON jobs(json_extract(payload,'$.value.state.Completed.output.Imported.media'))
        WHERE json_extract(payload,'$.value.state.Completed.output.Imported.media') IS NOT NULL;
        CREATE INDEX IF NOT EXISTS jobs_encoding_recipe ON jobs(json_extract(payload,'$.value.request.Encode.recipe'))
        WHERE json_extract(payload,'$.value.request.Encode.recipe') IS NOT NULL;
        CREATE INDEX IF NOT EXISTS jobs_encoded_asset ON jobs(json_extract(payload,'$.value.state.Completed.output.Encoded.asset'))
        WHERE json_extract(payload,'$.value.state.Completed.output.Encoded.asset') IS NOT NULL;
        CREATE INDEX IF NOT EXISTS jobs_due_kind ON jobs(
            json_type(payload,'$.value.request.Import') IS NOT NULL,scheduled_at
        ) WHERE scheduled_at IS NOT NULL;
        CREATE INDEX IF NOT EXISTS recipe_jobs ON job_recipes(recipe,job);
    ").map_err(storage)
}

// Asset collection must preserve all published images, including images referenced
// only by an old receipt. Imports and unsuccessful local encodes contribute no roots.
pub(super) fn extend_asset_roots(c: &Connection, roots: &mut BTreeSet<AssetId>) -> Result<()> {
    let mut publications = c
        .prepare("SELECT payload FROM jobs INDEXED BY jobs_owner WHERE account IS NOT NULL")
        .map_err(storage)?;
    let mut rows = publications.query([]).map_err(storage)?;
    while let Some(row) = rows.next().map_err(storage)? {
        let job: Job = decode(&row.get::<_, String>(0).map_err(storage)?)?;
        if let JobRequest::Publish { snapshot, .. } = job.request {
            roots.extend(snapshot.image_assets());
        }
    }
    let mut encoded = c
        .prepare(
            "SELECT json_extract(payload,'$.value.state.Completed.output.Encoded.asset')
        FROM jobs INDEXED BY jobs_encoded_asset
        WHERE json_extract(payload,'$.value.state.Completed.output.Encoded.asset') IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM recipes r WHERE r.id=json_extract(jobs.payload,'$.value.request.Encode.recipe')
          AND json_extract(r.payload,'$.value.published_digest') IS NOT NULL)",
        )
        .map_err(storage)?;
    let mut rows = encoded.query([]).map_err(storage)?;
    while let Some(row) = rows.next().map_err(storage)? {
        let id: String = row.get(0).map_err(storage)?;
        roots.insert(serde_json::from_value(serde_json::Value::String(id)).map_err(storage)?);
    }
    Ok(())
}

// Collect candidates before mutating any records in the deletion transaction.
pub(super) fn related_jobs(
    c: &Connection,
    media: &[MediaId],
    recipes: &BTreeSet<RecipeId>,
) -> Result<Vec<Job>> {
    let mut q = c
        .prepare(
            "WITH cuts AS (SELECT value FROM json_each(?1))
        SELECT payload FROM jobs WHERE rowid IN (
            SELECT rowid FROM jobs INDEXED BY jobs_imported_media
              WHERE json_extract(payload,'$.value.state.Completed.output.Imported.media') IS NOT NULL
                AND json_extract(payload,'$.value.state.Completed.output.Imported.media') IN (SELECT value FROM json_each(?2))
            UNION ALL
            SELECT rowid FROM jobs INDEXED BY jobs_encoding_recipe
              WHERE json_extract(payload,'$.value.request.Encode.recipe') IS NOT NULL
                AND json_extract(payload,'$.value.request.Encode.recipe') IN cuts
            UNION ALL
            SELECT j.rowid FROM job_recipes r INDEXED BY recipe_jobs JOIN jobs j ON j.id=r.job
              WHERE r.recipe IN cuts
        ) ORDER BY rowid",
        )
        .map_err(storage)?;
    q.query_map(
        params![
            serde_json::to_string(recipes).map_err(storage)?,
            serde_json::to_string(media).map_err(storage)?
        ],
        |r| r.get::<_, String>(0),
    )
    .map_err(storage)?
    .map(|row| decode(&row.map_err(storage)?))
    .collect()
}

// One worker handles imports in admission order. Keep encodes and
// publications serialized because both can prepare the same recipe.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum JobQueue {
    Any,
    Imports,
    Other,
}
impl JobQueue {
    pub(crate) fn for_job(job: &Job) -> Self {
        match job.request {
            JobRequest::Import { .. } => Self::Imports,
            JobRequest::Encode { .. } | JobRequest::Publish { .. } => Self::Other,
        }
    }
    pub(crate) fn remaining(self) -> Self {
        match self {
            Self::Imports => Self::Other,
            Self::Other => Self::Imports,
            Self::Any => Self::Any,
        }
    }
}
const DUE_KIND: &str = "SELECT id,payload FROM jobs INDEXED BY jobs_due_kind
 WHERE scheduled_at<=?1 AND (json_type(payload,'$.value.request.Import') IS NOT NULL)=?2
 ORDER BY scheduled_at,rowid";
const DUE: &str = "SELECT id,payload FROM jobs INDEXED BY jobs_due
 WHERE scheduled_at<=?1 ORDER BY scheduled_at,rowid";

impl Database {
    pub(crate) fn import_status(&self, path: &Path) -> Result<(Option<MediaItem>, Vec<Job>)> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| storage("Missing import filename"))?;
        let c = self.lock()?;
        let found: Option<String> = c
            .query_row(
                "SELECT payload FROM media_items
             WHERE json_extract(payload,'$.value.provenance.LocalFile.name')=?1 LIMIT 1",
                [name],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        if let Some(json) = found {
            return Ok((Some(decode(&json)?), vec![]));
        }
        // Pending work can belong to a previous temporary directory. Only surface
        // terminal failures for this exact submission.
        let mut q=c.prepare(
            "SELECT payload FROM jobs WHERE state IN ('Queued','Running','Retry')
             AND json_extract(payload,'$.value.request.Import.selection.LocalFile.path') IS NOT NULL
             AND substr(json_extract(payload,'$.value.request.Import.selection.LocalFile.path'),-length(?2))=?2
             UNION ALL SELECT payload FROM jobs
             WHERE json_extract(payload,'$.value.request.Import.selection.LocalFile.path')=?1
             AND state IN ('Failed','Cancelled')"
        ).map_err(storage)?;
        let jobs = q
            .query_map(params![path.to_string_lossy().as_ref(), name], |r| {
                r.get::<_, String>(0)
            })
            .map_err(storage)?
            .map(|r| decode(&r.map_err(storage)?))
            .collect::<Result<Vec<_>>>()?;
        Ok((None, jobs))
    }

    pub(crate) fn indexed_jobs(
        &self,
        filter: &'static str,
        args: impl rusqlite::Params,
    ) -> Result<Vec<Job>> {
        let c = self.lock()?;
        let mut q = c
            .prepare(&format!(
                "SELECT payload FROM jobs WHERE {filter} ORDER BY rowid"
            ))
            .map_err(storage)?;
        q.query_map(args, |r| r.get::<_, String>(0))
            .map_err(storage)?
            .map(|r| decode(&r.map_err(storage)?))
            .collect()
    }

    /// Do not let a single unreadable request starve later runnable jobs.
    pub(crate) fn next_job(&self, now: u64, queue: JobQueue) -> Result<Option<Job>> {
        let c = self.lock()?;
        let mut q = c
            .prepare(if queue == JobQueue::Any {
                DUE
            } else {
                DUE_KIND
            })
            .map_err(storage)?;
        let at = i64::try_from(now).map_err(storage)?;
        let mut rows = match queue {
            JobQueue::Any => q.query([at]),
            _ => q.query(params![at, queue == JobQueue::Imports]),
        }
        .map_err(storage)?;
        let mut invalid = None;
        while let Some(row) = rows.next().map_err(storage)? {
            let id: String = row.get(0).map_err(storage)?;
            let data: String = row.get(1).map_err(storage)?;
            match decode::<Job>(&data) {
                Ok(job)
                    if job.id.to_string() == id
                        && matches!(job.state, JobState::Queued | JobState::Retry { .. }) =>
                {
                    return Ok(Some(job));
                }
                _ => invalid = Some(storage(format!("Invalid scheduled job {id}"))),
            }
        }
        invalid.map_or(Ok(None), Err)
    }

    pub(crate) fn next_wake(&self, queue: JobQueue) -> Result<Option<u64>> {
        let c = self.lock()?;
        let at: Option<i64> = match queue {
            JobQueue::Any => c.query_row(
                "SELECT min(scheduled_at) FROM jobs WHERE scheduled_at IS NOT NULL",
                [],
                |r| r.get(0),
            ),
            _ => c.query_row(
                "SELECT min(scheduled_at) FROM jobs INDEXED BY jobs_due_kind
                 WHERE scheduled_at IS NOT NULL
                   AND (json_type(payload,'$.value.request.Import') IS NOT NULL)=?1",
                [queue == JobQueue::Imports],
                |r| r.get(0),
            ),
        }
        .map_err(storage)?;
        Ok(at.map(|n| n.max(0) as u64))
    }

    pub(crate) fn job_clock(&self) -> Result<[u64; 3]> {
        self.lock()?
            .query_row("SELECT seq,layout,sync FROM job_clock", [], |r| {
                Ok([
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                ])
            })
            .map_err(storage)
    }

    pub(crate) fn changed_jobs(&self, since: u64) -> Result<Vec<crate::projection::JobUpdate>> {
        let c = self.lock()?;
        let mut q=c.prepare("SELECT json_remove(payload,'$.value.request') FROM jobs INDEXED BY jobs_updates
            WHERE changed_seq>?1 AND rowid IN (SELECT rowid FROM jobs ORDER BY rowid DESC LIMIT 200)").map_err(storage)?;
        q.query_map([i64::try_from(since).map_err(storage)?], |r| {
            r.get::<_, String>(0)
        })
        .map_err(storage)?
        .map(|r| decode(&r.map_err(storage)?))
        .collect()
    }
    pub(crate) fn recipe_states(
        &self,
        account: &AccountId,
    ) -> Result<BTreeMap<RecipeId, MediaSyncState>> {
        self.recipe_states_since(account, None)
    }

    pub(crate) fn recipe_states_since(
        &self,
        account: &AccountId,
        since: Option<u64>,
    ) -> Result<BTreeMap<RecipeId, MediaSyncState>> {
        // A phase change only affects the recipes in the changed publication.
        // Keep confirmed mappings authoritative even if a newer job fails.
        let affected = if since.is_some() {
            "AND r.recipe IN (
                SELECT changes.recipe FROM jobs recent INDEXED BY jobs_updates
                JOIN job_recipes changes ON changes.job=recent.id
                WHERE recent.changed_seq>?2 AND changes.account=?1
             ) AND NOT EXISTS (
                SELECT 1 FROM mapping_refs m WHERE m.account=?1 AND m.recipe=r.recipe
             )"
        } else {
            ""
        };
        let c = self.lock()?;
        let mut q = c
            .prepare(&format!(
                "WITH latest AS (
            SELECT r.recipe,max(j.rowid) AS pos FROM job_recipes r JOIN jobs j ON j.id=r.job
            WHERE r.account=?1 {affected} GROUP BY r.recipe)
            SELECT latest.recipe,j.id,j.state,CASE WHEN j.state='Failed'
            THEN json_extract(j.payload,'$.value.state.Failed.failure') END
            FROM latest JOIN jobs j ON j.rowid=latest.pos"
            ))
            .map_err(storage)?;
        let mut rows = match since {
            Some(seq) => q.query(params![
                account.as_str(),
                i64::try_from(seq).map_err(storage)?
            ]),
            None => q.query([account.as_str()]),
        }
        .map_err(storage)?;
        let mut result = BTreeMap::new();
        while let Some(row) = rows.next().map_err(storage)? {
            let get = |i| row.get::<_, String>(i).map_err(storage);
            let recipe =
                serde_json::from_value(serde_json::Value::String(get(0)?)).map_err(storage)?;
            let job =
                serde_json::from_value(serde_json::Value::String(get(1)?)).map_err(storage)?;
            let state = match get(2)?.as_str() {
                "Queued" | "Running" | "Retry" | "WaitingForAuthentication" => {
                    MediaSyncState::Uploading { job }
                }
                "Reconciling" | "Conflict" => MediaSyncState::Verify { job },
                "Completed" | "Cancelled" => MediaSyncState::LocalOnly,
                "Failed" => {
                    let raw = get(3)?;
                    let failure = serde_json::from_str(&raw)
                        .or_else(|_| serde_json::from_value(serde_json::Value::String(raw)))
                        .map_err(storage)?;
                    MediaSyncState::Failed { job, failure }
                }
                _ => return Err(storage("Unknown publication state")),
            };
            result.insert(recipe, state);
        }
        Ok(result)
    }
}

impl Database {
    /// An import, encode or publication can commit its own completion atomically.
    /// Never resurrect a deleted job or overwrite that commit or a later cancellation.
    pub(crate) fn finish_attempt(&self, job: &Job) -> Result<()> {
        let c = self.lock()?;
        let json = serde_json::to_string(&Envelope {
            version: 1,
            value: job,
        })
        .map_err(storage)?;
        #[cfg(test)]
        self.fail_injected_write(&c, Table::Job, &json)?;
        let written = c
            .execute(
                "UPDATE jobs SET payload=?2 WHERE id=?1 AND state IN ('Running','Queued','Retry')",
                params![job.id.to_string(), json],
            )
            .map_err(storage)?;
        if written != 0 {
            self.changed_tables(&[Table::Job]);
        }
        Ok(())
    }
}

impl Database {
    // Call under the asset mutation lock. Match the upload bytes, owner and exact
    // track in the durable receipt. A mapping alone can precede a failed publish.
    pub(crate) fn detach_uploads(
        &self,
        mut verified: impl FnMut(AssetId) -> Result<bool>,
    ) -> Result<Vec<AssetId>> {
        let candidates = {
            let c = self.lock()?;
            let mut q = c.prepare(
                "SELECT DISTINCT r.payload,m.digest FROM recipe_assets ra
                 JOIN recipes r ON r.id=ra.recipe JOIN assets a ON ra.derived=a.id
                 JOIN mapping_refs m ON ra.recipe=m.recipe AND m.digest=json_extract(a.payload,'$.value.sha256')
                 JOIN job_recipes jr ON jr.recipe=ra.recipe AND jr.account=m.account
                 JOIN jobs j ON j.id=jr.job JOIN remote_cache rc ON rc.id=j.account||':commit:'||j.id
                 WHERE j.state='Completed' AND ra.original<>ra.derived AND json_extract(a.payload,'$.value.extension')='mp3'
                 AND json_type(rc.payload,'$.value.outcome.Confirmed')='object'
                 AND EXISTS (SELECT 1 FROM json_each(rc.payload,'$.value.document.content.chapters') ch,
                     json_each(ch.value,'$.tracks') t WHERE json_extract(t.value,'$.trackUrl')='yoto:#'||m.remote_media)
                 AND NOT EXISTS (SELECT 1 FROM job_recipes p JOIN jobs busy ON busy.id=p.job
                 WHERE p.recipe=ra.recipe AND (busy.state NOT IN ('Completed','Cancelled','Failed')
                       OR (busy.state='Failed' AND busy.rowid>j.rowid)))").map_err(storage)?;
            q.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(storage)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage)?
        };
        let mut ready = Vec::new();
        for (payload, digest) in candidates {
            let r: MediaRecipe = decode(&payload)?;
            if let Some(id) = r.result
                && verified(r.original)?
            {
                ready.push((r.id, id, payload, digest));
            }
        }
        let mut released = Vec::new();
        if ready.is_empty() {
            return Ok(released);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(storage)?;
        for (recipe, id, old, digest) in ready {
            let changed = tx
                .execute(
                    "UPDATE recipes SET payload=json_set(payload,
                        '$.value.published_digest',?2,'$.value.result',NULL)
                     WHERE id=?1 AND payload=?3",
                    params![recipe.to_string(), digest, old],
                )
                .map_err(storage)?;
            if changed == 1 {
                released.push(id);
            }
        }
        tx.commit().map_err(storage)?;
        drop(conn);
        self.changed_tables(&[Table::Recipe]);
        Ok(released)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn indexed_scheduler_import_batch_preserves_order_and_resumes_by_name() {
        let root = tempfile::tempdir().unwrap();
        let db = Database::open(&root.path().join("catalogue"), &[5; 32]).unwrap();
        let mut jobs = ["2.mp3", "10.mp3"].map(|name| Job {
            id: JobId::new(),
            request: JobRequest::Import {
                selection: ImportSelection::LocalFile {
                    path: root.path().join(name),
                },
            },
            state: JobState::Queued,
            attempts: 0,
            created: 1,
            checkpoint: None,
            dismissed: false,
        });
        db.admit_jobs(&jobs).unwrap();
        assert!(db.next_job(1, JobQueue::Other).unwrap().is_none());
        assert_eq!(db.next_wake(JobQueue::Other).unwrap(), None);
        assert_eq!(
            db.next_job(1, JobQueue::Imports).unwrap().unwrap().id,
            jobs[0].id
        );
        assert_eq!(db.next_wake(JobQueue::Imports).unwrap(), Some(0));
        assert_eq!(
            db.next_job(1, JobQueue::Any).unwrap().unwrap().id,
            jobs[0].id
        );
        let retry = Path::new("other/2.mp3");
        let (_, active) = db.import_status(retry).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, jobs[0].id);
        jobs[0].state = JobState::Cancelled;
        db.put(Table::Job, &jobs[0].id.to_string(), &jobs[0])
            .unwrap();
        assert_eq!(
            db.next_job(1, JobQueue::Any).unwrap().unwrap().id,
            jobs[1].id
        );
        assert!(db.import_status(retry).unwrap().1.is_empty());
        assert_eq!(
            db.import_status(&root.path().join("2.mp3"))
                .unwrap()
                .1
                .len(),
            1
        );
    }
    #[test]
    fn indexed_scheduler_backfills_existing_jobs_and_skips_history() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("catalogue");
        let key = [5; 32];
        let old = Database::open_with_upgrades(&path, &key, &UPGRADES[..3]).unwrap();
        let mut j = Job {
            id: JobId::new(),
            request: JobRequest::Encode {
                recipe: RecipeId::new(),
            },
            state: JobState::Retry {
                at: 42,
                failure: Failure::Connection,
            },
            attempts: 1,
            created: 1,
            checkpoint: None,
            dismissed: false,
        };
        old.put(Table::Job, &j.id.to_string(), &j).unwrap();
        drop(old);
        let db = Database::open(&path, &key).unwrap();
        assert_eq!(db.next_wake(JobQueue::Any).unwrap(), Some(42));
        assert_eq!(db.next_wake(JobQueue::Other).unwrap(), Some(42));
        assert_eq!(db.next_wake(JobQueue::Imports).unwrap(), None);
        assert_eq!(db.next_job(42, JobQueue::Other).unwrap().unwrap().id, j.id);
        assert!(db.next_job(41, JobQueue::Any).unwrap().is_none());
        assert_eq!(db.next_job(42, JobQueue::Any).unwrap().unwrap().id, j.id);
        j.state = JobState::Completed {
            output: JobOutput::Encoded {
                asset: AssetId::new(),
            },
        };
        db.put(Table::Job, &j.id.to_string(), &j).unwrap();
        let c = db.lock().unwrap();
        let plan: String = c
            .query_row(&format!("EXPLAIN QUERY PLAN {DUE}"), [42], |r| r.get(3))
            .unwrap();
        assert!(plan.contains("SEARCH jobs USING INDEX jobs_due"), "{plan}");
        // An unknown history envelope is not a runnable job.
        c.execute(
            "INSERT INTO jobs(id,payload) VALUES('old',?1)",
            [r#"{"version":99,"value":{"state":{"Completed":{}}}}"#],
        )
        .unwrap();
        drop(c);
        let mut roots = BTreeSet::new();
        extend_asset_roots(&*db.lock().unwrap(), &mut roots).unwrap();
        let JobState::Completed {
            output: JobOutput::Encoded { asset },
        } = j.state
        else {
            unreachable!()
        };
        assert!(roots.contains(&asset));
        assert!(db.next_job(100, JobQueue::Any).unwrap().is_none());
        assert_eq!(db.next_wake(JobQueue::Any).unwrap(), None);
        j.state = JobState::Queued;
        db.put(Table::Job, &j.id.to_string(), &j).unwrap();
        assert_eq!(db.next_job(0, JobQueue::Any).unwrap().unwrap().id, j.id);
        db.verify().unwrap();
        let converted = root.path().join("copy.db");
        db.convert(&converted, Some(&key)).unwrap();
        let copy = Database::open(&converted, &key).unwrap();
        copy.verify().unwrap();
        assert_eq!(copy.next_job(0, JobQueue::Any).unwrap().unwrap().id, j.id);
        j.state = JobState::Cancelled;
        copy.put(Table::Job, &j.id.to_string(), &j).unwrap();
        assert!(copy.next_job(0, JobQueue::Any).unwrap().is_none());
    }
}
