use super::{stats::Bucket, Sink};
use crate::clock::{self, DAY};
use crate::error::Result;
use std::time::Duration;

pub const BATCH_SIZE: usize = 1_000;

#[derive(Debug, Clone, Copy)]
pub enum Cutoff {
    Heartbeats(i64),
    Stats(Bucket, i64),
}

pub async fn prune(sink: &impl Sink, now: i64, keep_data_days: u16) -> Result<()> {
    let cutoffs = [Cutoff::Heartbeats(now - i64::from(keep_data_days) * DAY)]
        .into_iter()
        .chain(Bucket::ALL.map(|bucket| Cutoff::Stats(bucket, now - bucket.retention_seconds())));
    for cutoff in cutoffs {
        while sink.prune_batch(cutoff).await? == BATCH_SIZE {
            tokio::task::yield_now().await;
        }
    }
    Ok(())
}

pub async fn run(sink: impl Sink, keep_data_days: u16) {
    loop {
        tokio::time::sleep(Duration::from_secs(3_600)).await;
        if let Err(error) = prune(&sink, clock::now(), keep_data_days).await {
            tracing::warn!(%error, "retention sweep failed");
        }
    }
}
