use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, WebSocketUpgradeSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &WebSocketUpgradeSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &WebSocketUpgradeSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
