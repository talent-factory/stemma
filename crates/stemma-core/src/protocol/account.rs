//! The accounts of a hub (ADR-030): the error family `account-refused`.
//!
//! An account binds keys on a hub (ADR-024). Its requests are to lie below `<hub>/api/account/`
//! (ADR-030, decision 15), and a refusal of one of them is an `error account-refused` with the
//! line `refused <reason> <facts>` ([`Refused`]). The messages of the device flow and the reasons
//! come with the slice of the accounts (ADR-030, decisions 15 to 17).

use std::error::Error;
use std::fmt;

use super::{malformed, Malformed, ParseError};

/// Why a hub refuses a request of an account: the reason of an `error account-refused`
/// (ADR-030), which carries it on the line `refused <reason> <facts>`, with the status 403 unless
/// a reason names another.
///
/// This version knows no reason yet, so the type has no value: the reader of the error refuses
/// every line `refused` with [`Malformed::Refusal`], and nothing is written. The slice of the
/// accounts adds the reasons (ADR-030, decision 17).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refused {}

impl Refused {
    /// The word of the reason and its facts, as the line `refused` carries them.
    pub(super) fn encode(&self) -> (&'static str, String) {
        match *self {}
    }

    /// Reads the word of a reason and its facts of the line `line`.
    pub(super) fn parse(line: usize, reason: &str, facts: &str) -> Result<Self, ParseError> {
        let _ = (reason, facts);
        Err(malformed(line, Malformed::Refusal))
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {}
    }
}

impl Error for Refused {}
