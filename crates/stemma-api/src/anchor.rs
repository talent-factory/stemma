//! The anchor of an entry of the operation log (ADR-011, ADR-018).

use std::fmt;
use std::str::FromStr;

use stemma_core::oplog::EntryHash;

/// An entry and the hash that it had when `op verify` printed it (ADR-011). Its text is
/// `<number>:<hash>`, which `op verify` prints and `--anchor` reads.
#[derive(Debug, Clone, Copy)]
pub struct Anchor {
    /// The number of the entry.
    pub number: u64,
    /// The hash of the entry.
    pub hash: EntryHash,
}

impl fmt::Display for Anchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.number, self.hash)
    }
}

impl FromStr for Anchor {
    type Err = String;

    /// Reads the canonical form only, as `Display` writes it.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (number, hash) = text
            .split_once(':')
            .ok_or_else(|| "expected `<number>:<hash>`, such as `12:b3:…`".to_owned())?;
        let number = number
            .parse::<u64>()
            .ok()
            // The canonical form only: no sign, no leading zero, and not 0.
            .filter(|parsed| *parsed >= 1 && parsed.to_string() == number)
            .ok_or_else(|| format!("`{number}` is not the number of an entry"))?;
        let hash = EntryHash::from_str(hash).map_err(|error| format!("invalid hash: {error}"))?;
        Ok(Self { number, hash })
    }
}
