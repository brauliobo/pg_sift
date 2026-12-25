//! Pure-Rust S3/R2 SigV4 request builder (`S3RequestBuilder`), response
//! validators/XML parsers, and pluggable `S3HttpTransport` / `S3ObjectStore`
//! bridge matching `src/col/f2/tier/s3.c`.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::crypto::{EMPTY_SHA256_HEX, sha256_hex};
use crate::sigv4::{SigHeader, SigV4Input, sigv4_sign, uri_encode};
use crate::store::{ListPage, ObjectInfo, ObjectStore};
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

/// A fully signed S3/R2 HTTP request ready for execution by `curl` or any HTTP client.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignedHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub payload_sha256: String,
}

/// Pure-Rust S3/R2 SigV4 request builder (`s3_prepare` in `s3.c`).
#[derive(Clone, Debug)]
pub struct S3RequestBuilder {
    cfg: S3Config,
}

impl S3RequestBuilder {
    pub fn new(cfg: S3Config) -> Self {
        Self { cfg }
    }

    pub fn config(&self) -> &S3Config {
        &self.cfg
    }

    /// Formats a UNIX timestamp (seconds) as `YYYYMMDDTHHMMSSZ` (pure integer UTC).
    pub fn format_amz_date(unix_secs: u64) -> String {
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

    fn build_signed(
        &self,
        method: &str,
        key: Option<&str>,
        canon_query: &str,
        range: Option<(u64, u64)>,
        payload_hash: &str,
        amz_date: &str,
    ) -> TierResult<SignedHttpRequest> {
        let mut raw = String::new();
        if self.cfg.path_style {
            raw.push('/');
            raw.push_str(&self.cfg.bucket);
        }
        if let Some(k) = key {
            if !key_ok(k) {
                return Err(TierError::arg(format!("{k} is not an object name")));
            }
            if !self.cfg.prefix.is_empty() {
                raw.push('/');
                raw.push_str(&self.cfg.prefix);
            }
            raw.push('/');
            raw.push_str(k);
        }
        let canon_uri = uri_encode(if raw.is_empty() { "/" } else { &raw }, true);
        let range_hdr = range.and_then(|(off, len)| {
            if len > 0 {
                Some(format!("bytes={off}-{}", off + len - 1))
            } else {
                None
            }
        });

        let mut sig_hdrs = Vec::with_capacity(5);
        sig_hdrs.push(SigHeader {
            name: "host",
            value: &self.cfg.host,
        });
        sig_hdrs.push(SigHeader {
            name: "x-amz-content-sha256",
            value: payload_hash,
        });
        sig_hdrs.push(SigHeader {
            name: "x-amz-date",
            value: amz_date,
        });
        if let Some(tok) = self.cfg.credentials.session_token.as_deref()
            && !tok.is_empty()
        {
            sig_hdrs.push(SigHeader {
                name: "x-amz-security-token",
                value: tok,
            });
        }
        if let Some(ref rv) = range_hdr {
            sig_hdrs.push(SigHeader {
                name: "range",
                value: rv,
            });
        }

        let signed = sigv4_sign(&SigV4Input {
            method,
            canon_uri: &canon_uri,
            canon_query,
            headers: &sig_hdrs,
            payload_hash,
            amz_date,
            region: &self.cfg.region,
            service: "s3",
            access_key: &self.cfg.credentials.access_key,
            secret_key: &self.cfg.credentials.secret_key,
        })?;

        let mut headers = Vec::with_capacity(sig_hdrs.len());
        headers.push(("Authorization".to_owned(), signed.authorization));
        for h in &sig_hdrs[1..] {
            headers.push((h.name.to_owned(), h.value.to_owned()));
        }
        let url = if canon_query.is_empty() {
            format!("{}://{}{}", self.cfg.scheme, self.cfg.host, canon_uri)
        } else {
            format!(
                "{}://{}{}?{canon_query}",
                self.cfg.scheme, self.cfg.host, canon_uri
            )
        };
        Ok(SignedHttpRequest {
            method: method.to_owned(),
            url,
            headers,
            payload_sha256: payload_hash.to_owned(),
        })
    }

    pub fn build_put(
        &self,
        key: &str,
        sha256_hex_in: &str,
        amz_date: &str,
    ) -> TierResult<SignedHttpRequest> {
        if sha256_hex_in.len() != 64 {
            return Err(TierError::arg("PUT digest must be 64 hex characters"));
        }
        self.build_signed("PUT", Some(key), "", None, sha256_hex_in, amz_date)
    }

    pub fn build_head(&self, key: &str, amz_date: &str) -> TierResult<SignedHttpRequest> {
        self.build_signed("HEAD", Some(key), "", None, EMPTY_SHA256_HEX, amz_date)
    }

    pub fn build_get_range(
        &self,
        key: &str,
        off: u64,
        len: u64,
        amz_date: &str,
    ) -> TierResult<SignedHttpRequest> {
        self.build_signed(
            "GET",
            Some(key),
            "",
            Some((off, len)),
            EMPTY_SHA256_HEX,
            amz_date,
        )
    }

    pub fn build_delete(&self, key: &str, amz_date: &str) -> TierResult<SignedHttpRequest> {
        self.build_signed("DELETE", Some(key), "", None, EMPTY_SHA256_HEX, amz_date)
    }

    pub fn build_list_v2(
        &self,
        prefix: &str,
        cursor: Option<&str>,
        max_keys: usize,
        amz_date: &str,
    ) -> TierResult<SignedHttpRequest> {
        let full = if self.cfg.prefix.is_empty() {
            prefix.to_owned()
        } else {
            format!("{}/{prefix}", self.cfg.prefix)
        };
        let enc_prefix = uri_encode(&full, false);
        let query = match cursor {
            Some(tok) => {
                let enc_tok = uri_encode(tok, false);
                format!(
                    "continuation-token={enc_tok}&list-type=2&max-keys={max_keys}&prefix={enc_prefix}"
                )
            }
            None => format!("list-type=2&max-keys={max_keys}&prefix={enc_prefix}"),
        };
        self.build_signed("GET", None, &query, None, EMPTY_SHA256_HEX, amz_date)
    }

    pub fn build_multipart_init(&self, key: &str, amz_date: &str) -> TierResult<SignedHttpRequest> {
        self.build_signed(
            "POST",
            Some(key),
            "uploads=",
            None,
            EMPTY_SHA256_HEX,
            amz_date,
        )
    }

    pub fn build_multipart_part(
        &self,
        key: &str,
        upload_id: &str,
        part_number: u32,
        part_sha256_hex: &str,
        amz_date: &str,
    ) -> TierResult<SignedHttpRequest> {
        let enc_id = uri_encode(upload_id, false);
        let query = format!("partNumber={part_number}&uploadId={enc_id}");
        self.build_signed("PUT", Some(key), &query, None, part_sha256_hex, amz_date)
    }

    pub fn build_multipart_complete(
        &self,
        key: &str,
        upload_id: &str,
        body_xml: &[u8],
        amz_date: &str,
    ) -> TierResult<SignedHttpRequest> {
        let enc_id = uri_encode(upload_id, false);
        let query = format!("uploadId={enc_id}");
        let hash = sha256_hex(body_xml);
        self.build_signed("POST", Some(key), &query, None, &hash, amz_date)
    }

    pub fn build_multipart_abort(
        &self,
        key: &str,
        upload_id: &str,
        amz_date: &str,
    ) -> TierResult<SignedHttpRequest> {
        let enc_id = uri_encode(upload_id, false);
        let query = format!("uploadId={enc_id}");
        self.build_signed(
            "DELETE",
            Some(key),
            &query,
            None,
            EMPTY_SHA256_HEX,
            amz_date,
        )
    }
}

/// HTTP response returned by an `S3HttpTransport`.
#[derive(Clone, Debug, Default)]
pub struct S3HttpResponse {
    pub status: u16,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub etag: Option<String>,
    pub body: Vec<u8>,
}

/// Pluggable HTTP transport for `S3ObjectStore` (e.g., host C `libcurl` bridge).
pub trait S3HttpTransport {
    fn execute(
        &self,
        req: &SignedHttpRequest,
        upload_body: Option<&[u8]>,
    ) -> TierResult<S3HttpResponse>;
}

/// Returns true if an HTTP status is transient and safe to retry (`s3_retryable_status`).
#[inline]
pub const fn retryable_http_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

/// Validates parsed S3 Range GET HTTP response fields (`validate_range_response` in `s3.c`).
#[allow(clippy::too_many_arguments)]
pub fn validate_range_fields(
    status: i64,
    has_content_range: bool,
    bad_content_range: bool,
    cr_start: u64,
    cr_end: u64,
    content_length: u64,
    received: u64,
    key: &str,
    off: u64,
    len: u64,
) -> TierResult<()> {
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
    if bad_content_range || !has_content_range {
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
    if received != len {
        return Err(TierError::corrupt(format!(
            "object {key} ends before byte {}",
            off + received
        )));
    }
    Ok(())
}

/// Validates an S3 Range GET HTTP response (`s3_validate_range_response` in `s3.c`).
pub fn validate_range_response(
    resp: &S3HttpResponse,
    key: &str,
    off: u64,
    len: u64,
) -> TierResult<()> {
    let parsed = resp
        .content_range
        .as_deref()
        .and_then(parse_content_range_full);
    let has_cr = resp.content_range.is_some();
    let bad_cr = has_cr && parsed.is_none();
    let (cr_start, cr_end) = parsed.map_or((0, 0), |(s, e, _)| (s, e));
    validate_range_fields(
        i64::from(resp.status),
        has_cr && !bad_cr,
        bad_cr,
        cr_start,
        cr_end,
        resp.content_length.unwrap_or(u64::MAX),
        resp.body.len() as u64,
        key,
        off,
        len,
    )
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
pub fn xml_unescape(s: &str) -> String {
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

/// `ObjectStore` implementation backed by `S3RequestBuilder` and an `S3HttpTransport`.
#[derive(Debug)]
pub struct S3ObjectStore<T: S3HttpTransport> {
    builder: S3RequestBuilder,
    transport: T,
}

impl<T: S3HttpTransport> S3ObjectStore<T> {
    pub fn new(cfg: S3Config, transport: T) -> Self {
        Self {
            builder: S3RequestBuilder::new(cfg),
            transport,
        }
    }

    pub fn builder(&self) -> &S3RequestBuilder {
        &self.builder
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    fn http_err(status: u16, what: &str, key: &str) -> TierError {
        let code = if status == 404 {
            TierStatus::NotFound
        } else {
            TierStatus::Io
        };
        TierError::new(
            code,
            format!("{what} of object {key}: the store answered HTTP {status}"),
        )
    }
}

impl<T: S3HttpTransport> ObjectStore for S3ObjectStore<T> {
    fn is_local(&self) -> bool {
        false
    }

    fn put(&self, key: &str, data: &[u8], sha256_hex_in: &str) -> TierResult<ObjectInfo> {
        let date = S3RequestBuilder::current_amz_date();
        let req = self.builder.build_put(key, sha256_hex_in, &date)?;
        let resp = self.transport.execute(&req, Some(data))?;
        if resp.status / 100 != 2 {
            return Err(Self::http_err(resp.status, "the PUT", key));
        }
        Ok(ObjectInfo {
            len: data.len() as u64,
            etag: resp.etag.unwrap_or_default().trim_matches('"').to_owned(),
        })
    }

    fn get_range(&self, key: &str, off: u64, len: u64) -> TierResult<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let date = S3RequestBuilder::current_amz_date();
        let req = self.builder.build_get_range(key, off, len, &date)?;
        let resp = self.transport.execute(&req, None)?;
        validate_range_response(&resp, key, off, len)?;
        Ok(resp.body)
    }

    fn head(&self, key: &str) -> TierResult<ObjectInfo> {
        let date = S3RequestBuilder::current_amz_date();
        let req = self.builder.build_head(key, &date)?;
        let resp = self.transport.execute(&req, None)?;
        let Some(len) = resp.content_length else {
            return Err(Self::http_err(resp.status, "the HEAD", key));
        };
        if resp.status / 100 != 2 {
            return Err(Self::http_err(resp.status, "the HEAD", key));
        }
        Ok(ObjectInfo {
            len,
            etag: resp.etag.unwrap_or_default().trim_matches('"').to_owned(),
        })
    }

    fn delete(&self, key: &str) -> TierResult<()> {
        let date = S3RequestBuilder::current_amz_date();
        let req = self.builder.build_delete(key, &date)?;
        let resp = self.transport.execute(&req, None)?;
        if resp.status / 100 == 2 || resp.status == 404 {
            Ok(())
        } else {
            Err(Self::http_err(resp.status, "the DELETE", key))
        }
    }

    fn list_prefix(
        &self,
        prefix: &str,
        cursor: Option<&str>,
        max_keys: usize,
    ) -> TierResult<ListPage> {
        let date = S3RequestBuilder::current_amz_date();
        let req = self
            .builder
            .build_list_v2(prefix, cursor, max_keys, &date)?;
        let resp = self.transport.execute(&req, None)?;
        if resp.status != 200 {
            return Err(Self::http_err(resp.status, "the listing", prefix));
        }
        let xml = String::from_utf8_lossy(&resp.body);
        parse_list_v2_xml(&xml, &self.builder.cfg.prefix, prefix)
    }
}
