use super::*;
use std::collections::BTreeMap;

const DUE: &str = "SELECT id,payload FROM jobs INDEXED BY jobs_due
 WHERE scheduled_at<=?1 ORDER BY scheduled_at,rowid";

impl Database {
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
    pub(crate) fn next_job(&self, now: u64) -> Result<Option<Job>> {
        let c = self.lock()?;
        let mut q = c.prepare(DUE).map_err(storage)?;
        let mut rows = q
            .query([i64::try_from(now).map_err(storage)?])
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

    pub(crate) fn next_wake(&self) -> Result<Option<u64>> {
        let at: Option<i64> = self
            .lock()?
            .query_row(
                "SELECT min(scheduled_at) FROM jobs WHERE scheduled_at IS NOT NULL",
                [],
                |r| r.get(0),
            )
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
        // Only read the latest state per recipe. Completed snapshots stay in the archive.
        let c = self.lock()?;
        let mut q = c
            .prepare(
                "WITH latest AS (
          SELECT r.recipe,max(j.rowid) AS pos FROM job_recipes r JOIN jobs j ON j.id=r.job
          WHERE r.account=?1 GROUP BY r.recipe)
          SELECT latest.recipe,j.id,j.state,CASE WHEN j.state='Failed'
          THEN json_extract(j.payload,'$.value.state.Failed.failure') END
          FROM latest JOIN jobs j ON j.rowid=latest.pos",
            )
            .map_err(storage)?;
        let mut rows = q.query([account.as_str()]).map_err(storage)?;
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

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(db.next_wake().unwrap(), Some(42));
        assert!(db.next_job(41).unwrap().is_none());
        assert_eq!(db.next_job(42).unwrap().unwrap().id, j.id);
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
        assert!(db.next_job(100).unwrap().is_none());
        assert_eq!(db.next_wake().unwrap(), None);
        j.state = JobState::Queued;
        db.put(Table::Job, &j.id.to_string(), &j).unwrap();
        assert_eq!(db.next_job(0).unwrap().unwrap().id, j.id);
        db.verify().unwrap();
        let converted = root.path().join("copy.db");
        db.convert(&converted, Some(&key)).unwrap();
        let copy = Database::open(&converted, &key).unwrap();
        copy.verify().unwrap();
        assert_eq!(copy.next_job(0).unwrap().unwrap().id, j.id);
        j.state = JobState::Cancelled;
        copy.put(Table::Job, &j.id.to_string(), &j).unwrap();
        assert!(copy.next_job(0).unwrap().is_none());
    }
}
