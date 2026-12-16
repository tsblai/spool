//! Revisioned interface projections. Historical jobs are explicitly paged, never polled in full.
use crate::{
    Service, Snapshot,
    api::{Group, Icon, RemoteCard},
    db::Table,
    storage,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use yoto_domain::*;
#[derive(Serialize, Deserialize)]
pub struct InterfaceDelta {
    pub revisions: Vec<u64>,
    pub parts: Vec<InterfacePart>,
}
#[derive(Serialize, Deserialize)]
pub struct JobUpdate {
    pub id: JobId,
    pub state: JobState,
    pub attempts: u32,
    pub checkpoint: Option<JobPhase>,
    #[serde(default)]
    pub dismissed: bool,
}
#[derive(Serialize, Deserialize)]
pub enum InterfacePart {
    Archives(BTreeMap<String, ArchiveSource>),
    Podcasts(BTreeMap<String, PodcastFeed>),
    LibraryNames(BTreeMap<String, String>),
    Media(Vec<MediaItem>),
    Recipes(Vec<MediaRecipe>),
    Playlists(Vec<Playlist>),
    Jobs(Vec<Job>),
    JobUpdates(Vec<JobUpdate>),
    Scheduler(Option<String>),
    Accounts(Vec<Account>),
    Mappings(Vec<PublicationMapping>),
    Bindings(Vec<PublicationBinding>),
    Remote {
        active: Option<AccountId>,
        cards: Vec<RemoteCard>,
        devices: Vec<Device>,
        groups: Vec<Group>,
        icons: Vec<Icon>,
        sync: BTreeMap<RemoteCollection, RemoteSyncState>,
    },
    Sync(BTreeMap<RecipeId, MediaSyncState>),
    SyncUpdates(BTreeMap<RecipeId, MediaSyncState>),
}
impl InterfaceDelta {
    pub fn apply(self, snapshot: &mut Snapshot) -> Vec<u64> {
        for part in self.parts {
            match part {
                InterfacePart::Archives(v) => snapshot.archives = v,
                InterfacePart::Podcasts(v) => snapshot.podcasts = v,
                InterfacePart::LibraryNames(v) => snapshot.library_names = v,
                InterfacePart::Media(v) => snapshot.media = v,
                InterfacePart::Recipes(v) => snapshot.recipes = v,
                InterfacePart::Playlists(v) => snapshot.playlists = v,
                InterfacePart::Scheduler(v) => snapshot.scheduler_warning = v,
                InterfacePart::Jobs(v) => snapshot.jobs = v,
                InterfacePart::JobUpdates(updates) => {
                    for job in updates {
                        if let Some(old) = snapshot.jobs.iter_mut().find(|j| j.id == job.id) {
                            old.state = job.state;
                            old.attempts = job.attempts;
                            old.checkpoint = job.checkpoint;
                            old.dismissed = job.dismissed;
                        }
                    }
                }
                InterfacePart::Accounts(v) => snapshot.accounts = v,
                InterfacePart::Mappings(v) => snapshot.mappings = v,
                InterfacePart::Bindings(v) => snapshot.bindings = v,
                InterfacePart::Sync(v) => snapshot.sync_states = v,
                InterfacePart::SyncUpdates(v) => snapshot.sync_states.extend(v),
                InterfacePart::Remote {
                    active,
                    cards,
                    devices,
                    groups,
                    icons,
                    sync,
                } => {
                    snapshot.active_account = active;
                    snapshot.remote = cards;
                    snapshot.devices = devices;
                    snapshot.groups = groups;
                    snapshot.icons = icons;
                    snapshot.remote_sync = sync;
                }
            }
        }
        self.revisions
    }
}
impl Service {
    fn interface_revisions(&self, since: &[u64]) -> Result<Vec<u64>> {
        let mut versions = Table::ALL
            .iter()
            .map(|t| self.db.table_generation(*t))
            .collect::<Vec<_>>();
        versions.push(self.remote.lock().map_err(storage)?.generation + 1);
        versions.push(self.scheduler_status.lock().map_err(storage)?.0);
        if since.len() == versions.len() + 3
            && since[Table::Job as usize] == versions[Table::Job as usize]
        {
            versions.extend_from_slice(&since[versions.len()..]);
        } else {
            versions.extend(self.db.job_clock()?);
        }
        Ok(versions)
    }
    pub fn interface_changes(&self, since: &[u64]) -> Result<InterfaceDelta> {
        for _ in 0..5 {
            let versions = self.interface_revisions(since)?;
            let changed = |table: Table| since.get(table as usize) != versions.get(table as usize);
            let remote_changed = since.get(Table::ALL.len()) != versions.get(Table::ALL.len());
            let mut parts = vec![];
            if changed(Table::Remote) {
                parts.push(InterfacePart::Archives(self.db.archives()?));
                parts.push(InterfacePart::Podcasts(self.db.podcasts()?));
            }
            if changed(Table::Media) {
                parts.push(InterfacePart::LibraryNames(self.db.library_names()?));
                parts.push(InterfacePart::Media(self.db.list(Table::Media)?));
            }
            if changed(Table::Recipe) {
                parts.push(InterfacePart::Recipes(self.db.list(Table::Recipe)?));
            }
            if changed(Table::Playlist) {
                parts.push(InterfacePart::Playlists(self.db.list(Table::Playlist)?));
            }
            let scheduler = Table::ALL.len() + 1;
            if since.get(scheduler) != versions.get(scheduler) {
                parts.push(InterfacePart::Scheduler(
                    self.scheduler_status.lock().map_err(storage)?.1.clone(),
                ));
            }
            let clock = scheduler + 1;
            let layout_changed = since.get(clock + 1) != versions.get(clock + 1);
            let reload_jobs =
                layout_changed || since.get(clock).is_none_or(|seq| *seq > versions[clock]);
            if reload_jobs {
                parts.push(InterfacePart::Jobs(self.db.jobs_page(0, 200)?));
            } else if since[clock] != versions[clock] {
                parts.push(InterfacePart::JobUpdates(
                    self.db.changed_jobs(since[clock])?,
                ));
            }
            if changed(Table::Account) || remote_changed {
                let remote = self.remote.lock().map_err(storage)?;
                parts.push(InterfacePart::Accounts(self.displayed_accounts(&remote)?));
            }
            if changed(Table::Mapping) {
                parts.push(InterfacePart::Mappings(self.db.list(Table::Mapping)?));
            }
            if changed(Table::Binding) {
                parts.push(InterfacePart::Bindings(self.db.list(Table::Binding)?));
            }
            if remote_changed {
                let remote = self.remote.lock().map_err(storage)?;
                let current = remote
                    .active
                    .as_ref()
                    .and_then(|id| remote.by_account.get(id));
                parts.push(InterfacePart::Remote {
                    active: remote.active.clone(),
                    cards: current.map(|c| c.cards.clone()).unwrap_or_default(),
                    devices: current.map(|c| c.devices.clone()).unwrap_or_default(),
                    groups: current.map(|c| c.groups.clone()).unwrap_or_default(),
                    icons: current.map(|c| c.icons.clone()).unwrap_or_default(),
                    sync: current.map(|c| c.sync.clone()).unwrap_or_default(),
                });
            }
            let sync_changed = since.get(clock + 2) != versions.get(clock + 2);
            if remote_changed || changed(Table::Mapping) || (sync_changed && reload_jobs) {
                let active = self.remote.lock().map_err(storage)?.active.clone();
                let states = if let Some(active) = active {
                    let mut states = self.db.recipe_states(&active)?;
                    for m in self
                        .db
                        .list::<PublicationMapping>(Table::Mapping)?
                        .into_iter()
                        .filter(|m| m.account == active)
                    {
                        states.insert(m.recipe, MediaSyncState::Uploaded { media: m.media });
                    }
                    states
                } else {
                    BTreeMap::new()
                };
                parts.push(InterfacePart::Sync(states));
            } else if sync_changed
                && let Some(active) = self.remote.lock().map_err(storage)?.active.clone()
            {
                let updates = self.db.recipe_states_since(&active, Some(since[clock]))?;
                if !updates.is_empty() {
                    parts.push(InterfacePart::SyncUpdates(updates));
                }
            }
            if versions == self.interface_revisions(&versions)? {
                return Ok(InterfaceDelta {
                    revisions: versions,
                    parts,
                });
            }
        }
        Err(Failure::Conflict)
    }
    pub fn interface_chunk(
        &self,
        since: Vec<u64>,
        revision: Option<String>,
        offset: usize,
    ) -> Result<crate::bridge::SnapshotChunk> {
        let mut cache = self.interface_bytes.lock().map_err(storage)?;
        let current = self.revision()?;
        if cache
            .as_ref()
            .is_none_or(|(rev, previous, _)| rev != &current || previous != &since)
        {
            let mut stable = None;
            for _ in 0..5 {
                let key = self.revision()?;
                let delta = self.interface_changes(&since)?;
                let bytes = serde_json::to_vec(&delta).map_err(storage)?;
                if key == self.revision()? {
                    stable = Some((key, since.clone(), Arc::new(bytes)));
                    break;
                }
            }
            *cache = Some(stable.ok_or(Failure::Conflict)?);
        }
        let (key, _, bytes) = cache.as_ref().ok_or(Failure::Conflict)?;
        if revision.as_ref().is_some_and(|r| r != key) {
            return Err(Failure::Conflict);
        }
        crate::bridge::chunk(key, bytes, offset)
    }
}
