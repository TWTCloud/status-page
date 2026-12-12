use super::{apply, beat, RemoteChild, Status, Task};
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Observation {
    Awaiting,
    Known(Status),
    NoData,
}

struct Member {
    parent: Option<i64>,
    observation: Observation,
    events: Option<mpsc::UnboundedSender<Option<Status>>>,
    remote: bool,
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

    pub fn insert(
        &mut self,
        monitor: &Monitor,
        status: Option<Status>,
        events: Option<mpsc::UnboundedSender<Option<Status>>>,
    ) {
        let org = monitor.org_id;
        let observation = if events.is_some() {
            match self.status(org, monitor.id) {
                Some(aggregate) => Observation::Known(status.unwrap_or(aggregate)),
                None => Observation::NoData,
            }
        } else {
            status.map_or(Observation::Awaiting, Observation::Known)
        };
        let old_parent = self.set(
            org,
            monitor.id,
            Member {
                parent: monitor.parent,
                observation,
                events,
                remote: false,
            },
        );
        if let Some(parent) = monitor.parent {
            if observation != Observation::Awaiting {
                self.dispatch(org, parent);
            }
        }
        if let Some(parent) = old_parent.filter(|parent| Some(*parent) != monitor.parent) {
            self.dispatch(org, parent);
        }
    }

    fn set(&mut self, org: i64, id: i64, member: Member) -> Option<i64> {
        let old_parent = self.unlink(org, id);
        if let Some(parent) = member.parent {
            self.children.entry((org, parent)).or_default().insert(id);
        }
        self.members.insert((org, id), member);
        old_parent
    }

    pub fn reconcile_remote(&mut self, org: i64, local: &HashSet<i64>, children: Vec<RemoteChild>, now: i64) {
        let desired: HashSet<_> = children.iter().map(|child| child.monitor_id).collect();
        let removed: Vec<_> = self
            .members
            .iter()
            .filter(|((owner, id), _)| *owner == org && !local.contains(id) && !desired.contains(id))
            .map(|((_, id), _)| *id)
            .collect();
        let mut previous = HashMap::new();
        for id in removed {
            if let Some(parent) = self.members[&(org, id)].parent {
                previous.entry(parent).or_insert_with(|| self.status(org, parent));
            }
            self.unlink(org, id);
        }
        for id in local {
            let Some(member) = self.members.get(&(org, *id)) else {
                continue;
            };
            if member.remote && member.observation != Observation::NoData {
                if let Some(parent) = member.parent {
                    previous.entry(parent).or_insert_with(|| self.status(org, parent));
                }
                self.members
                    .get_mut(&(org, *id))
                    .expect("registered member")
                    .observation = Observation::NoData;
            }
        }
        for child in children {
            let freshness = child.freshness_at(now);
            let observation = match freshness.observed {
                Some(status) if freshness.current => Observation::Known(status),
                _ => Observation::NoData,
            };
            if let Some(member) = self.members.get(&(org, child.monitor_id)) {
                if member.remote && member.parent == Some(child.parent) && member.observation == observation {
                    continue;
                }
                if let Some(parent) = member.parent {
                    previous.entry(parent).or_insert_with(|| self.status(org, parent));
                }
            }
            previous
                .entry(child.parent)
                .or_insert_with(|| self.status(org, child.parent));
            self.set(
                org,
                child.monitor_id,
                Member {
                    parent: Some(child.parent),
                    observation,
                    events: None,
                    remote: true,
                },
            );
        }
        for (parent, before) in previous {
            if self.status(org, parent) != before {
                self.dispatch(org, parent);
            }
        }
    }

    pub fn observation(&self, org: i64, id: i64) -> Option<Status> {
        self.members.get(&(org, id))?.events.as_ref()?;
        self.status(org, id)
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

    pub fn record(&mut self, org: i64, id: i64, observation: Observation) {
        if let Some(member) = self.members.get_mut(&(org, id)) {
            if observation == Observation::NoData && member.observation == observation {
                return;
            }
            member.observation = observation;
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

    fn status(&self, org: i64, parent: i64) -> Option<Status> {
        let Some(children) = self.children.get(&(org, parent)) else {
            return Some(Status::Up);
        };
        let mut status = Status::Maintenance;
        let mut missing = false;
        for child in children {
            match self.members.get(&(org, *child)).map(|member| member.observation) {
                Some(Observation::Known(Status::Down)) => return Some(Status::Down),
                Some(Observation::Known(Status::Pending)) => status = Status::Pending,
                Some(Observation::Known(Status::Maintenance)) => {}
                Some(Observation::NoData) => missing = true,
                _ if status == Status::Maintenance => status = Status::Up,
                _ => {}
            }
        }
        (!missing).then_some(status)
    }
}

impl Task {
    pub(super) async fn run_group(&mut self, mut events: mpsc::UnboundedReceiver<Option<Status>>) {
        let groups = self.groups.clone().expect("a group runs on the server");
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
                        groups
                            .lock()
                            .expect("group index mutex")
                            .status(self.monitor.org_id, self.monitor.id)
                    });
                    if let Some(status) = status {
                        Some(beat::apply_group(
                            &mut self.checkpoint.state,
                            &self.monitor,
                            status,
                            now,
                        ))
                    } else {
                        // No service observation means no synthetic beat or statistics.
                        self.checkpoint.observed = None;
                        groups.lock().expect("group index mutex").record(
                            self.monitor.org_id,
                            self.monitor.id,
                            Observation::NoData,
                        );
                        None
                    }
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
