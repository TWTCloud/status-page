use super::automation::{recovered, Finding};
use super::repo::IncidentRepo;
use super::*;
use rusqlite::{params, OptionalExtension};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BeatStatus {
    Down = 0,
    Up = 1,
    Pending = 2,
    Maintenance = 3,
}

/// The minimum needed from a committed, important Phase 1 beat.
#[derive(Debug)]
pub struct ImportantBeat {
    /// Positive, increasing commit position. Retention and restarts must not reuse it.
    pub position: i64,
    pub identity: String,
    pub time: i64,
    pub status: BeatStatus,
}

pub trait ImportantBeatSource: Send + Sync {
    /// At most `limit` important beats of the scoped monitor, after `after` in commit order.
    /// The source must retain their stable UUIDs and never include uncommitted beats.
    fn read_after(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        monitor_id: i64,
        after: i64,
        limit: u16,
    ) -> Result<Vec<ImportantBeat>>;
}

pub struct DraftObserver {
    repo: IncidentRepo,
    beats: Arc<dyn ImportantBeatSource>,
    enabled: bool,
}

impl DraftObserver {
    pub fn new(repo: IncidentRepo, beats: Arc<dyn ImportantBeatSource>) -> Self {
        Self {
            repo,
            beats,
            enabled: true,
        }
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Reconcile one published component in a bounded transaction. Call repeatedly
    /// on the scheduled page/component set. The checkpoint and draft commit together.
    pub async fn reconcile(&self, scope: &OrgScope, page_id: i64, component_id: i64, limit: u16) -> Result<usize> {
        if !self.enabled || limit == 0 {
            return Ok(0);
        }
        let repo = self.repo.clone();
        let beats = self.beats.clone();
        let scope = *scope;
        let limit = limit.min(100);
        self.repo
            .store
            .write(move |tx| {
                if !repo.ports.pages.published(&scope, tx, page_id)? {
                    return Ok(0);
                }
                let component = repo.ports.pages.component(&scope, tx, page_id, component_id)?;
                if !component.published {
                    return Ok(0);
                }
                let Some(monitor) = component.monitor_id else {
                    return Ok(0);
                };
                let (mut position, mut episode) = tx
                    .query_row(
                        "SELECT position, episode FROM incident_observer
                 WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND monitor_id = ?4",
                        params![scope.org_id, page_id, component_id, monitor],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
                    )
                    .optional()?
                    .unwrap_or((0, None));
                let batch = beats.read_after(&scope, tx, monitor, position, limit)?;
                if batch.len() > usize::from(limit) {
                    return Err(Error::Code("incident beat source exceeded batch limit"));
                }
                if batch.is_empty() {
                    return Ok(0);
                }

                let mut drafts = 0;
                for beat in batch {
                    if beat.position <= position || beat.identity.is_empty() {
                        return Err(Error::Code("invalid incident beat position or identity"));
                    }
                    position = beat.position;
                    match beat.status {
                        BeatStatus::Up => {
                            episode = None;
                            recovered(&scope, tx, page_id, component_id, AutomationKind::Outage, beat.time)?;
                        }
                        // The checks stopped: that says nothing about the service.
                        BeatStatus::Maintenance => episode = None,
                        BeatStatus::Pending => {}
                        BeatStatus::Down if episode.is_some() => {}
                        BeatStatus::Down => {
                            let found = Finding {
                                page_id,
                                component_id,
                                kind: AutomationKind::Outage,
                                identity: &beat.identity,
                                at: beat.time,
                            };
                            drafts += usize::from(repo.report(&scope, tx, &found)?);
                            episode = Some(beat.identity);
                        }
                    }
                }
                tx.execute(
                    "INSERT INTO incident_observer (org_id, page_id, component_id, monitor_id, position, episode)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (org_id, page_id, component_id) DO UPDATE SET
                    monitor_id = excluded.monitor_id, position = excluded.position, episode = excluded.episode",
                    params![scope.org_id, page_id, component_id, monitor, position, episode],
                )?;
                Ok(drafts)
            })
            .await
    }
}
