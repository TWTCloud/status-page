use std::fmt;

/// Errors carry a fixed code (and a PostgreSQL SQLSTATE when there is one),
/// never the underlying message: those can contain host names, URIs or
/// credentials, and this text reaches journald and the health file.
#[derive(Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub sqlstate: Option<String>,
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn fail<T>(code: &'static str) -> Result<T> {
    Err(Error::new(code))
}

impl Error {
    pub fn new(code: &'static str) -> Self {
        Error { code, sqlstate: None }
    }

    pub fn database(error: &postgres::Error) -> Self {
        Error {
            code: "database",
            sqlstate: error.code().map(|c| c.code().to_owned()),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.sqlstate {
            Some(state) => write!(f, "{} (SQLSTATE {state})", self.code),
            None => f.write_str(self.code),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for Error {}

pub trait Context<T> {
    fn or_code(self, code: &'static str) -> Result<T>;
}

impl<T, E> Context<T> for std::result::Result<T, E> {
    fn or_code(self, code: &'static str) -> Result<T> {
        self.map_err(|_| Error::new(code))
    }
}

impl<T> Context<T> for Option<T> {
    fn or_code(self, code: &'static str) -> Result<T> {
        self.ok_or(Error::new(code))
    }
}
