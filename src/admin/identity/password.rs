use crate::crypto::Secret;
use crate::error::{invalid, Context, Result};
use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use std::io::Read;
use std::path::Path;
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

const MAX_BYTES: usize = 1024;
pub(crate) const MIN_CHARS: usize = 12;
const MEMORY_KIB: u32 = 19 * 1024;
const ITERATIONS: u32 = 2;
const LANES: u32 = 1;
const HASH_BYTES: usize = 32;
const SALT_BYTES: usize = 16;

// A syntactically valid PHC record of the same cost and size, used solely for
// missing, disabled and invalid stored accounts.
const DUMMY_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

// Bound Argon2 memory across authentication, reset, invitations and bootstrap.
static WORKERS: Semaphore = Semaphore::const_new(2);

fn argon2() -> Argon2<'static> {
    let params = Params::new(MEMORY_KIB, ITERATIONS, LANES, Some(HASH_BYTES)).expect("fixed Argon2 parameters");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

pub(super) async fn from_file(path: &Path) -> Result<Secret> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || read_file(&path))
        .await
        .or_code("password file worker failed")?
}

fn read_file(path: &Path) -> Result<Secret> {
    let mut text = Zeroizing::new(String::new());
    crate::files::open_private(path, false)?
        .take((MAX_BYTES + 3) as u64)
        .read_to_string(&mut text)
        .or_code("cannot read password file")?;
    let value = text.strip_suffix("\r\n").or_else(|| text.strip_suffix('\n')).unwrap_or(&text);
    validate(value)?;
    Ok(Secret::new(value))
}

fn validate(password: &str) -> Result<()> {
    if password.len() > MAX_BYTES || password.chars().take(MIN_CHARS).count() < MIN_CHARS {
        return Err(invalid("password"));
    }
    Ok(())
}

pub(super) async fn hash(password: Secret) -> Result<Secret> {
    validate(password.expose())?;
    let permit = WORKERS.acquire().await.or_code("password worker unavailable")?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut salt = [0; SALT_BYTES];
        aws_lc_rs::rand::fill(&mut salt).or_code("cannot generate password salt")?;
        let hash = argon2()
            .hash_password_with_salt(password.expose().as_bytes(), &salt)
            .or_code("cannot hash password")?;
        Ok(Secret::new(hash.to_string()))
    })
    .await
    .or_code("password worker failed")?
}

pub(super) async fn verify(password: Secret, stored: Option<Secret>) -> Result<bool> {
    if password.expose().len() > MAX_BYTES {
        return Ok(false);
    }
    let permit = WORKERS.acquire().await.or_code("password worker unavailable")?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        verify_with(stored.as_ref(), |hash| {
            argon2().verify_password(password.expose().as_bytes(), hash).is_ok()
        })
    })
    .await
    .or_code("password worker failed")
}

/// Whether the stored hash can ever verify. Accounts created through a provider have none.
pub(super) fn usable(stored: &Secret) -> bool {
    supported(stored.expose()).is_some()
}

fn supported(encoded: &str) -> Option<PasswordHash> {
    let hash = PasswordHash::new(encoded).ok()?;
    let params = Params::try_from(&hash).ok()?;
    (hash.algorithm == argon2::ARGON2ID_IDENT
        && hash.version == Some(u32::from(Version::V0x13))
        && hash.salt.as_ref()?.len() == SALT_BYTES
        && hash.hash.as_ref()?.len() == HASH_BYTES
        && params.m_cost() == MEMORY_KIB
        && params.t_cost() == ITERATIONS
        && params.p_cost() == LANES)
        .then_some(hash)
}

fn verify_with(stored: Option<&Secret>, verify: impl FnOnce(&PasswordHash) -> bool) -> bool {
    let stored = stored.and_then(|hash| supported(hash.expose()));
    let has_account = stored.is_some();
    let hash = stored.unwrap_or_else(|| supported(DUMMY_HASH).expect("fixed Argon2 PHC placeholder"));
    verify(&hash) && has_account
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn password_verification_does_the_same_work_for_missing_and_existing_accounts() {
        let hash = hash(Secret::new("fixture password")).await.unwrap();
        let unbounded = Secret::new(hash.expose().replace("m=19456", "m=262144"));
        for (stored, expected) in [(Some(&hash), true), (None, false), (Some(&unbounded), false)] {
            let mut work = 0;
            let valid = verify_with(stored, |candidate| {
                work += 1;
                let params = Params::try_from(candidate).unwrap();
                assert_eq!((params.m_cost(), params.t_cost(), params.p_cost()), (MEMORY_KIB, ITERATIONS, LANES));
                true
            });
            assert_eq!(work, 1);
            assert_eq!(valid, expected);
        }
    }
}
