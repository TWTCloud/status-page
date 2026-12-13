//! One immutable file per beat and one atomic checkpoint. A committed append
//! is discoverable by its sequence name. A committed removal is recoverable
//! from the checkpoint even if power is lost before its files are unlinked.
use aws_lc_rs::digest::{digest, SHA256};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use status_page::collector_contract::{
    AckOutcome, BatchAck, BeatEnvelope, HeartbeatBatch, QueueTelemetry, ReplayCompletion, MAX_BATCH_BEATS,
    MAX_BATCH_BYTES, MAX_QUEUE_BYTES, REPLAY_HORIZON_S,
};
use status_page::error::{Error, Result};
use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const STORAGE: Error = Error::Code("agent spool I/O failed");
const CORRUPT: Error = Error::Code("invalid agent spool data");
const CHECKPOINT: &str = "checkpoint";
const CHECKPOINT_TEMP: &str = "checkpoint.tmp";
const BEAT_TEMP: &str = "beat.tmp";
const MAX_CHECKPOINT_BYTES: usize = 1024;
const MAX_RECORD_BYTES: usize = 1024;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    origin_sha256: [u8; 32],
    collector_id: i64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    id: Uuid,
    high: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u8,
    identity: Identity,
    head: u64,
    dropped: u32,
    replay: Option<Replay>,
}

struct Record {
    seq: u64,
    observed_at: i64,
    bytes: u64,
    wire_bytes: usize,
}

pub(crate) struct Pending {
    pub(crate) batch: HeartbeatBatch,
    through: Option<u64>,
}

pub(crate) struct Spool {
    dir: PathBuf,
    directory: File,
    // Keep this inode (and its advisory lock) for the lifetime of the queue.
    _lock: File,
    checkpoint: Option<Checkpoint>,
    records: VecDeque<Record>,
    times: BTreeSet<(i64, u64)>,
    bytes: u64,
    cap: u64,
    block: u64,
}

impl Spool {
    pub(crate) fn check_origin(&self, origin: &str) -> Result<()> {
        if self
            .checkpoint
            .as_ref()
            .is_some_and(|state| state.identity.origin_sha256 != origin_digest(origin))
        {
            return Err(Error::Code("agent spool identity mismatch"));
        }
        Ok(())
    }

    pub(crate) fn open(dir: &Path, cap: u32) -> Result<Self> {
        make_dir(dir)?;
        let directory = File::open(dir).map_err(|_| STORAGE)?;
        let lock = writable(&dir.join("lock"), false)?;
        lock.try_lock().map_err(|err| match err {
            TryLockError::WouldBlock => Error::Code("agent spool already in use"),
            TryLockError::Error(_) => STORAGE,
        })?;
        let block = directory.metadata().map_err(|_| STORAGE)?.blksize().max(512);
        // Reserve directory and lock metadata plus both copies of the
        // checkpoint. A beat temp uses the allocation budget of the new beat
        // before any data is written and is renamed in place.
        let bytes = 4 * block + 2 * rounded(MAX_CHECKPOINT_BYTES, block);
        let cap = u64::from(cap.min(MAX_QUEUE_BYTES));
        if bytes > cap {
            return Err(Error::Code("agent spool capacity too small"));
        }

        let checkpoint = match fs::symlink_metadata(dir.join(CHECKPOINT)) {
            Ok(_) => Some(read_json::<Checkpoint>(&dir.join(CHECKPOINT), MAX_CHECKPOINT_BYTES)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(STORAGE),
        };
        if checkpoint.as_ref().is_some_and(|state| {
            state.version != 1
                || state.head == 0
                || state.identity.collector_id <= 0
                || state
                    .replay
                    .is_some_and(|replay| replay.id.is_nil() || replay.high == 0)
        }) {
            return Err(CORRUPT);
        }

        let mut spool = Self {
            dir: dir.to_owned(),
            directory,
            _lock: lock,
            checkpoint,
            records: VecDeque::new(),
            times: BTreeSet::new(),
            bytes,
            cap,
            block,
        };
        spool.recover()?;
        Ok(spool)
    }

    fn recover(&mut self) -> Result<()> {
        let mut records = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|_| STORAGE)? {
            let entry = entry.map_err(|_| STORAGE)?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if matches!(name, BEAT_TEMP | CHECKPOINT_TEMP) {
                fs::remove_file(entry.path()).map_err(|_| STORAGE)?;
                continue;
            }
            let Some(sequence) = name.strip_suffix(".beat") else {
                continue;
            };
            let seq: u64 = sequence.parse().map_err(|_| CORRUPT)?;
            if name != record_name(seq) {
                return Err(CORRUPT);
            }
            let state = self.checkpoint.as_ref().ok_or(CORRUPT)?;
            if seq < state.head {
                fs::remove_file(entry.path()).map_err(|_| STORAGE)?;
                continue;
            }
            records.push(seq);
        }
        records.sort_unstable();
        for seq in records {
            if seq != self.next_sequence()? {
                return Err(CORRUPT);
            }
            let bytes = read_bounded(&self.dir.join(record_name(seq)), MAX_RECORD_BYTES)?;
            let beat = decode_beat(&bytes)?;
            self.push_record(seq, beat.observed_at, bytes.len());
        }
        self.directory.sync_all().map_err(|_| STORAGE)
    }

