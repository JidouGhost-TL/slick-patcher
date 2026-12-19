//! SHA-256 helpers. Identity in both patchers comes from hashes, so hashing
//! has one spelling here rather than one per project.

use std::path::Path;

use sha2::{Digest, Sha256};

use crate::{error::at, Error, Result};

pub fn of_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Hash a file without loading it whole.
pub fn of_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).map_err(|e| at(path, e))?;
    of_reader(&mut file).map_err(|e| at(path, e))
}

/// Hash an open handle. Callers that keep reading from the handle afterwards
/// hash and use the same bytes with no reopen window in between.
pub fn of_reader(reader: &mut impl std::io::Read) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(reader, &mut hash)?;
    Ok(hex(&hash.finalize()))
}

/// Require `path` to hash to `expected`. The one gate that stops a delta being
/// applied to the wrong source, which zstd will otherwise do and exit zero.
pub fn require(path: &Path, expected: &str, what: &str) -> Result<()> {
    let found = of_file(path)?;
    if found != expected {
        return Err(Error::Hash {
            what: what.to_string(),
            expected: expected.to_string(),
            found,
        });
    }
    Ok(())
}

fn hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
    }
    out
}
