//! Tier upload and object verification (`sift_tier_upload_opts`, `sift_tier_check_object`)
//! and shared remote-reader C-ABI structs split from `tier_remote.rs`.

pub(crate) use crate::f2_storage::tier_obj::sift_tier_obj_build;
pub(crate) use crate::f2_storage::tier_obj::sift_tier_obj_build_v2;
pub(crate) use crate::f2_storage::tier_obj::sift_tier_obj_free;
pub(crate) use crate::f2_storage::tier_obj_parse::sift_tier_obj_parse_header;
pub(crate) use crate::f2_storage::tier_obj_parse::sift_tier_obj_parse_tail;
pub(crate) use crate::f2_storage::tier_obj_parse::sift_tier_obj_parse_v2_root;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::crypto::{SHA256_LEN, Sha256, crc32c_extend, hex_encode};
use sift_f2_tier::wire::{SIFT_REMOTE_V2_ROOT_MAX, SIFT_TIER_OBJ_V2, SIFT_TIER_REMOTE_ONLY};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_free};
pub(crate) use crate::f2_storage::tier::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_MISMATCH, SIFT_TIER_OK, SiftTierErrC, write_tier_err,
};
pub(crate) use crate::f2_storage::tier_obj::{SiftRemotePartHeaderC, SiftTierPartRefC};
use crate::ffi_guard;

use super::err_from_buf;
use super::tier_io::{CTierBackend, CTierObjInfo, sift_tier_key_ok};
use super::tier_prefetch::{CRemoteRange, RustTierPrefetch};

const SIFT_TIER_CHUNK: u64 = 1 << 20;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRemoteIdxEntry {
    pub first_off: u64,
    pub last_end: u64,
    pub blk_off: u64,
    pub blk_len: u32,
    pub blk_crc32c: u32,
}

const _: () = assert!(size_of::<CRemoteIdxEntry>() == 32);

/// C-ABI mirror of `SiftRemoteRootMeta` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRemoteRootMeta {
    pub magic: u32,
    pub index_levels: u16,
    pub pad: u16,
    pub nentries: u32,
    pub entries_crc32c: u32,
    pub idx_off: u64,
    pub idx_len: u64,
}

const _: () = assert!(size_of::<CRemoteRootMeta>() == 32);

/// C-ABI mirror of `SiftTierIdxLeafCache` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierIdxLeafCache {
    pub blk_off: u64,
    pub nranges: u32,
    pub _pad: u32,
    pub ranges: *mut CRemoteRange,
    pub used: u64,
}

const _: () = assert!(size_of::<CTierIdxLeafCache>() == 32);

/// C-ABI mirror of `SiftTierRemote` (504 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CTierRemote {
    pub key: [c_char; 160],
    pub ref_data: SiftTierPartRefC,
    pub hdr: SiftRemotePartHeaderC,
    pub image: *mut u8,
    pub ranges: *mut CRemoteRange,
    pub verified_gen: *mut u64,
    pub index_levels: u16,
    pub _pad0: u16,
    pub root_nentries: u32,
    pub root_entries: *mut CRemoteIdxEntry,
    pub leaf_cache: [CTierIdxLeafCache; 4],
    pub leaf_clock: u64,
    pub pf: *mut RustTierPrefetch,
}

const _: () = assert!(size_of::<CTierRemote>() == 504);

/// C-ABI mirror of `SiftTierReadStage` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTierReadStage {
    pub _a: u64,
    pub _b: u64,
    pub had_miss: bool,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CTierReadStage>() == 24);

pub use sift_abi::ffi::CByteRange;
const _: () = assert!(size_of::<CByteRange>() == 16);

/// C-ABI mirror of `SiftTierReadReq` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierReadReq {
    pub off: u64,
    pub len: u64,
    pub dst: *mut c_void,
}

const _: () = assert!(size_of::<CTierReadReq>() == 24);

/// C-ABI mirror of `SiftTierObj` (168 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CTierObj {
    pub hdr: SiftRemotePartHeaderC,
    pub part: *const c_void,
    pub tail: *mut u8,
    pub tail_len: u64,
    pub src_len: u64,
    pub src_read: *const c_void,
    pub src_arg: *mut c_void,
    pub is_v2: bool,
    pub tail_ready: bool,
    pub _pad: [u8; 6],
    pub work_ranges: *mut CRemoteRange,
    pub stream_hashed: u64,
    pub range_cursor: u32,
    pub _pad2: u32,
    pub root_off: u64,
    pub root_len: u32,
    pub root_crc32c: u32,
    pub root_digest: u64,
}

