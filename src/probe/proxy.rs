use super::{Failure, HttpCheck, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, HttpSpec, ProxySpec};
use std::time::Duration;

pub const fn available() -> bool {
    false
}

pub fn validate(_spec: &ProxySpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub struct CheckSpec<'a> {
    pub http: &'a HttpSpec,
    pub proxy: &'a ProxySpec,
    pub extra: HttpCheck<'a>,
}

pub async fn check(_spec: CheckSpec<'_>, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}
