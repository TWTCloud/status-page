use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, RedisSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &RedisSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &RedisSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
