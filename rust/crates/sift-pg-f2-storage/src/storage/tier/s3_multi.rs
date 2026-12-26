//! S3 multipart upload (`s3_ops.multipart`) split from `tier_s3.rs`, backed by
//! `sift-f2-tier::{crypto, s3, sigv4}`.

use crate::f2::storage::tier::s3_api::sift_r3_s3_part_min;
use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::crypto::{EMPTY_SHA256_HEX, SHA256_LEN, Sha256, crc32c_extend, sha256_hex};
use sift_f2_tier::s3::{parse_complete_etag_xml, parse_upload_id_xml};
use sift_f2_tier::sigv4::uri_encode;
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::ffi_guard;

use crate::f2::storage::tier::io::{CTierBackend, CTierObjInfo};
use crate::f2::storage::tier::s3::{CCurlReq, CS3Be, http_fail, s3_request};
use crate::f2::storage::tier::upload::cstr_str;

const S3_MAX_PARTS: u64 = 10_000;
use crate::f2::storage::abi::S3_PART_MIN;

#[repr(C)]
struct BufTierSrc {
    len: u64,
    read: unsafe extern "C" fn(arg: *mut c_void, off: u64, n: u64, dst: *mut c_void),
    arg: *mut c_void,
}

unsafe extern "C" fn read_buffer(arg: *mut c_void, off: u64, n: u64, dst: *mut c_void) {
    // SAFETY: `arg` holds `off + n` readable bytes; `dst` holds `n` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(
            arg.cast::<u8>().add(off as usize),
            dst.cast::<u8>(),
            n as usize,
        );
    }
}

use crate::f2::storage::tier::policy::op_dispatch::{
    sift_r3_tier_src_len, sift_r3_tier_src_read_try,
};

fn multipart_abort(b: &mut CS3Be, key: &str, query: &str) {
    let mut r = CCurlReq {
        cleanup: true,
        ..CCurlReq::default()
    };
    let mut ignored = SiftTierErrC::default();
    let _ = s3_request(
        b,
        "DELETE",
        Some(key),
        query,
        0,
        0,
        EMPTY_SHA256_HEX,
        &mut r,
        &mut ignored,
    );
}

