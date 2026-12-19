use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    Zstd(String),
    Hash {
        what: String,
        expected: String,
        found: String,
    },
    Schema {
        path: PathBuf,
        found: String,
        expected: String,
    },
    Refused(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io { path, source } => write!(out, "{}: {source}", path.display()),
            Error::Json { path, source } => write!(out, "{}: {source}", path.display()),
            Error::Zstd(message) => write!(out, "zstd: {message}"),
            Error::Hash {
                what,
                expected,
                found,
            } => {
                write!(out, "{what}: hash {found}, expected {expected}")
            }
            Error::Schema {
                path,
                found,
                expected,
            } => write!(
                out,
                "{}: schema is {found:?}, this build reads {expected:?}",
                path.display()
            ),
            Error::Refused(message) => write!(out, "{message}"),
        }
    }
}

impl std::error::Error for Error {}

/// Attach a path to an I/O or JSON failure. Used as `.map_err(|e| at(path, e))`.
pub fn at<E>(path: &std::path::Path, source: E) -> Error
where
    Error: From<(PathBuf, E)>,
{
    Error::from((path.to_path_buf(), source))
}

impl From<(PathBuf, std::io::Error)> for Error {
    fn from((path, source): (PathBuf, std::io::Error)) -> Self {
        Error::Io { path, source }
    }
}

impl From<(PathBuf, serde_json::Error)> for Error {
    fn from((path, source): (PathBuf, serde_json::Error)) -> Self {
        Error::Json { path, source }
    }
}
