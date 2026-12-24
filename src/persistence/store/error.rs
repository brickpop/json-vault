use crate::client::Failure;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    InvalidLimits,
    InvalidCredential,
    Unsupported,
    Binding,
    LimitExceeded,
    UnlockFailed,
    Damaged,
    RandomUnavailable,
    Stale,
    DisclosureDenied,
    Conflict,
    Busy,
    Io,
    UnsupportedStorage,
    InvalidInput,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PublishError {
    Rejected(Error),
    Unknown,
}
impl From<Error> for PublishError {
    fn from(e: Error) -> Self {
        Self::Rejected(e)
    }
}
impl From<Failure> for Error {
    fn from(e: Failure) -> Self {
        match e {
            Failure::InvalidLimits => Self::InvalidLimits,
            Failure::InvalidCredential => Self::InvalidCredential,
            Failure::Unsupported => Self::Unsupported,
            Failure::Binding => Self::Binding,
            Failure::LimitExceeded => Self::LimitExceeded,
            Failure::UnlockFailed => Self::UnlockFailed,
            Failure::Damaged => Self::Damaged,
            Failure::RandomUnavailable => Self::RandomUnavailable,
            Failure::Stale => Self::Stale,
            Failure::DisclosureDenied => Self::DisclosureDenied,
        }
    }
}
