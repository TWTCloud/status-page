use super::{apply, Sink, Task};
use crate::clock;
use crate::error::Error;
use crate::probe::ProbeResult;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep_until, Instant};
use uuid::Uuid;

pub struct PushGrant {
    pub(crate) org_id: i64,
    pub(crate) monitor_id: i64,
    pub(crate) fingerprint: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub enum PushError {
    Unauthorized,
    NotFound,
    RateLimited,
    Storage(Error),
}

pub(super) struct PushRequest {
    pub grant: PushGrant,
    pub result: ProbeResult,
    pub reply: oneshot::Sender<Result<(), PushError>>,
    pub received_at: Instant,
}

impl<S: Sink> Task<S> {
    pub(super) async fn run_push(&mut self, mut pushes: mpsc::Receiver<PushRequest>) {
        let interval = Duration::from_secs(u64::from(self.monitor.timing.interval));
        let now = clock::now();
        let age = self
            .checkpoint
            .last_beat_at
            .map_or(0, |time| now.saturating_sub(time).max(0) as u64);
        let remaining = interval.saturating_sub(Duration::from_secs(age));
        let mut wall_deadline = now + remaining.as_secs() as i64;
        let timer = sleep_until(Instant::now() + remaining);
        tokio::pin!(timer);

        loop {
            tokio::select! {
                biased;
                _ = &mut self.stop => break,
                _ = &mut timer => {}
                _ = self.clock_changes.changed() => {
                    if clock::now() < wall_deadline {
                        continue;
                    }
                }
                request = pushes.recv() => {
                    let Some(request) = request else { break };
                    if !self.accept_push(request).await {
                        continue;
                    }
                    wall_deadline = clock::now() + interval.as_secs() as i64;
                    timer.as_mut().reset(Instant::now() + interval);
                    self.clock_changes.borrow_and_update();
                    continue;
                }
            }

            let now = clock::now();
            match self.in_maintenance(now).await {
                Ok(in_maintenance) => {
                    let (beat, notify, _) = apply(&mut self.checkpoint.state, &self.monitor, None, in_maintenance, now);
                    self.record(beat, notify, None).await;
                }
                Err(_) => tracing::warn!("maintenance lookup failed"),
            }
            wall_deadline = clock::now() + interval.as_secs() as i64;
            timer.as_mut().reset(Instant::now() + interval);
            self.clock_changes.borrow_and_update();
        }
    }

    async fn accept_push(&mut self, request: PushRequest) -> bool {
        if self
            .checkpoint
            .last_push
            .is_some_and(|last| request.received_at.saturating_duration_since(last) < Duration::from_secs(1))
        {
            let _ = request.reply.send(Err(PushError::RateLimited));
            return false;
        }
        let now = clock::now();
        let in_maintenance = match self.in_maintenance(now).await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!("maintenance lookup failed");
                let _ = request.reply.send(Err(PushError::Storage(error)));
                return false;
            }
        };
        let mut state = self.checkpoint.state.clone();
        let (mut beat, notify, _) = apply(&mut state, &self.monitor, Some(request.result), in_maintenance, now);
        beat.uuid = Uuid::new_v4();
        let (status, time) = (beat.status, beat.time);
        let result = self.sink.record_push(beat, notify, request.grant).await;
        let accepted = matches!(result, Ok(()) | Err(PushError::Storage(_)));
        if accepted {
            self.checkpoint.state = state;
            self.checkpoint.last_push = Some(request.received_at);
            self.publish(status, time);
            if let Err(PushError::Storage(error)) = &result {
                tracing::warn!(monitor_id = self.monitor.id, %error, "heartbeat write failed");
            }
        }
        let _ = request.reply.send(result);
        accepted
    }
}
