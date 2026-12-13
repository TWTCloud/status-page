use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, PostgresSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &PostgresSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &PostgresSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
