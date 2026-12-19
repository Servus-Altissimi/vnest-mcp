use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Adb(String),
    Refused(String),
    Transport(String),
    Api { status: u16, message: String },
    Program(String),
    Unpaired,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Adb(e) => write!(f, "adb: {e}"),
            Error::Refused(e) => write!(f, "the forward to the app is gone: {e}"),
            Error::Transport(e) => write!(f, "the app did not answer: {e}"),
            Error::Api { status, message } => write!(f, "{message} (HTTP {status})"),
            Error::Program(e) => f.write_str(e),
            Error::Unpaired => f.write_str(
                "the phone's key is not the paired one: pair again with the code in Virtual Nest",
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for String {
    fn from(error: Error) -> Self {
        error.to_string()
    }
}
