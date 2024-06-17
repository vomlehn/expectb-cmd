// Errors returned by the parser
use thiserror::Error;

#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum ParserError {
    #[error("Parse failed")]
    ParseFailed,
}