    pub(crate) fn bind(&mut self, origin: &str, collector_id: i64) -> Result<()> {
        if collector_id <= 0 {
            return Err(Error::Code("invalid agent collector identity"));
        }
        let identity = Identity {
            origin_sha256: origin_digest(origin),
            collector_id,
        };
        match &self.checkpoint {
            Some(state) if state.identity == identity => Ok(()),
            Some(_) => Err(Error::Code("agent spool identity mismatch")),
            None => self.save(Checkpoint {
                version: 1,
                identity,
                head: 1,
                dropped: 0,
                replay: None,
            }),
        }
    }

    pub(crate) fn append(&mut self, beat: BeatEnvelope, now: i64) -> Result<()> {
        if self.checkpoint.is_none() {
            return Err(Error::Code("agent spool is unbound"));
        }
        if !beat.admissible_at(beat.observed_at) {
            return Err(CORRUPT);
        }
        let bytes = serde_json::to_vec(&beat).map_err(|_| CORRUPT)?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(CORRUPT);
        }
        let cost = self.record_cost(bytes.len());
        let expired = expired(beat.observed_at, now);
        self.prune(now, if expired { 0 } else { cost })?;
        if self.bytes + cost > self.cap || expired {
            let mut state = self.checkpoint.clone().ok_or(CORRUPT)?;
            state.dropped = state.dropped.saturating_add(1);
            return self.save(state);
        }
        let seq = self.next_sequence()?;
        // Reserve the next head value for a committed removal of this record.
        seq.checked_add(1).ok_or(CORRUPT)?;
        self.atomic_write(BEAT_TEMP, &record_name(seq), &bytes)?;
        self.push_record(seq, beat.observed_at, bytes.len());
        Ok(())
    }

    pub(crate) fn begin_replay(&mut self, now: i64) -> Result<bool> {
        self.prune(now, 0)?;
        let mut state = self.checkpoint.clone().ok_or(CORRUPT)?;
        if let (None, Some(record)) = (state.replay, self.records.back()) {
            state.replay = Some(Replay {
                id: Uuid::new_v4(),
                high: record.seq,
            });
            self.save(state)?;
        }
        Ok(self.checkpoint.as_ref().is_some_and(|state| state.replay.is_some()))
    }

    pub(crate) fn prepare(&mut self, now: i64, contact_only: bool) -> Result<Pending> {
        self.prune(now, 0)?;
        let replay = self
            .checkpoint
            .as_ref()
            .and_then(|state| state.replay)
            .filter(|_| !contact_only);
        let completion = replay
            .filter(|replay| self.records.front().is_none_or(|record| record.seq > replay.high))
            .map(|replay| ReplayCompletion { id: replay.id });
        let mut batch = HeartbeatBatch {
            sent_at: now,
            queue: QueueTelemetry {
                bytes: self.bytes as u32,
                pending: self.records.len() as u32,
                oldest_observed_at: self.times.first().map(|(at, _)| *at),
                dropped_total: self.checkpoint.as_ref().map_or(0, |state| state.dropped),
            },
            replay_id: replay.map(|episode| episode.id),
            replay_complete: completion,
            beats: Vec::new(),
        };
        let mut through = None;
        if !contact_only && completion.is_none() {
            let mut wire_bytes = serde_json::to_vec(&batch).map_err(|_| CORRUPT)?.len();
            let high = replay.map_or(u64::MAX, |episode| episode.high);
            for record in self.records.iter().take(MAX_BATCH_BEATS) {
                // Add a separator for each record, conservatively including the first.
                wire_bytes += record.wire_bytes + 1;
                if record.seq > high || wire_bytes > MAX_BATCH_BYTES {
                    break;
                }
                let bytes = read_bounded(&self.dir.join(record_name(record.seq)), MAX_RECORD_BYTES)?;
                if bytes.len() != record.wire_bytes {
                    return Err(CORRUPT);
                }
                batch.beats.push(decode_beat(&bytes)?);
                through = Some(record.seq);
            }
        }
        Ok(Pending { batch, through })
    }

    pub(crate) fn apply(&mut self, sent: &Pending, ack: BatchAck) -> Result<bool> {
        // The protocol guarantees complete, ordered terminal results. Try the
        // same head again if a response violates that contract.
        if ack.results.len() != sent.batch.beats.len()
            || !ack
                .results
                .iter()
                .zip(&sent.batch.beats)
                .all(|(ack, beat)| ack.uuid == beat.uuid())
        {
            return Ok(false);
        }
        match (sent.batch.replay_complete, ack.replay) {
            (None, None) => {}
            (Some(marker), Some(ack)) if marker.id == ack.id && ack.outcome != AckOutcome::Refused => {
                let mut state = self.checkpoint.clone().ok_or(CORRUPT)?;
                if state.replay.is_none_or(|episode| episode.id != marker.id) {
                    return Ok(false);
                }
                state.replay = None;
                self.save(state)?;
            }
            _ => return Ok(false),
        }
        if let Some(through) = sent.through {
            let count = self.records.iter().take_while(|record| record.seq <= through).count();
            self.remove_prefix(count, false)?;
        }
        Ok(true)
    }

    pub(crate) fn prune(&mut self, now: i64, reserve: u64) -> Result<()> {
        // A wall clock adjustment can make timestamps non-monotonic. Evict
        // the FIFO prefix through the last expired record, then meet the cap.
        let expired_through = self
            .times
            .iter()
            .take_while(|(at, _)| expired(*at, now))
            .map(|(_, seq)| *seq)
            .max()
            .unwrap_or(0);
        let mut bytes = self.bytes;
        let mut count = 0;
        for record in &self.records {
            if record.seq > expired_through && bytes + reserve <= self.cap {
                break;
            }
            bytes -= record.bytes;
            count += 1;
        }
        self.remove_prefix(count, true)
    }

    fn remove_prefix(&mut self, count: usize, lost: bool) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let mut state = self.checkpoint.clone().ok_or(CORRUPT)?;
        state.head = self.records[count - 1].seq.checked_add(1).ok_or(CORRUPT)?;
        if lost {
            state.dropped = state.dropped.saturating_add(count as u32);
        }
        self.save(state)?;
        for _ in 0..count {
            let record = self.records.pop_front().ok_or(CORRUPT)?;
            fs::remove_file(self.dir.join(record_name(record.seq))).map_err(|_| STORAGE)?;
            self.times.remove(&(record.observed_at, record.seq));
            self.bytes -= record.bytes;
        }
        self.directory.sync_all().map_err(|_| STORAGE)
    }

    fn next_sequence(&self) -> Result<u64> {
        match self.records.back() {
            Some(record) => record.seq.checked_add(1).ok_or(CORRUPT),
            None => Ok(self.checkpoint.as_ref().ok_or(CORRUPT)?.head),
        }
    }

    fn record_cost(&self, len: usize) -> u64 {
        // Round payload to a filesystem block and budget inode and directory
        // entry overhead separately. Queue telemetry uses the same budget.
        rounded(len, self.block) + 512
    }

    fn push_record(&mut self, seq: u64, observed_at: i64, wire_bytes: usize) {
        let bytes = self.record_cost(wire_bytes);
        self.records.push_back(Record {
            seq,
            observed_at,
            bytes,
            wire_bytes,
        });
        self.times.insert((observed_at, seq));
        self.bytes += bytes;
    }

    fn save(&mut self, state: Checkpoint) -> Result<()> {
        let bytes = serde_json::to_vec(&state).map_err(|_| CORRUPT)?;
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(CORRUPT);
        }
        self.atomic_write(CHECKPOINT_TEMP, CHECKPOINT, &bytes)?;
        self.checkpoint = Some(state);
        Ok(())
    }

    fn atomic_write(&self, temp: &str, dest: &str, bytes: &[u8]) -> Result<()> {
        let path = self.dir.join(temp);
        let mut file = writable(&path, true)?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| STORAGE)?;
        fs::rename(path, self.dir.join(dest)).map_err(|_| STORAGE)?;
        self.directory.sync_all().map_err(|_| STORAGE)
    }
}

