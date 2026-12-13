use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, MqttSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &MqttSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &MqttSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
