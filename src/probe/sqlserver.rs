use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, SqlServerSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &SqlServerSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &SqlServerSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
