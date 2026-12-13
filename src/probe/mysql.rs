use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, MysqlSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &MysqlSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &MysqlSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
