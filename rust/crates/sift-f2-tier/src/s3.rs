//! Pure-Rust S3/R2 SigV4 request builder (`S3RequestBuilder`), response
//! validators/XML parsers, and pluggable `S3HttpTransport` / `S3ObjectStore`
//! bridge matching `src/col/f2/tier/s3.c`.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::store::ListPage;
use crate::wire::key_ok;
use crate::{TierError, TierResult, TierStatus};

/// AWS/R2 credentials. `Debug` redacts secret and session token.
#[derive(Clone, Eq, PartialEq)]
pub struct S3Credentials {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

impl core::fmt::Debug for S3Credentials {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("S3Credentials")
            .field("access_key", &self.access_key)
            .field("secret_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Configuration for building signed S3/R2 HTTP requests.
#[derive(Clone, Debug)]
pub struct S3Config {
    pub scheme: String,
    pub host: String,
    pub bucket: String,
    pub prefix: String,
    pub region: String,
    pub path_style: bool,
    pub credentials: S3Credentials,
}

impl S3Config {
    /// Parses an `http(s)://host[:port]` endpoint (`parse_endpoint` in `s3.c`).
    pub fn parse_endpoint(ep: &str) -> TierResult<(String, String)> {
        let Some((scheme, rest)) = ep.split_once("://") else {
            return Err(TierError::uri(
                "endpoint must start with http:// or https://",
            ));
        };
        if scheme != "http" && scheme != "https" {
            return Err(TierError::uri("endpoint scheme must be http or https"));
        }
        if rest.is_empty()
            || rest.len() >= 256
            || rest
                .bytes()
                .any(|b| matches!(b, b'/' | b'@' | b'?' | b'#' | b'%' | b' '))
        {
            return Err(TierError::uri(
                "endpoint host must be host[:port] without path, user, or query",
            ));
        }
        Ok((scheme.to_owned(), rest.to_owned()))
    }
}

/// Pure-Rust S3/R2 SigV4 request builder (`s3_prepare` in `s3.c`).
#[derive(Clone, Debug)]
pub struct S3RequestBuilder;

impl S3RequestBuilder {
    /// Formats a UNIX timestamp (seconds) as `YYYYMMDDTHHMMSSZ` (pure integer UTC).
    pub(crate) fn format_amz_date(unix_secs: u64) -> String {
        let days = (unix_secs / 86_400) as i64;
        let rem = unix_secs % 86_400;
        let hour = rem / 3600;
        let min = (rem % 3600) / 60;
        let sec = rem % 60;
        // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let mut y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        if m <= 2 {
            y += 1;
        }
        format!("{y:04}{m:02}{d:02}T{hour:02}{min:02}{sec:02}Z")
    }

    pub fn current_amz_date() -> String {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self::format_amz_date(secs)
    }
}

/// Returns true if an HTTP status is transient and safe to retry (`s3_retryable_status`).
#[inline]
pub const fn retryable_http_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

#[derive(Debug, Default)]
pub struct S3RangeResponse<'a> {
    pub status: i64,
    pub has_content_range: bool,
    pub bad_content_range: bool,
    pub cr_start: u64,
    pub cr_end: u64,
    pub content_length: u64,
    pub received: u64,
    pub key: &'a str,
    pub off: u64,
    pub len: u64,
}

impl S3RangeResponse<'_> {
    /// Validates parsed S3 Range GET HTTP response fields (`validate_range_response` in `s3.c`).
    pub fn validate(&self) -> TierResult<()> {
        let status = self.status;
        let cr_start = self.cr_start;
        let cr_end = self.cr_end;
        let content_length = self.content_length;
        let key = self.key;
        let off = self.off;
        let len = self.len;
        if status == 416 {
            return Err(TierError::corrupt(format!(
                "object {key} ends before byte {off}"
            )));
        }
        if status != 206 {
            let st = if status == 404 {
                TierStatus::NotFound
            } else {
                TierStatus::Io
            };
            return Err(TierError::new(
                st,
                format!("the GET of object {key}: the store answered HTTP {status}"),
            ));
        }
        if self.bad_content_range || !self.has_content_range {
            return Err(TierError::corrupt(format!(
                "the GET of object {key}: missing or invalid Content-Range header"
            )));
        }
        if cr_start != off || cr_end != off + len - 1 {
            return Err(TierError::corrupt(format!(
                "the GET of object {key}: Content-Range bytes {cr_start}-{cr_end} does not match requested {off}-{}",
                off + len - 1
            )));
        }
        if content_length != u64::MAX && content_length != len {
            return Err(TierError::corrupt(format!(
                "the GET of object {key}: Content-Length {content_length} does not match requested {len}"
            )));
        }
        if self.received != len {
            return Err(TierError::corrupt(format!(
                "object {key} ends before byte {}",
                off + self.received
            )));
        }
        Ok(())
    }
}

