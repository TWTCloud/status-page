//! Organisation-scoped access policies and administration routes.

mod lookup;
mod members;
mod organisations;
mod roles;
mod tokens;
mod web;

pub use lookup::Access;
pub(crate) use lookup::{read_optional_role, read_role, require_current};
pub use members::accept_invitation;
pub(super) use members::INVITATION_LIFETIME;
pub(crate) use organisations::{prepare_initial_organisation, rename_initial_organisation};
pub(super) use organisations::{role_label, workspace_navigation};
pub use web::{openapi, routes};
pub(crate) use web::{openapi_responses, openapi_schemas};

use crate::crypto::Secret;
use crate::error::{Error, Result};
use crate::http::admin::ApiProblem;
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use zeroize::Zeroizing;

type CommandResult<T> = std::result::Result<T, ApiProblem>;

pub(crate) fn random_secret(prefix: &str) -> Result<Secret> {
    let mut entropy = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(entropy.as_mut())
        .map_err(|_| Error::Code("secure random unavailable"))?;
    let mut plaintext = String::with_capacity(prefix.len() + 43);
    plaintext.push_str(prefix);
    URL_SAFE_NO_PAD.encode_string(entropy.as_ref(), &mut plaintext);
    Ok(Secret::new(plaintext))
}
