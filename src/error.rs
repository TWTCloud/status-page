use std::fmt;

/// Display-safe errors. Library diagnostics may contain input or credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    NotFound,
    Code(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "not found",
            Self::Code(code) => code,
        })
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Code("database operation failed")
    }
}

pub(crate) trait Context<T> {
    fn or_code(self, code: &'static str) -> Result<T>;
}

impl<T, E> Context<T> for std::result::Result<T, E> {
    fn or_code(self, code: &'static str) -> Result<T> {
        self.map_err(|_| Error::Code(code))
    }
}
