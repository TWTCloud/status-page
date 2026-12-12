use super::{apply, beat, Sink, Status, Task};
use crate::clock;
use crate::error::{invalid, Result};
use crate::monitor::{Kind, Monitor};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep_until, Instant};

const MAX_GROUP_LEVELS: usize = 5;

pub(crate) fn validate_groups(parents: &HashMap<i64, Option<i64>>) -> Result<()> {
    for &id in parents.keys() {
        let mut ancestor = Some(id);
        for _ in 0..MAX_GROUP_LEVELS {
            ancestor = ancestor.and_then(|id| parents.get(&id).copied().flatten());
        }
        // A chain that still has a parent is too deep or contains a cycle.
        if ancestor.is_some() {
            return Err(invalid("parent"));
        }
    }
    Ok(())
}

pub(crate) fn children_first(monitors: &mut [Monitor]) {
    let parents: HashMap<_, _> = monitors
        .iter()
        .filter(|monitor| matches!(monitor.kind, Kind::Group))
        .map(|monitor| ((monitor.org_id, monitor.id), monitor.parent))
        .collect();
    monitors.sort_by_cached_key(|monitor| {
        if !matches!(monitor.kind, Kind::Group) {
            return Reverse(MAX_GROUP_LEVELS + 1);
        }
        let mut depth = 1;
        let mut parent = monitor.parent;
        while let Some(id) = parent.filter(|_| depth < MAX_GROUP_LEVELS) {
            depth += 1;
            parent = parents.get(&(monitor.org_id, id)).copied().flatten();
        }
        Reverse(depth)
    });
}

#[derive(Default)]
pub(super) struct Groups {
    members: HashMap<(i64, i64), Member>,
    children: HashMap<(i64, i64), HashSet<i64>>,
}

struct Member {
    parent: Option<i64>,
    status: Option<Status>,
    events: Option<mpsc::UnboundedSender<Status>>,
}

impl Groups {
    pub fn validate(&self, monitor: &Monitor) -> Result<()> {
        if monitor.active && matches!(monitor.kind, Kind::Group) {
            let mut parents: HashMap<_, _> = self
                .members
                .iter()
                .filter(|((org, _), member)| *org == monitor.org_id && member.events.is_some())
                .map(|((_, id), member)| (*id, member.parent))
                .collect();
            parents.insert(monitor.id, monitor.parent);
            validate_groups(&parents)?;
        }
        Ok(())
    }

    pub fn insert(&mut self, monitor: &Monitor, status: Option<Status>, events: Option<mpsc::UnboundedSender<Status>>) {
        let org = monitor.org_id;
        let status = status.or_else(|| events.as_ref().map(|_| self.status(org, monitor.id)));
        let old_parent = self.unlink(org, monitor.id);
        self.members.insert(
            (org, monitor.id),
            Member {
                parent: monitor.parent,
                status,
                events,
            },
        );
        if let Some(parent) = monitor.parent {
            self.children.entry((org, parent)).or_default().insert(monitor.id);
            if status.is_some() {
                self.dispatch(org, parent);
            }
        }
        if let Some(parent) = old_parent.filter(|parent| Some(*parent) != monitor.parent) {
            self.dispatch(org, parent);
        }
    }

    pub fn remove(&mut self, org: i64, id: i64) {
        if let Some(parent) = self.unlink(org, id) {
            self.dispatch(org, parent);
        }
    }

    fn unlink(&mut self, org: i64, id: i64) -> Option<i64> {
        let parent = self.members.remove(&(org, id))?.parent?;
        if let Some(children) = self.children.get_mut(&(org, parent)) {
            children.remove(&id);
            if children.is_empty() {
                self.children.remove(&(org, parent));
            }
        }
        Some(parent)
    }

    pub fn record(&mut self, org: i64, id: i64, status: Status) {
        if let Some(member) = self.members.get_mut(&(org, id)) {
            member.status = Some(status);
            if let Some(parent) = member.parent {
                // Capture the aggregate at this child beat so a later recovery
                // cannot hide a DOWN event while the parent is writing.
                self.dispatch(org, parent);
            }
        }
    }

    fn dispatch(&self, org: i64, parent: i64) {
        if let Some(events) = self
            .members
            .get(&(org, parent))
            .and_then(|member| member.events.as_ref())
        {
            let _ = events.send(self.status(org, parent));
        }
    }

    fn status(&self, org: i64, parent: i64) -> Status {
        let Some(children) = self.children.get(&(org, parent)) else {
            return Status::Up;
        };
        let mut status = Status::Maintenance;
        for child in children {
            match self.members.get(&(org, *child)).and_then(|member| member.status) {
                Some(Status::Down) => return Status::Down,
                Some(Status::Pending) => status = Status::Pending,
                Some(Status::Maintenance) => {}
                _ if status == Status::Maintenance => status = Status::Up,
                _ => {}
            }
        }
        status
    }
}

impl<S: Sink> Task<S> {
    pub(super) async fn run_group(&mut self, mut events: mpsc::UnboundedReceiver<Status>) {
        let interval = Duration::from_secs(u64::from(self.monitor.timing.interval));
        let timer = sleep_until(Instant::now());
        tokio::pin!(timer);
        loop {
            let event = tokio::select! {
                biased;
                _ = &mut self.stop => break,
                event = events.recv() => {
                    let Some(status) = event else { break };
                    Some(status)
                },
                _ = &mut timer => None,
                _ = self.clock_changes.changed() => None,
            };
            let now = clock::now();
            let outcome = match self.in_maintenance(now).await {
                Ok(true) => Some(apply(&mut self.checkpoint.state, &self.monitor, None, true, now)),
                Ok(false) => {
                    let status = event.unwrap_or_else(|| {
                        self.groups
                            .lock()
                            .expect("group index mutex")
                            .status(self.monitor.org_id, self.monitor.id)
                    });
                    Some(beat::apply_group(
                        &mut self.checkpoint.state,
                        &self.monitor,
                        status,
                        now,
                    ))
                }
                Err(_) => {
                    tracing::warn!("maintenance lookup failed");
                    None
                }
            };
            if let Some((beat, notify, _)) = outcome {
                self.record(beat, notify, None).await;
            }
            if event.is_none() {
                self.clock_changes.borrow_and_update();
                timer.as_mut().reset(Instant::now() + interval);
            }
        }
    }
}
