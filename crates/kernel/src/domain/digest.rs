use sha2::{Digest, Sha256};

/// Lowercase SHA-256 without a prefix, for contracts that carry the algorithm separately.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Billium's `sha256:<lowercase hex>` over the supplied bytes. For JSON, pass JCS bytes.
pub fn sha256_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(bytes))
}