const _: () = assert!(size_of::<CTierObj>() == 168);

use super::tier_policy_ffi::op_dispatch::{
    sift_r3_be_get_try, sift_r3_be_head_try, sift_r3_be_upload_try, sift_r3_tier_obj_digest_try,
    sift_r3_tier_src_read_try,
};

unsafe extern "C" {
    fn sift_r3_tier_single_put_max() -> u64;
}

pub(crate) fn cstr_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    // SAFETY: valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

#[inline]
pub(crate) fn stream_base(r: &CTierRemote) -> u64 {
    if (r.ref_data.flags & SIFT_TIER_OBJ_V2) != 0 {
        0
    } else {
        (size_of::<SiftRemotePartHeaderC>() as u64) + u64::from(r.hdr.header_len)
    }
}

#[inline]
fn ref_hash(sha: &[u8; SHA256_LEN]) -> [u64; 2] {
    let mut out = [0u64; 2];
    // SAFETY: `sha` has 32 bytes; copy first 16 bytes into native `[u64; 2]`.
    unsafe { ptr::copy_nonoverlapping(sha.as_ptr(), out.as_mut_ptr().cast::<u8>(), 16) };
    out
}

pub(crate) fn header_names_ref(
    hdr: &SiftRemotePartHeaderC,
    rref: &SiftTierPartRefC,
    key: &str,
    err: *mut SiftTierErrC,
) -> c_int {
    if hdr.total_len != rref.byte_len
        || hdr.header_len != rref.header_len
        || hdr.part_gen != rref.part_gen
        || hdr.part_id != rref.part_id
    {
        // SAFETY: `err` is null or writable.
        return unsafe {
            write_tier_err(
                err,
                SIFT_TIER_E_MISMATCH,
                &format!(
                    "object {key} is not part {} of the directory",
                    rref.part_gen
                ),
            )
        };
    }
    SIFT_TIER_OK
}

fn same_bytes(
    be: *mut CTierBackend,
    key: *const c_char,
    src: *const c_void,
    off: u64,
    n: u64,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let mut want = vec![0u8; n as usize];
    let mut got = vec![0u8; n as usize];
    crate::guard::host_try(|eb| {
        // SAFETY: wraps `src->read` in `SIFT_HOST_TRY`.
        unsafe { sift_r3_tier_src_read_try(src, off, n, want.as_mut_ptr().cast(), eb) }
    })?;
    let mut rc = SIFT_TIER_OK;
    crate::guard::host_try(|eb| {
        // SAFETY: wraps `be->ops->get` in `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_be_get_try(
                be,
                key,
                off,
                n,
                got.as_mut_ptr().cast(),
                tier_err,
                &mut rc,
                eb,
            )
        }
    })?;
    if rc == SIFT_TIER_OK && want != got {
        // SAFETY: `tier_err` is null or writable.
        rc = unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                &format!("the store returned other bytes than were put at offset {off}"),
            )
        };
    }
    Ok(rc)
}

fn digest_stored(
    be: *mut CTierBackend,
    key: *const c_char,
    len: u64,
    crc_out: &mut u32,
    sha_out: &mut [u8; SHA256_LEN],
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let mut buf = vec![0u8; SIFT_TIER_CHUNK.min(len.max(1)) as usize];
    let mut hasher = Sha256::new();
    let mut crc = 0u32;
    let mut off = 0u64;
    let mut rc = SIFT_TIER_OK;
    while off < len && rc == SIFT_TIER_OK {
        let n = SIFT_TIER_CHUNK.min(len - off);
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: checks interrupts under `SIFT_HOST_TRY`.
        let ist = unsafe { sift_host_check_interrupts(&mut eb) };
        if ist != SiftStatus::Ok {
            return Err(err_from_buf(ist, &eb));
        }
        crate::guard::host_try(|eb| {
            // SAFETY: wraps `be->ops->get` in `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_be_get_try(
                    be,
                    key,
                    off,
                    n,
                    buf.as_mut_ptr().cast(),
                    tier_err,
                    &mut rc,
                    eb,
                )
            }
        })?;
        if rc != SIFT_TIER_OK {
            break;
        }
        let chunk = &buf[..(n as usize)];
        hasher.update(chunk);
        crc = crc32c_extend(crc, chunk);
        off += n;
    }
    *sha_out = hasher.finalize();
    *crc_out = crc;
    Ok(rc)
}

