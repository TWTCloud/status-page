use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, KafkaProducerSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &KafkaProducerSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &KafkaProducerSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
