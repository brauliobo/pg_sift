//! Live C-ABI cutover replacing the eligibility and 2-phase orphan sweep logic
//! of `src/col/f2/tier/tier.c`, backed by `sift-f2-tier::maint` and `sift-f2-tier::policy`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::crypto::EMPTY_SHA256_HEX;
use sift_f2_tier::maint::{is_disposable_artifact, parse_orphan_marker};
use sift_f2_tier::policy::{PartMeta, part_eligible_for_tier};
use sift_f2_tier::wire::{SIFT_TIER_OBJ_V2, parse_object_key};

use crate::f2_store::abi::INVALID_BLOCK_NUMBER;
use crate::f2_store::abi::SiftPartDesc;
use crate::f2_store::tier::core::{SIFT_TIER_E_NOT_FOUND, SIFT_TIER_OK, SiftTierErrC};
use crate::f2_store::tier::obj::{SiftTierPartRefC, sift_tier_object_key_ver};
use crate::f2_store::tier::page::sift_tier_refs_find;
use crate::ffi_guard;

use crate::f2_store::common::err_from_buf;
use crate::f2_store::compact::plan::sift_part_has_time;
use crate::f2_store::tier::io::{CTierBackend, CTierListing, CTierObjInfo, sift_tier_list_close};

/// C-ABI mirror of `SiftTierSweepGate` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierSweepGate {
    pub now_s: i64,
    pub grace_s: i64,
    pub lsn: u64,
    pub slots_lsn: u64,
    pub replay_lsn: u64,
    pub readers_active: bool,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CTierSweepGate>() == 48);

/// C-ABI mirror of `SiftTierSweepTally` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTierSweepTally {
    pub deleted: u32,
    pub marked: u32,
    pub waiting: u32,
    pub busy: bool,
    pub _pad: [u8; 3],
}

const _: () = assert!(size_of::<CTierSweepTally>() == 16);

pub(crate) use crate::f2_store::tier::policy::op_dispatch::sift_r3_be_list_try;
use crate::f2_store::tier::policy::op_dispatch::{
    sift_r3_be_del_try, sift_r3_be_head_try, sift_r3_be_put_empty_try,
};

fn cstr_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

fn key_part_parse(scope_id: u64, key: &str) -> Option<(u32, u32, u64, bool)> {
    let parsed = parse_object_key(scope_id, key)?;
    let mut canon: [c_char; 160] = [0; 160];
    // SAFETY: pure Rust helper in `f2_storage::tier_obj`.
    let n = unsafe {
        sift_tier_object_key_ver(
            canon.as_mut_ptr(),
            canon.len(),
            scope_id,
            parsed.rel_number,
            parsed.part_id,
            parsed.part_gen,
            parsed.is_v2,
        )
    };
    if n <= 0 {
        return None;
    }
    let cs = cstr_str(canon.as_ptr())?;
    if cs != key {
        return None;
    }
    Some((
        parsed.rel_number,
        parsed.part_id,
        parsed.part_gen,
        parsed.is_v2,
    ))
}

fn mark_due(g: &CTierSweepGate, seconds: i64, lsn: u64) -> bool {
    let gate = sift_f2_tier::maint::SweepGate {
        now_s: g.now_s,
        grace_s: g.grace_s,
        lsn: g.lsn,
        slots_lsn: g.slots_lsn,
        replay_lsn: g.replay_lsn,
        readers_active: g.readers_active,
    };
    sift_f2_tier::maint::mark_is_due(&gate, seconds, lsn)
}

