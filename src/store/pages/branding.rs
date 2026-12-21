use crate::error::{Error, FieldError, Result};
use aws_lc_rs::digest::{digest, SHA256};
use image::{ImageFormat, ImageReader, Limits};
use serde::Deserialize;
use std::io::Cursor;

const MAX_DIMENSION: u32 = 2048;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Branding {
    pub logo: Option<String>,
    pub favicon: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrandingKind {
    Logo,
    Favicon,
}

impl BrandingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Logo => "logo",
            Self::Favicon => "favicon",
        }
    }

    pub fn byte_limit(self) -> usize {
        match self {
            Self::Logo => 512 * 1024,
            Self::Favicon => 128 * 1024,
        }
    }

    pub fn asset_path(self, hash: &str) -> String {
        format!("branding/{}/{hash}", self.as_str())
    }

    pub(crate) fn invalid(self, code: &'static str) -> Error {
        Error::Validation(vec![FieldError {
            field: self.as_str(),
            code,
        }])
    }
}

pub struct BrandingImage {
    pub(super) hash: String,
    pub(super) content_type: &'static str,
    pub(super) bytes: Vec<u8>,
}

impl BrandingImage {
    pub fn validate(kind: BrandingKind, bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() > kind.byte_limit() {
            return Err(kind.invalid("too_large"));
        }
        let invalid = || kind.invalid("image_format");
        let format = image::guess_format(&bytes).map_err(|_| invalid())?;
        let content_type = match format {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::WebP => "image/webp",
            _ => return Err(invalid()),
        };
        let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_DIMENSION);
        limits.max_image_height = Some(MAX_DIMENSION);
        limits.max_alloc = Some(40 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().map_err(|error| match error {
            image::ImageError::Limits(_) => kind.invalid("image_dimensions"),
            _ => invalid(),
        })?;
        let hash = crate::s3_auth::hex(digest(&SHA256, &bytes).as_ref());
        Ok(Self {
            hash,
            content_type,
            bytes,
        })
    }
}