fn multipart_complete(
    b: &mut CS3Be,
    key: &str,
    query: &str,
    parts_xml: &mut String,
    info: &mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    parts_xml.push_str("</CompleteMultipartUpload>");
    let xml_b = parts_xml.as_bytes();
    let src = BufTierSrc {
        len: xml_b.len() as u64,
        read: read_buffer,
        arg: xml_b.as_ptr() as *mut c_void,
    };
    let hex = sha256_hex(xml_b);
    let mut body_ptr: *mut c_char = ptr::null_mut();
    let mut r = CCurlReq {
        upload: (&raw const src).cast(),
        grow: &mut body_ptr,
        ..CCurlReq::default()
    };
    let mut rc = s3_request(b, "POST", Some(key), query, 0, 0, &hex, &mut r, tier_err)?;
    let body_s = if body_ptr.is_null() {
        ""
    } else {
        cstr_str(body_ptr)
    };
    if rc == SIFT_TIER_OK {
        if r.status / 100 != 2 {
            rc = http_fail(&r, tier_err, "completion of the multipart upload", key);
        } else if let Some(etag) = parse_complete_etag_xml(body_s) {
            info.etag = [0; 64];
            let eb = etag.as_bytes();
            let n = eb.len().min(63);
            for (d, &ch) in info.etag[..n].iter_mut().zip(&eb[..n]) {
                *d = ch as c_char;
            }
        } else {
            rc = http_fail(&r, tier_err, "completion of the multipart upload", key);
        }
    }
    if !body_ptr.is_null() {
        // SAFETY: `body_ptr` was `palloc`'d by curl grow callback.
        unsafe { sift_host_free(body_ptr.cast()) };
    }
    Ok(rc)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `s3_ops.multipart`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_s3_multipart(
    be: *mut CTierBackend,
    key: *const c_char,
    src: *const c_void,
    crc_out: *mut u32,
    sha_out: *mut u8,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `be` points to a `CS3Be`; `info` is writable.
        let (b, info_ref) = unsafe { (&mut *be.cast::<CS3Be>(), &mut *info) };
        let ks = cstr_str(key);
        let empty = BufTierSrc {
            len: 0,
            read: read_buffer,
            arg: ptr::null_mut(),
        };
        let mut body_ptr: *mut c_char = ptr::null_mut();
        let mut init = CCurlReq {
            upload: (&raw const empty).cast(),
            grow: &mut body_ptr,
            ..CCurlReq::default()
        };
        let mut rc = s3_request(
            b,
            "POST",
            Some(ks),
            "uploads=",
            0,
            0,
            EMPTY_SHA256_HEX,
            &mut init,
            tier_err,
        )?;
        let upload_id = if rc == SIFT_TIER_OK {
            let body_s = if body_ptr.is_null() {
                ""
            } else {
                cstr_str(body_ptr)
            };
            if init.status / 100 != 2 {
                rc = http_fail(
                    &init,
                    tier_err,
                    "initialization of the multipart upload",
                    ks,
                );
                None
            } else if let Some(id) = parse_upload_id_xml(body_s) {
                Some(id)
            } else {
                rc = http_fail(
                    &init,
                    tier_err,
                    "initialization of the multipart upload",
                    ks,
                );
                None
            }
        } else {
            None
        };
        if !body_ptr.is_null() {
            // SAFETY: `body_ptr` was `palloc`'d by curl grow callback.
            unsafe { sift_host_free(body_ptr.cast()) };
        }
        let Some(uid) = upload_id else {
            // SAFETY: `rc_out` writable.
            unsafe { rc_out.write(rc) };
            return Ok(());
        };
        let query = format!("uploadId={}", uri_encode(&uid, false));
        // SAFETY: non-throwing getters.
        let (total_len, part_min) =
            unsafe { (sift_r3_tier_src_len(src), sift_r3_s3_part_min().max(1)) };
        let part_size = part_min.max(total_len.saturating_add(S3_MAX_PARTS - 1) / S3_MAX_PARTS);
        let _ = S3_PART_MIN;

        let mut buf = vec![0u8; part_size.min(total_len.max(1)) as usize];
        let mut parts_xml = String::from("<CompleteMultipartUpload>");
        let mut hasher = Sha256::new();
        let mut crc = 0u32;
        let mut off = 0u64;
        let mut part_no = 1u32;
        let res = (|| -> Result<c_int, SiftError> {
            let mut cur_rc = SIFT_TIER_OK;
            while off < total_len && cur_rc == SIFT_TIER_OK {
                let piece_len = part_size.min(total_len - off);
                crate::guard::host_try(|eb| {
                    // SAFETY: wraps `CHECK_FOR_INTERRUPTS(); src->read(...)` in `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_tier_src_read_try(src, off, piece_len, buf.as_mut_ptr().cast(), eb)
                    }
                })?;
                let slice_b = &buf[..(piece_len as usize)];
                crc = crc32c_extend(crc, slice_b);
                hasher.update(slice_b);
                let hex = sha256_hex(slice_b);
                let piece = BufTierSrc {
                    len: piece_len,
                    read: read_buffer,
                    arg: buf.as_mut_ptr().cast(),
                };
                let mut put = CCurlReq {
                    upload: (&raw const piece).cast(),
                    ..CCurlReq::default()
                };
                let pq = format!("partNumber={part_no}&{query}");
                cur_rc = s3_request(b, "PUT", Some(ks), &pq, 0, 0, &hex, &mut put, tier_err)?;
                let etag_s = cstr_str(put.etag.as_ptr());
                if cur_rc == SIFT_TIER_OK
                    && (put.status / 100 != 2
                        || etag_s.is_empty()
                        || !etag_s.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
                {
                    cur_rc = http_fail(&put, tier_err, "the multipart PUT", ks);
                }
                if cur_rc == SIFT_TIER_OK {
                    parts_xml.push_str(&format!(
                        "<Part><PartNumber>{part_no}</PartNumber><ETag>\"{etag_s}\"</ETag></Part>"
                    ));
                }
                off += piece_len;
                part_no += 1;
            }
            let sha = hasher.finalize();
            // SAFETY: `crc_out` and `sha_out` (`SHA256_LEN` bytes) are writable.
            unsafe {
                crc_out.write(crc);
                slice::from_raw_parts_mut(sha_out, SHA256_LEN).copy_from_slice(&sha);
            }
            if cur_rc == SIFT_TIER_OK {
                cur_rc = multipart_complete(b, ks, &query, &mut parts_xml, info_ref, tier_err)?;
            }
            Ok(cur_rc)
        })();

        match res {
            Ok(final_rc) => {
                if final_rc == SIFT_TIER_OK {
                    info_ref.len = total_len;
                } else {
                    multipart_abort(b, ks, &query);
                }
                // SAFETY: `rc_out` writable.
                unsafe { rc_out.write(final_rc) };
                Ok(())
            }
            Err(e) => {
                multipart_abort(b, ks, &query);
                Err(e)
            }
        }
    })
}