fn expired(observed_at: i64, now: i64) -> bool {
    now.saturating_sub(observed_at) > REPLAY_HORIZON_S as i64
}

fn origin_digest(origin: &str) -> [u8; 32] {
    digest(&SHA256, origin.as_bytes())
        .as_ref()
        .try_into()
        .expect("SHA-256 size")
}

fn rounded(bytes: usize, block: u64) -> u64 {
    (bytes as u64).div_ceil(block) * block
}

fn record_name(seq: u64) -> String {
    format!("{seq:020}.beat")
}

fn make_dir(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let parent = dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    make_dir(parent)?;
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => File::open(parent).and_then(|dir| dir.sync_all()).map_err(|_| STORAGE),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        Err(_) => Err(STORAGE),
    }
}

fn writable(path: &Path, new: bool) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(!new)
        .create_new(new)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| STORAGE)
        .and_then(|file| {
            if file.metadata().map_err(|_| STORAGE)?.is_file() {
                Ok(file)
            } else {
                Err(CORRUPT)
            }
        })
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| STORAGE)?;
    if !file.metadata().map_err(|_| STORAGE)?.is_file() {
        return Err(CORRUPT);
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| STORAGE)?;
    if bytes.len() > limit {
        return Err(CORRUPT);
    }
    Ok(bytes)
}

fn read_json<T: DeserializeOwned>(path: &Path, limit: usize) -> Result<T> {
    serde_json::from_slice(&read_bounded(path, limit)?).map_err(|_| CORRUPT)
}

fn decode_beat(bytes: &[u8]) -> Result<BeatEnvelope> {
    let beat: BeatEnvelope = serde_json::from_slice(bytes).map_err(|_| CORRUPT)?;
    beat.admissible_at(beat.observed_at).then_some(beat).ok_or(CORRUPT)
}
