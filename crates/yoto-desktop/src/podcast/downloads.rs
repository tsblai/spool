//! Start a small window of transfers ahead of the importer. Only the caller
//! commits files, in source order. Dropping the queue cancels outstanding work.
use super::*;
use std::collections::VecDeque;
use tempfile::TempDir;
use tokio::task::JoinHandle;

const WINDOW: usize = 3;
pub(super) struct Downloads {
    pending: VecDeque<Url>,
    running: VecDeque<(Url, JoinHandle<Result<TempDir>>)>,
    stop: Arc<AtomicBool>,
    limit: u64,
    cloud: Option<Arc<nextcloud::Dav>>,
}

impl Downloads {
    pub(super) fn new(urls: impl Iterator<Item = Url>, stop: Arc<AtomicBool>, limit: u64) -> Self {
        Self {
            pending: urls.collect(),
            running: VecDeque::new(),
            stop,
            limit,
            cloud: None,
        }
    }

    pub(super) fn with_cloud(mut self, api: Arc<nextcloud::Dav>) -> Self {
        self.cloud = Some(api);
        self
    }
    pub(super) async fn take(&mut self, expected: &Url) -> Result<TempDir> {
        ensure!(!self.stop.load(Ordering::Relaxed), "Stopped");
        while self.running.len() < WINDOW {
            let Some(url) = self.pending.pop_front() else {
                break;
            };
            let work = fetch(
                url.clone(),
                self.stop.clone(),
                self.limit,
                self.cloud.clone(),
            );
            #[cfg(test)]
            let work = {
                let fixture = FIXTURES.try_with(|map| {
                    map.get(url.path())
                        .map(|data| HashMap::from([(url.path().to_owned(), data.clone())]))
                        .unwrap_or_default()
                });
                async move {
                    match fixture {
                        Ok(map) => FIXTURES.scope(map, work).await,
                        Err(_) => work.await,
                    }
                }
            };
            self.running.push_back((url, tokio::spawn(work)));
        }
        let (url, task) = self.running.front_mut().context("Missing download")?;
        ensure!(url == expected, "Unexpected download order");
        let result = task.await;
        self.running.pop_front();
        ensure!(!self.stop.load(Ordering::Relaxed), "Stopped");
        result?
    }
}
impl Drop for Downloads {
    fn drop(&mut self) {
        for (_, task) in &self.running {
            task.abort();
        }
    }
}
async fn fetch(
    url: Url,
    stop: Arc<AtomicBool>,
    limit: u64,
    cloud: Option<Arc<nextcloud::Dav>>,
) -> Result<TempDir> {
    ensure!(!stop.load(Ordering::Relaxed), "Stopped");
    let dir = tempfile::tempdir()?;
    // Keep the prefetch slot and truncate any partial response on retry.
    let mut retries = 0;
    loop {
        ensure!(!stop.load(Ordering::Relaxed), "Stopped");
        let file = tokio::fs::File::create(dir.path().join("source")).await?;
        let transfer = async {
            if let Some(api) = &cloud {
                write_response(api.get(&url).await?, file, limit, &stop).await
            } else {
                download(url.clone(), file, limit, &stop).await
            }
        };
        match transfer.await {
            Ok(_) => return Ok(dir),
            Err(e)
                if retries < 2
                    && e.downcast_ref::<reqwest::Error>().is_some_and(|err| {
                        err.is_timeout() || err.is_connect() || err.is_body() || err.is_decode()
                    }) =>
            {
                tokio::time::sleep(Duration::from_secs(1 << retries)).await;
                retries += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

#[tokio::test]
async fn ordered_window_skips_failures_and_stops_without_consuming_later_files() -> Result<()> {
    let urls: Vec<_> = (0..5)
        .map(|i| Url::parse(&format!("https://example.org/{i}")).unwrap())
        .collect();
    let stop = Arc::new(AtomicBool::new(false));
    let mut queue = Downloads::new(urls.iter().cloned(), stop.clone(), 1024);
    let data = HashMap::from([
        ("/0".into(), vec![0]),
        ("/2".into(), vec![2]),
        ("/3".into(), vec![3]),
    ]);
    FIXTURES
        .scope(data, async {
            let first = queue.take(&urls[0]).await?;
            assert_eq!(std::fs::read(first.path().join("source"))?, [0]);
            assert_eq!(queue.running.len(), WINDOW - 1);
            assert_eq!(queue.pending.len(), 2);
            assert!(queue.take(&urls[1]).await.is_err());
            let third = queue.take(&urls[2]).await?;
            assert_eq!(std::fs::read(third.path().join("source"))?, [2]);
            stop.store(true, Ordering::Relaxed);
            assert!(queue.take(&urls[3]).await.is_err());
            Ok(())
        })
        .await
}
