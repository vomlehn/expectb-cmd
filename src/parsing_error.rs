// Errors used internally by the parser
use thiserror::Error;

#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum ParsingError {
    // We got an error, but can continue without any recovery action
    #[error("Continue without recovery`")]
    NoRecovery,

    // We got an error, we can give up parsing or attempt to recover. Not
    // produced yet, but handled by the Commands rule for when error recovery
    // is added.
    #[allow(dead_code)]
    #[error("Recovery needed")]
    RecoveryNeeded,
}

