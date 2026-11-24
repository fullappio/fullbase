//! Compression of stored files for buckets that ask for it.
//!
//! The reference compresses the plaintext with `gzencode`, so gzip is the one
//! algorithm this deployment stores and serves. `zstd` would need a native
//! dependency that the Worker build does not carry, so the upload path answers
//! 501 for it, and a stored zstd object (only possible through an import) is
//! answered the same way instead of being served as raw bytes.

use std::io::{Read, Write};

use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};

pub(super) const NONE: &str = "none";
pub(super) const GZIP: &str = "gzip";

/// Whether this deployment can store and read the algorithm.
pub(super) fn supported(algorithm: &str) -> bool {
    matches!(algorithm, NONE | GZIP)
}

pub(super) fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes)?;
    encoder.finish()
}

pub(super) fn gunzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut decoded = Vec::new();
    MultiGzDecoder::new(bytes).read_to_end(&mut decoded)?;
    Ok(decoded)
}
