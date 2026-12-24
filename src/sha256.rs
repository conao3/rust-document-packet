use std::{fmt, str::FromStr};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// A SHA-256 digest as 64 lowercase hexadecimal digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Sha256Hex(String);

impl Sha256Hex {
    /// Hashes `bytes`.
    pub fn digest(bytes: &[u8]) -> Self {
        Self(hex::encode(Sha256::digest(bytes)))
    }

    /// The 64 lowercase hexadecimal digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Sha256Hex {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Accepts digits in either case.
impl FromStr for Sha256Hex {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::target("must be a 64-digit hexadecimal SHA-256"));
        }
        Ok(Self(value.to_ascii_lowercase()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_either_case_and_rejects_other_text() {
        let digest = Sha256Hex::digest(b"abc");
        assert_eq!(
            digest.as_str().to_uppercase().parse::<Sha256Hex>().unwrap(),
            digest
        );
        for invalid in ["", "bad", &"g".repeat(64), &"0".repeat(63)] {
            assert!(invalid.parse::<Sha256Hex>().is_err(), "{invalid}");
        }
    }
}