/// Returns true iff part `d` is eligible to be tiered out to cold object storage.
///
/// # Safety
/// `d` must point to a valid `SiftPartDesc`.
pub(crate) unsafe fn sift_tier_part_eligible(
    d: *const SiftPartDesc,
    slot: c_int,
    cutoff: i64,
) -> bool {
    // SAFETY: `d` is valid per caller contract.
    let Some(p) = (unsafe { d.as_ref() }) else {
        return false;
    };
    let su = slot as usize;
    if su >= p.time_max.len() {
        return false;
    }
    let meta = PartMeta {
        part_gen: p.part_gen,
        part_id: 0,
        level: p.level,
        flags: u32::from(p.flags),
        ext_flags: p.ext_flags,
        has_dv: p.dv_blk != INVALID_BLOCK_NUMBER,
        has_local_header: p.header_blk != INVALID_BLOCK_NUMBER,
        has_time: sift_part_has_time(p, su),
        time_min: p.time_min[su],
        time_max: p.time_max[su],
        max_xid: p.max_xid,
        byte_len: p.nbytes,
        recent_hits: 0,
    };
    part_eligible_for_tier(&meta, cutoff)
}

/// Returns true iff `key` names a part in `refs[0..n)`.
///
/// # Safety
/// `key` is a valid C string; `refs` holds `n` sorted entries when `n > 0`.
pub(crate) unsafe fn sift_tier_named(
    scope: u64,
    key: *const c_char,
    refs: *const SiftTierPartRefC,
    n: c_int,
) -> bool {
    let Some(ks) = cstr_str(key) else {
        return false;
    };
    let Some((rel_number, part_id, part_gen, is_v2)) = key_part_parse(scope, ks) else {
        return false;
    };
    // SAFETY: pure Rust binary search over `refs[0..n)`.
    let found = unsafe { sift_tier_refs_find(refs.cast(), n, part_gen) }.cast::<SiftTierPartRefC>();
    // SAFETY: `found` is null or points into `refs`.
    let Some(r) = (unsafe { found.as_ref() }) else {
        return false;
    };
    r.rel_number == rel_number
        && r.part_id == part_id
        && ((r.flags & SIFT_TIER_OBJ_V2) != 0) == is_v2
}