fn check_stored(
    be: *mut CTierBackend,
    key: *const c_char,
    obj: &CTierObj,
    put_info: &CTierObjInfo,
    crc: u32,
    sha: &[u8; SHA256_LEN],
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let (rc, info) = head_tier_obj(be, key, tier_err)?;
    if rc != SIFT_TIER_OK {
        return Ok(rc);
    }
    let put_etag = cstr_str(put_info.etag.as_ptr());
    let got_etag = cstr_str(info.etag.as_ptr());
    let etag_diff = !put_etag.is_empty() && !got_etag.is_empty() && put_etag != got_etag;
    if info.len != obj.src_len || etag_diff {
        // SAFETY: `tier_err` is null or writable.
        return Ok(unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                &format!(
                    "the store holds {} bytes (ETag differs: {}), {} were put",
                    info.len,
                    if put_etag != got_etag { "yes" } else { "no" },
                    obj.src_len
                ),
            )
        });
    }
    let src_ptr = (&raw const obj.src_len).cast::<c_void>();
    if obj.is_v2 {
        let rc2 = same_bytes(
            be,
            key,
            src_ptr,
            obj.root_off,
            u64::from(obj.root_len),
            tier_err,
        )?;
        if rc2 != SIFT_TIER_OK {
            return Ok(rc2);
        }
    } else {
        let rc2 = same_bytes(
            be,
            key,
            src_ptr,
            0,
            size_of::<SiftRemotePartHeaderC>() as u64,
            tier_err,
        )?;
        if rc2 != SIFT_TIER_OK {
            return Ok(rc2);
        }
        let rc3 = same_bytes(be, key, src_ptr, obj.hdr.footer_off, obj.tail_len, tier_err)?;
        if rc3 != SIFT_TIER_OK {
            return Ok(rc3);
        }
        let mut ranges: *mut CRemoteRange = ptr::null_mut();
        // SAFETY: pure Rust parser.
        let rc4 = unsafe {
            sift_tier_obj_parse_tail(
                &obj.hdr,
                obj.tail.cast(),
                (&raw mut ranges).cast(),
                tier_err,
            )
        };
        if !ranges.is_null() {
            // SAFETY: frees parsed ranges.
            unsafe { sift_host_free(ranges.cast()) };
        }
        if rc4 != SIFT_TIER_OK {
            return Ok(rc4);
        }
    }
    // SAFETY: `be` is valid.
    if unsafe { (*be).is_local } {
        let mut got_crc = 0u32;
        let mut got_sha = [0u8; SHA256_LEN];
        let rcd = digest_stored(be, key, obj.src_len, &mut got_crc, &mut got_sha, tier_err)?;
        if rcd != SIFT_TIER_OK {
            return Ok(rcd);
        }
        if got_crc != crc || &got_sha != sha {
            // SAFETY: `tier_err` is null or writable.
            return Ok(unsafe {
                write_tier_err(
                    tier_err,
                    SIFT_TIER_E_MISMATCH,
                    "the object read back does not have the digest of the object put",
                )
            });
        }
    }
    Ok(SIFT_TIER_OK)
}

fn head_tier_obj(
    be: *mut CTierBackend,
    key: *const c_char,
    tier_err: *mut SiftTierErrC,
) -> Result<(c_int, CTierObjInfo), SiftError> {
    let mut info = CTierObjInfo {
        len: 0,
        etag: [0; 64],
    };
    let mut rc = SIFT_TIER_OK;
    crate::guard::host_try(|eb| {
        // SAFETY: wraps `be->ops->head` in `SIFT_HOST_TRY`.
        unsafe { sift_r3_be_head_try(be, key, &mut info, tier_err, &mut rc, eb) }
    })?;
    Ok((rc, info))
}

