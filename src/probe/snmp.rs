use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, SnmpSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &SnmpSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &SnmpSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
