//! Open live updates. Each one reads the database every two seconds until it closes.

use crate::http::admin::{ActorId, ApiProblem};
use axum::http::StatusCode;
use std::sync::{Arc, Mutex, MutexGuard};

const PER_ACTOR: usize = 10;
const PER_ORGANISATION: usize = 50;
const TOTAL: usize = 500;

type Viewer = (ActorId, i64);

#[derive(Clone, Default)]
pub(crate) struct LiveUpdates(Arc<Mutex<Vec<Viewer>>>);

/// Keeps a place until it is dropped.
pub(crate) struct LiveUpdate {
    open: LiveUpdates,
    viewer: Viewer,
}

impl LiveUpdates {
    pub(crate) fn open(&self, actor: ActorId, org_id: i64) -> Result<LiveUpdate, ApiProblem> {
        let mut open = self.lock();
        let by_actor = open.iter().filter(|viewer| viewer.0 == actor).count();
        let by_organisation = open.iter().filter(|viewer| viewer.1 == org_id).count();
        if by_actor >= PER_ACTOR || by_organisation >= PER_ORGANISATION || open.len() >= TOTAL {
            return Err(ApiProblem::new(StatusCode::TOO_MANY_REQUESTS, "too_many_live_updates"));
        }
        let viewer = (actor, org_id);
        open.push(viewer);
        Ok(LiveUpdate {
            open: self.clone(),
            viewer,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Viewer>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for LiveUpdate {
    fn drop(&mut self) {
        let mut open = self.open.lock();
        if let Some(place) = open.iter().position(|viewer| *viewer == self.viewer) {
            open.swap_remove(place);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens as many as accepted for these viewers, in order.
    fn fill(updates: &LiveUpdates, viewers: impl Iterator<Item = Viewer>) -> Vec<LiveUpdate> {
        viewers
            .map_while(|(actor, org_id)| updates.open(actor, org_id).ok())
            .collect()
    }

    #[test]
    fn each_limit_applies_and_a_closed_one_frees_its_place() {
        let one_actor = |n| (ActorId::Account(1), n);
        let one_organisation = |n| (ActorId::Token(n), 1);
        let strangers = |n| (ActorId::Account(n), n);
        let cases: [(&dyn Fn(i64) -> Viewer, usize); 3] = [
            (&one_actor, PER_ACTOR),
            (&one_organisation, PER_ORGANISATION),
            (&strangers, TOTAL),
        ];
        for (viewer, limit) in cases {
            let updates = LiveUpdates::default();
            let mut open = fill(&updates, (1..=1_000).map(viewer));
            assert_eq!(open.len(), limit);
            open.pop();
            assert_eq!(fill(&updates, (1_001..=1_002).map(viewer)).len(), 1);
        }
    }
}
