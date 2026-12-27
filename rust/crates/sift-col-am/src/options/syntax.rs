#![forbid(unsafe_code)]

//! Sub-parsers and syntax validators for structured `sift_col` reloptions.

use sift_col_api::ident_take;
use sift_host::SiftError;

use super::{CompressionAlgo, CompressionPolicy};

/// Parses `compression` reloption (`'auto; col=zstd:9'`).
pub fn parse_compression_policy(value: &str) -> Result<CompressionPolicy, SiftError> {
    let mut policy = CompressionPolicy::default();
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(policy);
    }
    let mut seen_default = false;
    for part in trimmed.split(';') {
        let entry = part.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some((col, algo_str)) = entry.split_once('=') {
            let (col_name, rest) = ident_take(col, "=")?;
            if col_name.is_empty() || !rest.is_empty() {
                return Err(SiftError::InvalidParam {
                    msg: format!("invalid compression option \"{value}\": empty column name"),
                });
            }
            policy
                .per_column
                .push((col_name, CompressionAlgo::parse(algo_str)?));
        } else {
            if seen_default {
                return Err(SiftError::InvalidParam {
                    msg: format!("invalid compression option \"{value}\": duplicate default"),
                });
            }
            seen_default = true;
            policy.default = CompressionAlgo::parse(entry)?;
        }
    }
    Ok(policy)
}
