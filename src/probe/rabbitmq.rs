use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, RabbitMqSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &RabbitMqSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &RabbitMqSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
