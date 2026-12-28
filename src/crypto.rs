use crate::error::{Context, Result};
use crate::files;
use aws_lc_rs::aead::{Aad, Nonce, RandomizedNonceKey, AES_256_GCM, NONCE_LEN};
use aws_lc_rs::hmac;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize, Serializer};
use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

/// An instance key, loaded from exactly 32 raw bytes in a private file.
#[derive(Clone)]
pub struct Key {
    sealing: Arc<RandomizedNonceKey>,
    digests: hmac::Key,
}

impl Key {
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        let derived = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, bytes), b"twt-status digests v1");
        Self {
            sealing: Arc::new(RandomizedNonceKey::new(&AES_256_GCM, bytes).expect("fixed-size AES-256 key")),
            digests: hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref()),
        }
    }

    /// Finds a sealed value again without opening every one. Useless to somebody without the key.
    pub(crate) fn digest(&self, purpose: &str, value: &str) -> [u8; 32] {
        let tag = hmac::sign(&self.digests, format!("{purpose}\0{value}").as_bytes());
        tag.as_ref().try_into().expect("a SHA-256 tag has 32 bytes")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut bytes = Zeroizing::new(Vec::new());
        files::open_private(path, false)?
            .take(33)
            .read_to_end(&mut bytes)
            .or_code("cannot read instance key")?;
        let key = bytes
            .as_slice()
            .try_into()
            .or_code("instance key must contain 32 raw bytes")?;
        Ok(Self::from_bytes(key))
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct Secret(String);

impl Secret {
    pub fn new(plain: impl Into<String>) -> Self {
        Self(plain.into())
    }

    /// Access plaintext for an operation that needs the secret.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut marker = serializer.serialize_struct("Secret", 1)?;
        marker.serialize_field("set", &true)?;
        marker.end()
    }
}

pub fn seal(key: &Key, plain: &str) -> Vec<u8> {
    seal_with_aad(key, plain, &[]).expect("AES-256-GCM sealing failed")
}

pub fn open(key: &Key, sealed: &[u8]) -> Result<Secret> {
    open_with_aad(key, sealed, &[])
}

pub(crate) fn seal_with_aad(key: &Key, plain: &str, aad: &[u8]) -> Result<Vec<u8>> {
    let mut buffer = Zeroizing::new(plain.as_bytes().to_vec());
    let nonce = key
        .sealing
        .seal_in_place_append_tag(Aad::from(aad), &mut *buffer)
        .or_code("cannot seal secret")?;
    let mut sealed = Vec::with_capacity(NONCE_LEN + buffer.len());
    sealed.extend_from_slice(nonce.as_ref());
    sealed.extend_from_slice(&buffer);
    Ok(sealed)
}

pub(crate) fn open_with_aad(key: &Key, sealed: &[u8], aad: &[u8]) -> Result<Secret> {
    let (nonce, ciphertext) = sealed
        .split_at_checked(NONCE_LEN)
        .ok_or(crate::error::Error::Code("invalid sealed secret"))?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).or_code("invalid sealed secret")?;
    let mut data = Zeroizing::new(ciphertext.to_vec());
    let plain = key
        .sealing
        .open_in_place(nonce, Aad::from(aad), &mut data)
        .or_code("cannot open sealed secret")?;
    let plain = std::str::from_utf8(plain).or_code("invalid sealed secret")?;
    Ok(Secret::new(plain))
}
