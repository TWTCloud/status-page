use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, MongodbSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &MongodbSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &MongodbSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