/// Parses an RFC 9110 `Content-Range: bytes start-end/total` (or `*` -> `u64::MAX`).
pub fn parse_content_range_full(header: &str) -> Option<(u64, u64, u64)> {
    let trimmed = header.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let bytes = trimmed.as_bytes();
    if bytes.len() < 6 || !bytes[..5].eq_ignore_ascii_case(b"bytes") {
        return None;
    }
    if !matches!(bytes[5], b' ' | b'\t') {
        return None;
    }
    let rest = trimmed[5..].trim_start_matches([' ', '\t']);
    let (span, total_s) = rest.split_once('/')?;
    let (s_str, e_str) = span.split_once('-')?;
    if !s_str.bytes().all(|b| b.is_ascii_digit())
        || !e_str.bytes().all(|b| b.is_ascii_digit())
        || s_str.is_empty()
        || e_str.is_empty()
    {
        return None;
    }
    let start: u64 = s_str.parse().ok()?;
    let end: u64 = e_str.parse().ok()?;
    let total = if total_s == "*" {
        u64::MAX
    } else {
        if total_s.is_empty() || !total_s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        total_s.parse().ok()?
    };
    if start > end || (total != u64::MAX && end >= total) {
        return None;
    }
    Some((start, end, total))
}

/// Unescapes the 5 standard XML character entities (`xml_unescape` in `s3.c`).
pub(crate) fn xml_unescape(s: &str) -> String {
    const ENTITIES: [(&str, char); 5] = [
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
        ("&apos;", '\''),
    ];
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        if let Some((after, ch)) = ENTITIES
            .iter()
            .find_map(|&(pat, ch)| rest.strip_prefix(pat).map(|a| (a, ch)))
        {
            out.push(ch);
            rest = after;
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

fn xml_next_tag<'a>(haystack: &'a str, tag: &str) -> Option<(String, &'a str)> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = haystack.find(&open)? + open.len();
    let after_open = &haystack[start..];
    let end = after_open.find(&close)?;
    let val = xml_unescape(&after_open[..end]);
    Some((val, &after_open[end + close.len()..]))
}

/// Parses an S3 `ListObjectsV2` XML response body into a `ListPage`.
pub fn parse_list_v2_xml(
    xml: &str,
    strip_prefix: &str,
    match_prefix: &str,
) -> TierResult<ListPage> {
    let truncated = xml.contains("<IsTruncated>true</IsTruncated>");
    let next_cursor = if truncated {
        let Some((tok, _)) = xml_next_tag(xml, "NextContinuationToken") else {
            return Err(TierError::io(
                "truncated listing names no continuation token",
            ));
        };
        if tok.is_empty() {
            return Err(TierError::io(
                "truncated listing has empty continuation token",
            ));
        }
        Some(tok)
    } else {
        None
    };

    let strip = if strip_prefix.is_empty() {
        String::new()
    } else {
        format!("{strip_prefix}/")
    };
    let mut keys = Vec::new();
    let mut cur = xml;
    while let Some((raw_key, rest)) = xml_next_tag(cur, "Key") {
        cur = rest;
        let rel = if strip.is_empty() {
            Some(raw_key.as_str())
        } else {
            raw_key.strip_prefix(&strip)
        };
        if let Some(k) = rel
            && k.starts_with(match_prefix)
            && key_ok(k)
        {
            keys.push(k.to_owned());
        }
    }
    Ok(ListPage { keys, next_cursor })
}

/// Extracts `<UploadId>` from an S3 InitiateMultipartUpload XML response.
pub fn parse_upload_id_xml(xml: &str) -> Option<String> {
    xml_next_tag(xml, "UploadId").map(|(id, _)| id)
}

/// Extracts `<ETag>` (stripped of surrounding quotes) from CompleteMultipartUpload XML.
pub fn parse_complete_etag_xml(xml: &str) -> Option<String> {
    xml_next_tag(xml, "ETag").map(|(v, _)| v.trim_matches('"').to_owned())
}
