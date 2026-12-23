use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// The 7-Zip library could not be loaded or is missing an export.
    Library(String),
    Io(std::io::Error),
    Unsupported,
    PasswordRequired,
    WrongPassword,
    Cancelled,
    Engine(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Library(m) => write!(f, "Bloom's archive library failed to load: {m}"),
            Error::Io(e) => write!(f, "{e}"),
            Error::Unsupported => f.write_str("This file isn't an archive Bloom can open, or it is damaged."),
            Error::PasswordRequired => f.write_str("This archive needs a password."),
            Error::WrongPassword => f.write_str("That password didn't work."),
            Error::Cancelled => f.write_str("Cancelled."),
            Error::Engine(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}
