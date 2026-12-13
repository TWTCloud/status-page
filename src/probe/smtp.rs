use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, SmtpSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &SmtpSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &SmtpSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
