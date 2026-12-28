use crate::f2::storage::abi::{
    SIFT_TIER_ETAG_LEN, SIFT_TIER_FETCH_BATCH, sift_r3_tier_single_put_max,
};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_IO, SIFT_TIER_E_NO_CRED, SIFT_TIER_E_NOT_FOUND,
    SIFT_TIER_E_TOO_LARGE, SIFT_TIER_OK, SiftTierErrC, map_tier_status, write_tier_err,
};
use crate::f2::storage::tier::io::{CTierBackend, CTierObjInfo, CTierRangeGet};
use crate::f2::storage::tier::upload::cstr_str;
use core::ffi::{CStr, c_char, c_int, c_long, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::SiftErrBuf;
use sift_f2_tier::crypto::EMPTY_SHA256_HEX;
use sift_f2_tier::s3::{
    S3Config, S3RequestBuilder, ValidateRangeFieldsArgs, retryable_http_status,
    validate_range_fields,
};
use sift_f2_tier::sigv4::{SigHeader, SigV4Input, sigv4_sign, uri_encode};
use sift_f2_tier::wire::key_ok;
use sift_host::SiftError;
use std::ffi::CString;
use std::fs::File;
use std::io::{BufRead, BufReader};
/// C-ABI mirror of `SiftCurlReq` in `src/col/f2/tier/ffi.h` (200 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCurlReq {
    pub method: *const c_char,
    pub url: *const c_char,
    pub headers: *const *const c_char,
    pub nheaders: c_int,
    pub _pad0: u32,
    pub upload: *const c_void,
    pub cleanup: bool,
    pub _pad1: [u8; 7],
    pub dst: *mut c_char,
    pub dst_cap: u64,
    pub grow: *mut *mut c_char,
    pub grow_len: u64,
    pub status: c_long,
    pub received: u64,
    pub content_length: u64,
    pub has_content_range: bool,
    pub bad_content_range: bool,
    pub _pad2: [u8; 6],
    pub cr_start: u64,
    pub cr_end: u64,
    pub cr_total: u64,
    pub etag: [c_char; SIFT_TIER_ETAG_LEN],
}
const _: () = assert!(size_of::<CCurlReq>() == 200);
impl Default for CCurlReq {
    fn default() -> Self {
        Self {
            method: ptr::null(),
            url: ptr::null(),
            headers: ptr::null(),
            nheaders: 0,
            _pad0: 0,
            upload: ptr::null(),
            cleanup: false,
            _pad1: [0; 7],
            dst: ptr::null_mut(),
            dst_cap: 0,
            grow: ptr::null_mut(),
            grow_len: 0,
            status: 0,
            received: 0,
            content_length: u64::MAX,
            has_content_range: false,
            bad_content_range: false,
            _pad2: [0; 6],
            cr_start: 0,
            cr_end: 0,
            cr_total: u64::MAX,
            etag: [0; SIFT_TIER_ETAG_LEN],
        }
    }
}
pub type GetenvFn = unsafe extern "C" fn(name: *const c_char) -> *const c_char;
#[repr(C)]
#[derive(Debug)]
pub struct CS3Be {
    pub base: CTierBackend,
    pub curl: *mut c_void,
    pub getenv_fn: Option<GetenvFn>,
    pub path_style: bool,
    pub scheme: String,
    pub host: String,
    pub bucket: String,
    pub prefix: String,
    pub region: String,
    pub access: String,
    pub secret: String,
    pub token: String,
}
pub(crate) struct PreparedReq {
    _method: CString,
    _url: CString,
    _hdr_cstrs: Vec<CString>,
    hdr_ptrs: Vec<*const c_char>,
}
impl PreparedReq {
    pub(crate) fn apply_to(&self, r: &mut CCurlReq) {
        r.method = self._method.as_ptr();
        r.url = self._url.as_ptr();
        r.headers = self.hdr_ptrs.as_ptr();
        r.nheaders = self.hdr_ptrs.len() as i32;
    }
}
use crate::f2::storage::tier::policy::op_dispatch::sift_r3_tier_src_len;
use crate::f2::storage::tier::remote_api::{curl_perform_batch_status, curl_perform_status};
pub(crate) fn env_value(getenv_fn: Option<GetenvFn>, name: &str) -> Option<String> {
    if let Some(f) = getenv_fn {
        let cname = CString::new(name).ok()?;
        let p = unsafe { f(cname.as_ptr()) };
        if p.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(p) }.to_str().ok()?;
        return (!s.is_empty()).then(|| s.to_owned());
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}
fn load_credential(
    getenv_fn: Option<GetenvFn>,
    name: &str,
    cap: usize,
    err: *mut SiftTierErrC,
) -> Result<Option<String>, ()> {
    unsafe {
        if let Some(v) = env_value(getenv_fn, name) {
            if v.len() >= cap {
                {
                    let _ = write_tier_err(
                        err,
                        SIFT_TIER_E_NO_CRED,
                        &format!("{name} is longer than {} bytes", cap - 1),
                    );
                }
                return Err(());
            }
            return Ok(Some(v));
        }
        let fname = format!("{name}_FILE");
        let Some(path) = env_value(getenv_fn, &fname) else {
            return Ok(None);
        };
        let Ok(f) = File::open(&path) else {
            {
                let _ = write_tier_err(
                    err,
                    SIFT_TIER_E_NO_CRED,
                    &format!("the file named by {fname} cannot be read"),
                );
            }
            return Err(());
        };
        let mut reader = BufReader::new(f);
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => {
                {
                    let _ = write_tier_err(
                        err,
                        SIFT_TIER_E_NO_CRED,
                        &format!("the file named by {fname} cannot be read"),
                    );
                }
                return Err(());
            }
            Ok(_) => {}
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() >= cap {
            {
                let _ = write_tier_err(
                    err,
                    SIFT_TIER_E_NO_CRED,
                    &format!(
                        "the first line of the file named by {fname} is longer than {} bytes",
                        cap - 1
                    ),
                );
            }
            return Err(());
        }
        Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
    }
}
pub(crate) fn load_credentials_into(
    getenv_fn: Option<GetenvFn>,
    err: *mut SiftTierErrC,
) -> Option<(String, String, String)> {
    let Ok(Some(access)) = load_credential(getenv_fn, "AWS_ACCESS_KEY_ID", 128, err) else {
        if !err.is_null() && unsafe { (*err).code } == SIFT_TIER_OK {
            unsafe {
                let _ = write_tier_err(
                    err,
                    SIFT_TIER_E_NO_CRED,
                    "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (or their _FILE variants) are not set in the environment of the server",
                );
            }
        }
        return None;
    };
    let Ok(Some(secret)) = load_credential(getenv_fn, "AWS_SECRET_ACCESS_KEY", 128, err) else {
        if !err.is_null() && unsafe { (*err).code } == SIFT_TIER_OK {
            unsafe {
                let _ = write_tier_err(
                    err,
                    SIFT_TIER_E_NO_CRED,
                    "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (or their _FILE variants) are not set in the environment of the server",
                );
            }
        }
        return None;
    };
    let Ok(tok_opt) = load_credential(getenv_fn, "AWS_SESSION_TOKEN", 2048, err) else {
        return None;
    };
    Some((access, secret, tok_opt.unwrap_or_default()))
}
pub(crate) fn parse_endpoint(ep: &str) -> Option<(String, String)> {
    S3Config::parse_endpoint(ep).ok()
}
fn amz_now() -> String {
    S3RequestBuilder::current_amz_date()
}
pub(crate) struct S3PrepareArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) b: &'a0 CS3Be,
    pub(crate) method: &'a1 str,
    pub(crate) key: Option<&'a2 str>,
    pub(crate) query: &'a3 str,
    pub(crate) range_off: u64,
    pub(crate) range_len: u64,
    pub(crate) payload_hash: &'a4 str,
    pub(crate) err: *mut SiftTierErrC,
}
pub(crate) fn s3_prepare(
    S3PrepareArgs {
        b,
        method,
        key,
        query,
        range_off,
        range_len,
        payload_hash,
        err,
    }: S3PrepareArgs<'_, '_, '_, '_, '_>,
) -> Result<PreparedReq, c_int> {
    let mut raw = String::new();
    if b.path_style {
        raw.push('/');
        raw.push_str(&b.bucket);
    }
    if let Some(k) = key {
        if !b.prefix.is_empty() {
            raw.push('/');
            raw.push_str(&b.prefix);
        }
        raw.push('/');
        raw.push_str(k);
    }
    let raw_path = if raw.is_empty() { "/" } else { raw.as_str() };
    let uri = uri_encode(raw_path, true);
    if raw_path.len() >= 1100 || uri.len() >= 1400 {
        return Err(unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "the object name is too long") });
    }
    let date = amz_now();
    let range_s = if range_len > 0 {
        format!("bytes={range_off}-{}", range_off + range_len - 1)
    } else {
        String::new()
    };
    let mut hdrs: Vec<SigHeader<'_>> = vec![
        SigHeader {
            name: "host",
            value: &b.host,
        },
        SigHeader {
            name: "x-amz-content-sha256",
            value: payload_hash,
        },
        SigHeader {
            name: "x-amz-date",
            value: &date,
        },
    ];
    if !b.token.is_empty() {
        hdrs.push(SigHeader {
            name: "x-amz-security-token",
            value: &b.token,
        });
    }
    if range_len > 0 {
        hdrs.push(SigHeader {
            name: "range",
            value: &range_s,
        });
    }
    let sig_in = SigV4Input {
        method,
        canon_uri: &uri,
        canon_query: query,
        headers: &hdrs,
        payload_hash,
        amz_date: &date,
        region: &b.region,
        service: "s3",
        access_key: &b.access,
        secret_key: &b.secret,
    };
    let sig = match sigv4_sign(&sig_in) {
        Ok(s) => s,
        Err(e) => {
            return Err(unsafe { write_tier_err(err, map_tier_status(e.status), &e.msg) });
        }
    };
    let mut hdr_cstrs = Vec::with_capacity(hdrs.len());
    hdr_cstrs.push(
        CString::new(format!("Authorization: {}", sig.authorization))
            .unwrap_or_else(|_| CString::default()),
    );
    for h in &hdrs[1..] {
        hdr_cstrs.push(
            CString::new(format!("{}: {}", h.name, h.value)).unwrap_or_else(|_| CString::default()),
        );
    }
    let hdr_ptrs: Vec<*const c_char> = hdr_cstrs.iter().map(|s| s.as_ptr()).collect();
    let url_s = if query.is_empty() {
        format!("{}://{}{}", b.scheme, b.host, uri)
    } else {
        format!("{}://{}{}?{}", b.scheme, b.host, uri, query)
    };
    Ok(PreparedReq {
        _method: CString::new(method).unwrap_or_else(|_| CString::default()),
        _url: CString::new(url_s).unwrap_or_else(|_| CString::default()),
        _hdr_cstrs: hdr_cstrs,
        hdr_ptrs,
    })
}
pub(crate) fn reload_credentials(b: &mut CS3Be) -> bool {
    let mut ignored = SiftTierErrC::default();
    let Some((a, s, t)) = load_credentials_into(b.getenv_fn, &mut ignored) else {
        return false;
    };
    if a != b.access || s != b.secret || t != b.token {
        b.access = a;
        b.secret = s;
        b.token = t;
        true
    } else {
        false
    }
}
struct S3SendArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    b: &'a0 CS3Be,
    method: &'a1 str,
    key: Option<&'a2 str>,
    query: &'a3 str,
    off: u64,
    len: u64,
    payload_hash: &'a4 str,
    r: &'a5 mut CCurlReq,
    tier_err: *mut SiftTierErrC,
}
fn s3_send(
    S3SendArgs {
        b,
        method,
        key,
        query,
        off,
        len,
        payload_hash,
        r,
        tier_err,
    }: S3SendArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<c_int, SiftError> {
    let prep = match s3_prepare(S3PrepareArgs {
        b,
        method,
        key,
        query,
        range_off: off,
        range_len: len,
        payload_hash,
        err: tier_err,
    }) {
        Ok(p) => p,
        Err(rc) => return Ok(rc),
    };
    prep.apply_to(r);
    let mut rc = SIFT_TIER_OK;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        curl_perform_status(
            b.curl.cast(),
            core::ptr::from_mut(r).cast(),
            tier_err,
            &mut rc,
            &mut eb,
        )
    };
    r.headers = ptr::null();
    r.nheaders = 0;
    r.url = ptr::null();
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(rc)
}
pub(crate) struct S3RequestArgs<'a4, 'a5> {
    pub(crate) payload_hash: &'a4 str,
    pub(crate) r: &'a5 mut CCurlReq,
    pub(crate) tier_err: *mut SiftTierErrC,
}
pub(crate) fn s3_request(
    b: &mut CS3Be,
    method: &str,
    key: Option<&str>,
    query: &str,
    off: u64,
    len: u64,
    S3RequestArgs {
        payload_hash,
        r,
        tier_err,
    }: S3RequestArgs<'_, '_>,
) -> Result<c_int, SiftError> {
    let rc = s3_send(S3SendArgs {
        b,
        method,
        key,
        query,
        off,
        len,
        payload_hash,
        r,
        tier_err,
    })?;
    if rc == SIFT_TIER_OK && (r.status == 400 || r.status == 403) && reload_credentials(b) {
        return s3_send(S3SendArgs {
            b,
            method,
            key,
            query,
            off,
            len,
            payload_hash,
            r,
            tier_err,
        });
    }
    Ok(rc)
}
pub(crate) fn http_fail(r: &CCurlReq, err: *mut SiftTierErrC, what: &str, key: &str) -> c_int {
    let code = if r.status == 404 {
        SIFT_TIER_E_NOT_FOUND
    } else {
        SIFT_TIER_E_IO
    };
    unsafe {
        write_tier_err(
            err,
            code,
            &format!(
                "{what} of object {key}: the store answered HTTP {}",
                r.status
            ),
        )
    }
}
pub(crate) fn validate_range_response(
    r: &CCurlReq,
    key: &str,
    off: u64,
    len: u64,
    err: *mut SiftTierErrC,
) -> c_int {
    match validate_range_fields(ValidateRangeFieldsArgs {
        status: r.status,
        has_content_range: r.has_content_range,
        bad_content_range: r.bad_content_range,
        cr_start: r.cr_start,
        cr_end: r.cr_end,
        content_length: r.content_length,
        received: r.received,
        key,
        off,
        len,
    }) {
        Ok(()) => SIFT_TIER_OK,
        Err(e) => unsafe { write_tier_err(err, map_tier_status(e.status), &e.msg) },
    }
}
pub(crate) fn s3_get_impl(
    b: &mut CS3Be,
    key: &str,
    off: u64,
    len: u64,
    dst: *mut u8,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    if len == 0 {
        return Ok(SIFT_TIER_OK);
    }
    if !key_ok(key) {
        return Ok(unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_ARG,
                &format!("{key} is not an object name"),
            )
        });
    }
    let mut r = CCurlReq {
        dst: dst.cast::<c_char>(),
        dst_cap: len,
        ..CCurlReq::default()
    };
    let rc = s3_request(
        b,
        "GET",
        Some(key),
        "",
        off,
        len,
        S3RequestArgs {
            payload_hash: EMPTY_SHA256_HEX,
            r: &mut r,
            tier_err,
        },
    )?;
    if rc != SIFT_TIER_OK {
        return Ok(rc);
    }
    Ok(validate_range_response(&r, key, off, len, tier_err))
}
/* ---- S3 Backend Vtable Entrypoints ---- */
pub(crate) unsafe fn sift_rs_s3_put(
    be: *mut CTierBackend,
    key: *const c_char,
    src: *const u8,
    sha256_hex: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let b = &mut *be.cast::<CS3Be>();
        let ks = cstr_str(key);
        let hs = cstr_str(sha256_hex);
        if !key_ok(ks) || hs.len() != 64 {
            rc_out.write(write_tier_err(
                tier_err,
                SIFT_TIER_E_ARG,
                &format!("{ks} is not an object name or its digest is not SHA-256"),
            ));
            return Ok(());
        }
        let (slen, max_put) = (
            sift_r3_tier_src_len(src.cast()),
            sift_r3_tier_single_put_max(),
        );
        if slen > max_put {
            rc_out.write(write_tier_err(
                tier_err,
                SIFT_TIER_E_TOO_LARGE,
                "the object is larger than one PUT",
            ));
            return Ok(());
        }
        let mut r = CCurlReq {
            upload: src.cast(),
            ..CCurlReq::default()
        };
        let mut rc = s3_request(
            b,
            "PUT",
            Some(ks),
            "",
            0,
            0,
            S3RequestArgs {
                payload_hash: hs,
                r: &mut r,
                tier_err,
            },
        )?;
        if rc == SIFT_TIER_OK && r.status / 100 != 2 {
            rc = http_fail(&r, tier_err, "the PUT", ks);
        }
        if rc == SIFT_TIER_OK {
            (*info).len = slen;
            (*info).etag = r.etag;
        }
        rc_out.write(rc);
        Ok(())
    }
}
fn s3_simple_key_op<'a>(
    be: *mut CTierBackend,
    key: *const c_char,
    method: &str,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<Option<(c_int, CCurlReq, &'a str)>, SiftError> {
    unsafe {
        let b = &mut *be.cast::<CS3Be>();
        let ks = cstr_str(key);
        if !key_ok(ks) {
            rc_out.write(write_tier_err(
                tier_err,
                SIFT_TIER_E_ARG,
                &format!("{ks} is not an object name"),
            ));
            return Ok(None);
        }
        let mut r = CCurlReq::default();
        let rc = s3_request(
            b,
            method,
            Some(ks),
            "",
            0,
            0,
            S3RequestArgs {
                payload_hash: EMPTY_SHA256_HEX,
                r: &mut r,
                tier_err,
            },
        )?;
        Ok(Some((rc, r, ks)))
    }
}
pub(crate) unsafe fn sift_rs_s3_head(
    be: *mut CTierBackend,
    key: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let Some((mut rc, r, ks)) = s3_simple_key_op(be, key, "HEAD", tier_err, rc_out)? else {
            return Ok(());
        };
        if rc == SIFT_TIER_OK && (r.status / 100 != 2 || r.content_length == u64::MAX) {
            rc = http_fail(&r, tier_err, "the HEAD", ks);
        }
        if rc == SIFT_TIER_OK {
            (*info).len = r.content_length;
            (*info).etag = r.etag;
        }
        rc_out.write(rc);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_s3_get(
    be: *mut CTierBackend,
    key: *const c_char,
    off: u64,
    len: u64,
    dst: *mut u8,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<(), SiftError> {
    let b = unsafe { &mut *be.cast::<CS3Be>() };
    let rc = s3_get_impl(b, cstr_str(key), off, len, dst, tier_err)?;
    unsafe { rc_out.write(rc) };
    Ok(())
}
pub(crate) unsafe fn sift_rs_s3_get_batch(
    be: *mut CTierBackend,
    gets: *const CTierRangeGet,
    n: c_int,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let b = &mut *be.cast::<CS3Be>();
        if n < 0 || (n as usize) > SIFT_TIER_FETCH_BATCH {
            rc_out.write(write_tier_err(
                tier_err,
                SIFT_TIER_E_ARG,
                &format!("{n} ranges in one batch, at most {SIFT_TIER_FETCH_BATCH}"),
            ));
            return Ok(());
        }
        let nu = n as usize;
        if nu == 0 {
            rc_out.write(SIFT_TIER_OK);
            return Ok(());
        }
        let items = slice::from_raw_parts(gets, nu);
        let mut reqs = [CCurlReq::default(); SIFT_TIER_FETCH_BATCH];
        let mut preps: Vec<PreparedReq> = Vec::with_capacity(nu);
        for (i, g) in items.iter().enumerate() {
            let ks = cstr_str(g.key);
            if !key_ok(ks) {
                rc_out.write(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_ARG,
                    &format!("{ks} is not an object name"),
                ));
                return Ok(());
            }
            if g.len == 0 {
                rc_out.write(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_ARG,
                    &format!("an empty range of {ks}"),
                ));
                return Ok(());
            }
            reqs[i].dst = g.dst.cast::<c_char>();
            reqs[i].dst_cap = g.len;
            match s3_prepare(S3PrepareArgs {
                b,
                method: "GET",
                key: Some(ks),
                query: "",
                range_off: g.off,
                range_len: g.len,
                payload_hash: EMPTY_SHA256_HEX,
                err: tier_err,
            }) {
                Ok(p) => preps.push(p),
                Err(rc) => {
                    rc_out.write(rc);
                    return Ok(());
                }
            }
        }
        for (i, p) in preps.iter().enumerate() {
            p.apply_to(&mut reqs[i]);
        }
        let mut rc = SIFT_TIER_OK;
        let mut eb = SiftErrBuf::default();
        let st = curl_perform_batch_status(
            b.curl.cast(),
            reqs.as_mut_ptr().cast(),
            n,
            tier_err,
            &mut rc,
            &mut eb,
        );
        drop(preps);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        if rc != SIFT_TIER_OK {
            rc_out.write(rc);
            return Ok(());
        }
        for (i, g) in items.iter().enumerate() {
            let ks = cstr_str(g.key);
            let vst = validate_range_response(&reqs[i], ks, g.off, g.len, tier_err);
            if vst != SIFT_TIER_OK {
                let st_code = reqs[i].status as u16;
                if reqs[i].status == 0
                    || retryable_http_status(st_code)
                    || reqs[i].status == 400
                    || reqs[i].status == 403
                {
                    let retry_rc = s3_get_impl(b, ks, g.off, g.len, g.dst, tier_err)?;
                    if retry_rc != SIFT_TIER_OK {
                        rc_out.write(retry_rc);
                        return Ok(());
                    }
                } else {
                    rc_out.write(vst);
                    return Ok(());
                }
            }
        }
        rc_out.write(SIFT_TIER_OK);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_s3_del(
    be: *mut CTierBackend,
    key: *const c_char,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<(), SiftError> {
    let Some((mut rc, r, ks)) = s3_simple_key_op(be, key, "DELETE", tier_err, rc_out)? else {
        return Ok(());
    };
    if rc == SIFT_TIER_OK && r.status / 100 != 2 && r.status != 404 {
        rc = http_fail(&r, tier_err, "the DELETE", ks);
    }
    unsafe { rc_out.write(rc) };
    Ok(())
}
