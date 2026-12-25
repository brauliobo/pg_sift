//! Pure-Rust AWS Signature Version 4 (`AWS4-HMAC-SHA256`) signer for S3 and R2
//! matching `src/col/f2/tier/sigv4.c`. Secrets enter the HMAC key schedule and
//! are never emitted in outputs or errors.

use crate::crypto::{hex_encode, hmac_sha256, sha256_hex, zeroize_bytes};
use crate::{TierError, TierResult};

const ALGORITHM: &str = "AWS4-HMAC-SHA256";

/// One HTTP header participating in AWS SigV4 signing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SigHeader<'a> {
    pub name: &'a str,
    pub value: &'a str,
}

/// Inputs to AWS Signature Version 4 signing.
#[derive(Clone, Debug)]
pub struct SigV4Input<'a> {
    pub method: &'a str,
    /// Path already RFC 3986 encoded once (with slashes preserved).
    pub canon_uri: &'a str,
    /// Canonical query string (already encoded and sorted), or `""`.
    pub canon_query: &'a str,
    /// Signed headers (must include at least `host` and `x-amz-date`).
    pub headers: &'a [SigHeader<'a>],
    /// Lowercase 64-hex SHA-256 of payload, or `"UNSIGNED-PAYLOAD"`.
    pub payload_hash: &'a str,
    /// ISO-8601 basic UTC timestamp `YYYYMMDDTHHMMSSZ`.
    pub amz_date: &'a str,
    pub region: &'a str,
    pub service: &'a str,
    pub access_key: &'a str,
    pub secret_key: &'a str,
}

/// Resulting SigV4 artifacts and `Authorization` header value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SigV4Output {
    pub canonical_request: String,
    pub signed_headers: String,
    pub credential_scope: String,
    pub string_to_sign: String,
    pub signature: String,
    pub authorization: String,
}

/// RFC 3986 percent-encoding for a URI path (`keep_slash = true`) or a query
/// component (`keep_slash = false`), matching `sift_sigv4_uri_encode`.
pub fn uri_encode(input: &str, keep_slash: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let plain = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && b == b'/');
        if plain {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[(b >> 4) as usize]));
            out.push(char::from(HEX[(b & 0x0f) as usize]));
        }
    }
    out
}

/// Encodes and lexicographically sorts `(key, value)` query parameters per AWS
/// SigV4 specification (sorted by encoded name, then encoded value).
pub fn canonicalize_query(params: &[(&str, &str)]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let mut encoded: Vec<(String, String)> = params
        .iter()
        .map(|&(k, v)| (uri_encode(k, false), uri_encode(v, false)))
        .collect();
    encoded.sort();
    let mut out = String::new();
    for (i, (k, v)) in encoded.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
    out
}

/// Parses an unencoded query string (`k1=v1&k2=v2`, or bare `uploads`) and
/// returns its canonical AWS SigV4 form.
pub fn canonicalize_query_str(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let params: Vec<(&str, &str)> = raw
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((k, v)) => (k, v),
            None => (part, ""),
        })
        .collect();
    canonicalize_query(&params)
}

/// Trims leading/trailing spaces & tabs and collapses internal runs of spaces
/// or tabs to a single space (`add_trimmed` in `sigv4.c`).
fn trim_collapse_ws(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut gap = false;
    let mut any = false;
    for ch in value.chars() {
        if ch == ' ' || ch == '\t' {
            gap = true;
        } else {
            if gap && any {
                out.push(' ');
            }
            out.push(ch);
            gap = false;
            any = true;
        }
    }
    out
}

fn validate_amz_date(date: &str) -> bool {
    let b = date.as_bytes();
    b.len() == 16
        && b[8] == b'T'
        && b[15] == b'Z'
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[9..15].iter().all(u8::is_ascii_digit)
}

fn signing_key(secret_key: &str, date8: &str, region: &str, service: &str) -> [u8; 32] {
    let mut seed = Vec::with_capacity(4 + secret_key.len());
    seed.extend_from_slice(b"AWS4");
    seed.extend_from_slice(secret_key.as_bytes());
    let mut k_date = hmac_sha256(&seed, date8.as_bytes());
    zeroize_bytes(&mut seed);
    let mut k_region = hmac_sha256(&k_date, region.as_bytes());
    zeroize_bytes(&mut k_date);
    let mut k_service = hmac_sha256(&k_region, service.as_bytes());
    zeroize_bytes(&mut k_region);
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    zeroize_bytes(&mut k_service);
    k_signing
}

/// Computes an AWS Signature Version 4 signature and `Authorization` header.
pub fn sigv4_sign(input: &SigV4Input<'_>) -> TierResult<SigV4Output> {
    if input.method.is_empty()
        || input.canon_uri.is_empty()
        || input.payload_hash.is_empty()
        || input.region.is_empty()
        || input.service.is_empty()
        || input.access_key.is_empty()
        || input.secret_key.is_empty()
        || input.headers.is_empty()
        || !validate_amz_date(input.amz_date)
    {
        return Err(TierError::arg("the signing request is incomplete"));
    }

    let mut norm: Vec<(String, String)> = input
        .headers
        .iter()
        .map(|h| (h.name.to_ascii_lowercase(), trim_collapse_ws(h.value)))
        .collect();
    norm.sort_by(|a, b| a.0.cmp(&b.0));

    for pair in norm.windows(2) {
        if pair[0].0 == pair[1].0 {
            return Err(TierError::arg(format!(
                "header {} is signed twice",
                pair[1].0
            )));
        }
    }

    let mut canonical_request = String::new();
    canonical_request.push_str(input.method);
    canonical_request.push('\n');
    canonical_request.push_str(input.canon_uri);
    canonical_request.push('\n');
    canonical_request.push_str(input.canon_query);
    canonical_request.push('\n');

    let mut signed_headers = String::new();
    for (i, (name, value)) in norm.iter().enumerate() {
        canonical_request.push_str(name);
        canonical_request.push(':');
        canonical_request.push_str(value);
        canonical_request.push('\n');
        if i > 0 {
            signed_headers.push(';');
        }
        signed_headers.push_str(name);
    }
    canonical_request.push('\n');
    canonical_request.push_str(&signed_headers);
    canonical_request.push('\n');
    canonical_request.push_str(input.payload_hash);

    let date8 = &input.amz_date[..8];
    let credential_scope = format!("{date8}/{}/{}/aws4_request", input.region, input.service);
    let canon_hash = sha256_hex(canonical_request.as_bytes());
    let string_to_sign = format!(
        "{ALGORITHM}\n{}\n{credential_scope}\n{canon_hash}",
        input.amz_date
    );

    let mut key = signing_key(input.secret_key, date8, input.region, input.service);
    let sig_bytes = hmac_sha256(&key, string_to_sign.as_bytes());
    zeroize_bytes(&mut key);
    let signature = hex_encode(&sig_bytes);

    let authorization = format!(
        "{ALGORITHM} Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        input.access_key
    );

    Ok(SigV4Output {
        canonical_request,
        signed_headers,
        credential_scope,
        string_to_sign,
        signature,
        authorization,
    })
}