fn verify_object(
    be: *mut CTierBackend,
    key: *const c_char,
    rref: &SiftTierPartRefC,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let (rc, info) = head_tier_obj(be, key, tier_err)?;
    if rc != SIFT_TIER_OK {
        return Ok(rc);
    }
    let ks = cstr_str(key);
    if info.len != rref.byte_len {
        // SAFETY: `tier_err` is null or writable.
        return Ok(unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                &format!(
                    "object {ks} holds {} bytes, the directory says {}",
                    info.len, rref.byte_len
                ),
            )
        });
    }
    let mut crc = 0u32;
    let mut sha = [0u8; SHA256_LEN];
    let rcd = digest_stored(be, key, info.len, &mut crc, &mut sha, tier_err)?;
    if rcd != SIFT_TIER_OK {
        return Ok(rcd);
    }
    let h = ref_hash(&sha);
    if crc != rref.stream_crc32c || h != rref.obj_hash {
        // SAFETY: `tier_err` is null or writable.
        return Ok(unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                &format!(
                    "object {ks} is not the object the directory names (checksum or SHA-256 differs)"
                ),
            )
        });
    }
    Ok(SIFT_TIER_OK)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_upload_opts`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_tier_upload_opts(
    be: *mut CTierBackend,
    key: *const c_char,
    part: *const c_void,
    policy_id: u32,
    now: i64,
    v2: bool,
    rref: *mut SiftTierPartRefC,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pure Rust validation.
        if !unsafe { sift_tier_key_ok(key) } {
            let ks = cstr_str(key);
            // SAFETY: `tier_err` and `rc_out` are valid.
            unsafe {
                rc_out.write(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_ARG,
                    &format!("{ks} is not an object name"),
                ));
            }
            return Ok(());
        }
        // SAFETY: `CTierObj` is zero-initializable POD.
        let mut obj: CTierObj = unsafe { core::mem::zeroed() };
        // SAFETY: pure Rust object builders.
        let build_rc = unsafe {
            if v2 {
                sift_tier_obj_build_v2((&raw mut obj).cast(), part.cast(), tier_err)
            } else {
                sift_tier_obj_build((&raw mut obj).cast(), part.cast(), tier_err)
            }
        };
        if build_rc != SIFT_TIER_OK {
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(build_rc) };
            return Ok(());
        }
        struct ObjGuard(*mut CTierObj);
        impl Drop for ObjGuard {
            fn drop(&mut self) {
                // SAFETY: frees `obj` on every exit path.
                unsafe { sift_tier_obj_free(self.0.cast()) };
            }
        }
        let _guard = ObjGuard(&raw mut obj);

        let mut info = CTierObjInfo {
            len: 0,
            etag: [0; 64],
        };
        let mut crc = 0u32;
        let mut sha = [0u8; SHA256_LEN];
        // SAFETY: non-throwing GUC limit getter.
        let single_max = unsafe { sift_r3_tier_single_put_max() };
        // SAFETY: checks `be->ops->multipart != NULL` (slot index 6 in `SiftTierBackendOps`).
        let has_multipart = unsafe { !(*(*be).ops.cast::<*const c_void>().add(6)).is_null() };
        let use_multipart = obj.src_len > single_max && has_multipart;
        let mut hex_buf = [0u8; 65];
        if !use_multipart {
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `sift_tier_obj_digest` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_tier_obj_digest_try(&mut obj, &mut crc, sha.as_mut_ptr(), eb) }
            })?;
            let hex = hex_encode(&sha);
            hex_buf[..64].copy_from_slice(hex.as_bytes());
        }
        let mut rc = SIFT_TIER_OK;
        crate::guard::host_try(|eb| {
            // SAFETY: wraps `be->ops->{multipart,put}` in `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_be_upload_try(
                    be,
                    key,
                    &mut obj,
                    use_multipart,
                    hex_buf.as_ptr().cast(),
                    &mut crc,
                    sha.as_mut_ptr(),
                    &mut info,
                    tier_err,
                    &mut rc,
                    eb,
                )
            }
        })?;
        if rc == SIFT_TIER_OK {
            rc = check_stored(be, key, &obj, &info, crc, &sha, tier_err)?;
        }
        if rc == SIFT_TIER_OK {
            // SAFETY: reads `part->{part_gen, part_id, image_len}` from `SiftTierPartSrc`.
            let (part_gen, part_id, image_len) = unsafe {
                let p = part.cast::<u8>();
                (
                    p.cast::<u64>().read(),
                    p.add(8).cast::<u32>().read(),
                    p.add(24).cast::<u32>().read(),
                )
            };
            let mut tail = [0u8; 24];
            if v2 {
                tail[0..8].copy_from_slice(&obj.root_off.to_le_bytes());
                tail[8..12].copy_from_slice(&obj.root_len.to_le_bytes());
                tail[12..16].copy_from_slice(&obj.root_crc32c.to_le_bytes());
                tail[16..24].copy_from_slice(&obj.root_digest.to_le_bytes());
            } else {
                let es = cstr_str(info.etag.as_ptr()).as_bytes();
                let n = es.len().min(24);
                tail[..n].copy_from_slice(&es[..n]);
            }
            // SAFETY: `rref` is writable.
            unsafe {
                rref.write(SiftTierPartRefC {
                    part_gen,
                    part_id,
                    flags: SIFT_TIER_REMOTE_ONLY | if v2 { SIFT_TIER_OBJ_V2 } else { 0 },
                    byte_len: obj.src_len,
                    header_len: image_len,
                    stream_crc32c: crc,
                    obj_hash: ref_hash(&sha),
                    policy_id,
                    rel_number: 0,
                    tiered_at: now,
                    expires_at: 0,
                    tail,
                });
            }
        }
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}
/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_check_object`.
pub unsafe extern "C" fn sift_rs_tier_check_object(
    be: *mut CTierBackend,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rref` is valid.
        let r = unsafe { &*rref };
        let ks = cstr_str(key);
        let mut info = CTierObjInfo {
            len: 0,
            etag: [0; 64],
        };
        let mut rc = SIFT_TIER_OK;
        crate::guard::host_try(|eb| {
            // SAFETY: wraps `be->ops->head` in `SIFT_HOST_TRY`.
            unsafe { sift_r3_be_head_try(be, key, &mut info, tier_err, &mut rc, eb) }
        })?;
        if rc != SIFT_TIER_OK {
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(rc) };
            return Ok(());
        }
        let mut hdr = SiftRemotePartHeaderC::default();
        if (r.flags & SIFT_TIER_OBJ_V2) != 0 {
            let root_off = u64::from_le_bytes(r.tail[0..8].try_into().unwrap_or([0; 8]));
            let root_len = u32::from_le_bytes(r.tail[8..12].try_into().unwrap_or([0; 4]));
            if info.len != r.byte_len
                || root_len > SIFT_REMOTE_V2_ROOT_MAX
                || root_off.saturating_add(u64::from(root_len)) != r.byte_len
            {
                // SAFETY: `tier_err` and `rc_out` are valid.
                unsafe {
                    rc_out.write(write_tier_err(
                        tier_err,
                        SIFT_TIER_E_MISMATCH,
                        &format!("v2 object {ks} has invalid size or root locator"),
                    ));
                }
                return Ok(());
            }
            let mut root = vec![0u8; root_len as usize];
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `be->ops->get` in `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_be_get_try(
                        be,
                        key,
                        root_off,
                        u64::from(root_len),
                        root.as_mut_ptr().cast(),
                        tier_err,
                        &mut rc,
                        eb,
                    )
                }
            })?;
            let mut image: *mut u8 = ptr::null_mut();
            let mut rmeta = CRemoteRootMeta::default();
            let mut iranges: *mut CRemoteRange = ptr::null_mut();
            let mut rentries: *mut CRemoteIdxEntry = ptr::null_mut();
            if rc == SIFT_TIER_OK {
                // SAFETY: pure Rust parser.
                rc = unsafe {
                    sift_tier_obj_parse_v2_root(
                        root.as_ptr().cast(),
                        root_len,
                        (r as *const SiftTierPartRefC).cast(),
                        &mut hdr,
                        &mut image,
                        (&raw mut rmeta).cast(),
                        (&raw mut iranges).cast(),
                        (&raw mut rentries).cast(),
                        tier_err,
                    )
                };
            }
            if rc == SIFT_TIER_OK {
                rc = header_names_ref(&hdr, r, ks, tier_err);
            }
            for p in [image.cast::<c_void>(), iranges.cast(), rentries.cast()] {
                if !p.is_null() {
                    // SAFETY: frees parsed allocations.
                    unsafe { sift_host_free(p) };
                }
            }
            if rc == SIFT_TIER_OK {
                rc = verify_object(be, key, r, tier_err)?;
            }
        } else {
            let hdr_sz = size_of::<SiftRemotePartHeaderC>() as u64;
            if info.len < hdr_sz {
                // SAFETY: `tier_err` and `rc_out` are valid.
                unsafe {
                    rc_out.write(write_tier_err(
                        tier_err,
                        SIFT_TIER_E_MISMATCH,
                        &format!(
                            "object {ks} holds {} bytes, fewer than its header",
                            info.len
                        ),
                    ));
                }
                return Ok(());
            }
            let mut first = [0u8; size_of::<SiftRemotePartHeaderC>()];
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `be->ops->get` in `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_be_get_try(
                        be,
                        key,
                        0,
                        hdr_sz,
                        first.as_mut_ptr().cast(),
                        tier_err,
                        &mut rc,
                        eb,
                    )
                }
            })?;
            if rc == SIFT_TIER_OK {
                // SAFETY: pure Rust parser.
                rc = unsafe {
                    sift_tier_obj_parse_header(first.as_ptr().cast(), &mut hdr, tier_err)
                };
            }
            if rc == SIFT_TIER_OK {
                rc = header_names_ref(&hdr, r, ks, tier_err);
            }
            if rc == SIFT_TIER_OK {
                rc = verify_object(be, key, r, tier_err)?;
            }
        }
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}