/// Checks whether an orphan marker exists for `key` (via `SIFT_RS_CALL`).
///
/// # Safety
/// Pointers must satisfy `sift_tier_mark_exists` contract.
pub(crate) unsafe fn sift_rs_tier_mark_exists(
    be: *mut CTierBackend,
    scope: u64,
    key: *const c_char,
    probe: *mut CTierListing,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `probe` and `rc_out` are writable.
        unsafe {
            (*probe).n = 0;
            rc_out.write(SIFT_TIER_OK);
        }
        let Some(ks) = cstr_str(key) else {
            return Ok(());
        };
        if key_part_parse(scope, ks).is_none() {
            return Ok(());
        }
        let pref = format!("{ks}.orphan-\0");
        let mut st_tier = SIFT_TIER_OK;
        loop {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: wraps `be->ops->list` in `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_r3_be_list_try(
                    be,
                    pref.as_ptr().cast(),
                    probe,
                    tier_err,
                    &mut st_tier,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                // SAFETY: closes cursor cleanly on error.
                unsafe { sift_tier_list_close(be, probe) };
                return Err(err_from_buf(st, &eb));
            }
            // SAFETY: `probe` is valid.
            let p = unsafe { &mut *probe };
            while p.n > 0 {
                let last_s = cstr_str(p.keys[(p.n - 1) as usize].as_ptr()).unwrap_or("");
                if parse_orphan_marker(last_s).is_some() {
                    break;
                }
                p.n -= 1;
            }
            if st_tier != SIFT_TIER_OK || p.n > 0 || p.cursor.is_null() {
                break;
            }
        }
        // SAFETY: closes listing cursor.
        unsafe {
            sift_tier_list_close(be, probe);
            rc_out.write(st_tier);
        }
        Ok(())
    })
}

/// Processes one listed key during two-phase orphan sweep (via `SIFT_RS_CALL`).
///
/// # Safety
/// Pointers must satisfy `sift_tier_sweep_key` contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_tier_sweep_key(
    be: *mut CTierBackend,
    scope: u64,
    key: *const c_char,
    refs: *const SiftTierPartRefC,
    n: c_int,
    gate: *const CTierSweepGate,
    tally: *mut CTierSweepTally,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rc_out`, `gate`, `tally` are valid.
        let (g, t) = unsafe {
            rc_out.write(SIFT_TIER_OK);
            (&*gate, &mut *tally)
        };
        let Some(ks) = cstr_str(key) else {
            return Ok(());
        };
        if key_part_parse(scope, ks).is_some() {
            // SAFETY: pure Rust lookup.
            if unsafe { sift_tier_named(scope, key, refs, n) } {
                return Ok(());
            }
            let mut info = CTierObjInfo {
                len: 0,
                etag: [0; 64],
            };
            let mut st_tier = SIFT_TIER_OK;
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `be->ops->head` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_be_head_try(be, key, &mut info, tier_err, &mut st_tier, eb) }
            })?;
            if st_tier == SIFT_TIER_E_NOT_FOUND {
                return Ok(());
            }
            if st_tier == SIFT_TIER_OK {
                let mkey = format!("{ks}.orphan-{:x}-{:x}\0", g.now_s as u64, g.lsn);
                let sha = format!("{EMPTY_SHA256_HEX}\0");
                crate::guard::host_try(|eb| unsafe {
                    // SAFETY: wraps `be->ops->put` with empty source in `SIFT_HOST_TRY`.
                    sift_r3_be_put_empty_try(
                        be,
                        mkey.as_ptr().cast(),
                        sha.as_ptr().cast(),
                        &mut info,
                        tier_err,
                        &mut st_tier,
                        eb,
                    )
                })?;
                if st_tier == SIFT_TIER_OK {
                    t.marked += 1;
                }
            }
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(st_tier) };
            return Ok(());
        }

        let Some(marker) = parse_orphan_marker(ks) else {
            if !is_disposable_artifact(ks) {
                return Ok(());
            }
            let mut st_tier = SIFT_TIER_OK;
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `be->ops->del` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_be_del_try(be, key, tier_err, &mut st_tier, eb) }
            })?;
            if st_tier == SIFT_TIER_OK {
                t.deleted += 1;
            }
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(st_tier) };
            return Ok(());
        };
        if marker.obj_key.len() >= 160 {
            return Ok(());
        }
        let obj_c = format!("{}\0", marker.obj_key);
        let del_key = |k_ptr: *const c_char| -> Result<c_int, sift_host::SiftError> {
            let mut st_tier = SIFT_TIER_OK;
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `be->ops->del` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_be_del_try(be, k_ptr, tier_err, &mut st_tier, eb) }
            })?;
            Ok(st_tier)
        };
        // SAFETY: pure Rust lookup.
        let is_named = unsafe { sift_tier_named(scope, obj_c.as_ptr().cast(), refs, n) };
        if key_part_parse(scope, &marker.obj_key).is_none() || is_named {
            let rc = del_key(key)?;
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(rc) };
            return Ok(());
        }
        let mut info = CTierObjInfo {
            len: 0,
            etag: [0; 64],
        };
        let mut st_tier = SIFT_TIER_OK;
        crate::guard::host_try(|eb| {
            // SAFETY: wraps `be->ops->head` in `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_be_head_try(
                    be,
                    obj_c.as_ptr().cast(),
                    &mut info,
                    tier_err,
                    &mut st_tier,
                    eb,
                )
            }
        })?;
        if st_tier == SIFT_TIER_E_NOT_FOUND {
            let rc = del_key(key)?;
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(rc) };
            return Ok(());
        }
        if st_tier != SIFT_TIER_OK {
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(st_tier) };
            return Ok(());
        }
        if !mark_due(g, marker.marked_s, marker.marked_lsn) {
            t.waiting += 1;
            return Ok(());
        }
        let rc_obj = del_key(obj_c.as_ptr().cast())?;
        if rc_obj != SIFT_TIER_OK {
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(rc_obj) };
            return Ok(());
        }
        t.deleted += 1;
        let rc_mark = del_key(key)?;
        let _ = ptr::null::<c_void>();
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc_mark) };
        Ok(())
    })
}
