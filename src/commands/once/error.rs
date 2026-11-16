use std::{error::Error, fmt};

use crate::error::ContextError;

#[derive(Debug)]
pub enum OnceError {
    Docker(String),
    InvalidNamespace(String),
    InvalidMetadata(String),
    ApplicationNotFound(String),
    HostConflict(String),
    ServerProtected,
    ApplicationNotRunning(String),
    ReservedEnvironment(String),
    CommandExit(i32),
    Io(String),
    InvalidBackup(String),
    Context(ContextError),
}

impl fmt::Display for OnceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Docker(message) => write!(formatter, "Docker: {message}"),
            Self::InvalidNamespace(name) => write!(
                formatter,
                "invalid namespace {name:?}: use lowercase letters, digits, and hyphens, starting with a letter or digit"
            ),
            Self::InvalidMetadata(message) => write!(formatter, "invalid Once metadata: {message}"),
            Self::ApplicationNotFound(host) => {
                write!(formatter, "no application found at host {host:?}")
            }
            Self::HostConflict(host) => write!(formatter, "hostname already in use: {host}"),
            Self::ServerProtected => write!(
                formatter,
                "the server app cannot be controlled through its own API"
            ),
            Self::ApplicationNotRunning(host) => {
                write!(formatter, "application at host {host:?} is not running")
            }
            Self::ReservedEnvironment(name) => write!(
                formatter,
                "environment variable {name} is managed by Ino and cannot be set"
            ),
            Self::CommandExit(code) => write!(formatter, "command exited with status {code}"),
            Self::Io(message) => write!(formatter, "I/O: {message}"),
            Self::InvalidBackup(message) => write!(formatter, "invalid backup archive: {message}"),
            Self::Context(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for OnceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Context(error) => Some(error),
            _ => None,
        }
    }
}

impl OnceError {
    pub fn context<E>(context: impl Into<String>, source: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        Self::Context(ContextError::new(context, source))
    }

    pub fn exit_code(&self) -> Option<i32> {
        match self {
            Self::CommandExit(code) => Some(*code),
            _ => None,
        }
    }
}

impl From<bollard::errors::Error> for OnceError {
    fn from(error: bollard::errors::Error) -> Self {
        Self::Docker(error.to_string())
    }
}

impl From<serde_json::Error> for OnceError {
    fn from(error: serde_json::Error) -> Self {
        Self::InvalidMetadata(error.to_string())
    }
}

impl From<std::io::Error> for OnceError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}
