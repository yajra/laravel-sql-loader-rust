use std::{fmt, io, path::PathBuf};

/// Why a load could not be prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The input file is missing or unreadable.
    File(PathBuf, io::ErrorKind),
    /// No file matches a wildcard given to `with_headers`.
    NoMatch(String),
    /// `with_headers` was called without an input file.
    HeadersNeedFile,
    /// No table was given.
    NoTable,
    /// No input file or data was given.
    NoInput,
    /// The connection is not configured.
    Connection(String),
    /// The table name cannot be compiled.
    Table(String),
    /// The control file's disk is not local.
    RemoteDisk(String),
    /// `execute` has not finished.
    NotExecuted,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(path, io::ErrorKind::NotFound) => {
                write!(f, "file [{}] does not exist", path.display())
            }
            Self::File(path, error) => write!(f, "file [{}]: {error}", path.display()),
            Self::NoMatch(pattern) => write!(f, "no file matches [{pattern}]"),
            Self::HeadersNeedFile => f.write_str("with_headers needs an input file"),
            Self::NoTable => f.write_str("at least one table is required"),
            Self::NoInput => f.write_str("an input file is required"),
            Self::Connection(name) => write!(f, "connection [{name}] is not configured"),
            Self::Table(name) => write!(f, "invalid table [{name}]"),
            Self::RemoteDisk(name) => {
                write!(f, "the control file needs a local disk, not [{name}]")
            }
            Self::NotExecuted => f.write_str("run execute first"),
        }
    }
}

impl std::error::Error for Error {}

/// SQL*Loader could not start or timed out. The message hides the password
/// that Laravel's own process errors quote with the command.
#[derive(Debug)]
pub struct RunFailed {
    pub(crate) message: String,
    pub(crate) timed_out: bool,
    pub(crate) kind: Option<io::ErrorKind>,
}

impl RunFailed {
    pub fn timed_out(&self) -> bool {
        self.timed_out
    }
    /// Why the executable could not start.
    pub fn kind(&self) -> Option<io::ErrorKind> {
        self.kind
    }
}

impl fmt::Display for RunFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SQL*Loader failed: {}", self.message)
    }
}
impl std::error::Error for RunFailed {}
