use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, GrpcKeywordSpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &GrpcKeywordSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(_spec: &GrpcKeywordSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
