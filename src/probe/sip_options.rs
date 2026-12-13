use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, SipOptionsSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &SipOptionsSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &SipOptionsSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
