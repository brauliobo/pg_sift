//! Object store transport trait (`ObjectStore`), URI validator, in-memory
//! test/mock store (`InMemoryObjectStore`), and atomic local-directory store
//! (`LocalDirObjectStore`, `file://`) matching `src/col/f2/tier/io.c`.

use crate::wire::path_ok;
use crate::{TierError, TierResult};

/// Supported URI schemes for object storage backends.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TierScheme {
    File,
    S3,
    R2,
}

/// Parsed object store URI (`SiftTierUri` in `int.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TierUri {
    pub scheme: TierScheme,
    pub bucket: String,
    /// For `File`: absolute directory path; for `S3`/`R2`: prefix without leading/trailing `/`.
    pub path: String,
}

/// Parses and validates a `file://`, `s3://`, or `r2://` URI (`sift_tier_uri_parse`).
pub fn parse_uri(uri: &str) -> TierResult<TierUri> {
    if uri.is_empty() || uri.len() >= 480 {
        return Err(TierError::uri("the location is missing or too long"));
    }
    let (scheme, bucket, rest) = if let Some(r) = uri.strip_prefix("file://") {
        if !r.starts_with('/') {
            return Err(TierError::uri(
                "a file:// location is file:///absolute/directory",
            ));
        }
        (TierScheme::File, String::new(), r)
    } else if let Some(r) = uri
        .strip_prefix("s3://")
        .map(|s| (TierScheme::S3, s))
        .or_else(|| uri.strip_prefix("r2://").map(|s| (TierScheme::R2, s)))
    {
        let (scheme, after) = r;
        let (bkt, tail) = match after.find('/') {
            Some(pos) => (&after[..pos], &after[pos..]),
            None => (after, ""),
        };
        if bkt.len() < 3 || bkt.len() >= 64 {
            return Err(TierError::uri(
                "the location needs a bucket name of 3 to 63 characters",
            ));
        }
        if !bkt
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.'))
        {
            return Err(TierError::uri(
                "the bucket name has a character other than a-z, 0-9, '-' and '.'",
            ));
        }
        (scheme, bkt.to_owned(), tail)
    } else {
        return Err(TierError::uri(
            "the location must start with file://, s3:// or r2://",
        ));
    };

    if !path_ok(rest) {
        return Err(TierError::uri(
            "the location has a user, password, query, escape or a character other than letters, digits and . _ - /, or has '..' or '//'",
        ));
    }

    let mut path = rest.to_owned();
    while path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    if scheme != TierScheme::File && path.starts_with('/') {
        path.remove(0);
    }
    Ok(TierUri {
        scheme,
        bucket,
        path,
    })
}

/// One page of keys returned by `ObjectStore::list_prefix`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListPage {
    pub keys: Vec<String>,
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// InMemoryObjectStore
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// LocalDirObjectStore (`file://` backend matching `src/col/f2/tier/io.c`)
// ---------------------------------------------------------------------------
