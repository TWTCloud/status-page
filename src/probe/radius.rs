use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, RadiusSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &RadiusSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &RadiusSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
