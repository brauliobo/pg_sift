//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/build_scan.c`
//! - `src/col/f2/scope/storage.c`
//! - `src/col/f2/scope/am_tail.c`

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::cell::RefCell;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::pack_open::CSiftManifestScopeRef;
use super::{host_palloc, host_pfree};
use crate::ffi_guard;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_READY;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_SERIALIZABLE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_SNAPSHOT;

/// Exact C ABI layout of `SiftScopeStorage` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeStorage {
    pub base: *mut c_void,
    pub summaries: *mut c_void,
    pub summary_gen: u64,
    pub rest: [u64; 2],
}

const _: () = assert!(size_of::<CSiftScopeStorage>() == 40);

#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct ReadinessKey {
    base_oid: u32,
    summary_oid: u32,
    snap_ptr: usize,
}

#[derive(Copy, Clone)]
struct ReadinessVal {
    inval: u64,
    cid: u32,
    snap_cid: u32,
    status: i32,
}

struct ReadinessMemoState {
    epoch: u64,
    map: HashMap<ReadinessKey, ReadinessVal>,
}

thread_local! {
    static READINESS_MEMO: RefCell<ReadinessMemoState> = RefCell::new(ReadinessMemoState {
        epoch: 0,
        map: HashMap::new(),
    });
}

use super::storage_rt::{
    sift_f2b_hook_base_readiness, sift_f2b_hook_capture_run, sift_f2b_hook_commit_scopes_cas_run,
    sift_f2b_hook_commit_scopes_run, sift_f2b_hook_cursor_begin_pass_run,
    sift_f2b_hook_cursor_close_run, sift_f2b_hook_cursor_find_run, sift_f2b_hook_cursor_part_run,
    sift_f2b_hook_cursor_source, sift_f2b_hook_read_manifest_scopes, sift_f2b_hook_readiness_env,
    sift_f2b_hook_readiness_eval_uncached, sift_f2b_hook_release_made_quiet,
    sift_f2b_hook_scan_run, sift_f2b_hook_snapshot_run, sift_f2b_hook_storage_open_ref,
    sift_f2b_hook_storage_ref_run, sift_f2b_hook_write_sections_run,
};
use super::tail_rt::sift_f2b_hook_relocate_tail_run;

/* ---- 1. build_scan.c ---- */

/// Replaces `sift_f2s_snapshot` (`src/col/f2/scope/build_scan.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_snapshot(
    rel: *mut c_void,
    version: *mut u64,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: walks manifest partitions inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_snapshot_run(rel, version, out_ptr, eb) }
        })
    })
}

/// Replaces `sift_f2s_capture` (`src/col/f2/scope/build_scan.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_capture(
    scan: *mut c_void,
    mr: *const c_void,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: captures manifest read parts into `scan->input`.
            unsafe { sift_f2b_hook_capture_run(scan, mr, flags, eb) }
        })
    })
}

/// Replaces `sift_f2s_cursor_source` (`src/col/f2/scope/build_scan.c`).
///
/// # Safety
/// `scan` must be a valid `SiftScopeCursor` pointer.
pub(crate) unsafe fn sift_f2s_cursor_source(scan: *mut c_void) {
    // SAFETY: binds part source callbacks on `scan->source`.
    unsafe { sift_f2b_hook_cursor_source(scan) };
}

/// Replaces `sift_f2s_cursor_close` (`src/col/f2/scope/build_scan.c`).
///
/// # Safety
/// `scan` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_cursor_close(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: releases active part and closes spill file.
            unsafe { sift_f2b_hook_cursor_close_run(scan, eb) }
        })
    })
}

/// Replaces `sift_f2s_cursor_part` (`src/col/f2/scope/build_scan.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_cursor_part(
    scan: *mut c_void,
    i: u32,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: loads part `i` into cursor scratch context.
            unsafe { sift_f2b_hook_cursor_part_run(scan, i, out_ptr, eb) }
        })
    })
}

/// Replaces `sift_f2s_cursor_find` (`src/col/f2/scope/build_scan.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_cursor_find(
    scan: *mut c_void,
    g: u32,
    idx_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: binary-searches part owning global granule `g`.
            unsafe { sift_f2b_hook_cursor_find_run(scan, g, idx_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_cursor_begin_pass` (`src/col/f2/scope/build_scan.c`).
///
/// # Safety
/// `scan` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_cursor_begin_pass(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: closes cursor and zeroes pass stats.
            unsafe { sift_f2b_hook_cursor_begin_pass_run(scan, eb) }
        })
    })
}

/// Replaces `sift_f2s_scan` (`src/col/f2/scope/build_scan.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_scan(
    scan: *mut c_void,
    b: *mut c_void,
    excl_leaf: i32,
    dims: *const c_void,
    first: u32,
    end: u32,
    mem: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: scans granules `[first, end)` into builder `b`.
            unsafe { sift_f2b_hook_scan_run(scan, b, excl_leaf, dims, first, end, mem, eb) }
        })
    })
}

/* ---- 2. storage.c ---- */

/// Replaces `sift_scope_storage_ref` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// All pointers must be valid (`base` may be null).
pub(crate) unsafe fn sift_rs_f2b_storage_ref(
    storage: *const CSiftScopeStorage,
    base: *const c_void,
    ord: i32,
    ref_out: *mut *const CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: resolves scope ref from AM or plan snapshot.
            unsafe { sift_f2b_hook_storage_ref_run(storage, base, ord, ref_out, eb) }
        })
    })
}

/// Replaces `sift_scope_storage_open` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_storage_open(
    storage: *const CSiftScopeStorage,
    ord: i32,
    meta: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut sref: *const CSiftManifestScopeRef = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: resolves scope ref.
            unsafe { sift_f2b_hook_storage_ref_run(storage, ptr::null(), ord, &mut sref, eb) }
        })?;
        if sref.is_null() {
            // SAFETY: writes output.
            unsafe { *ok_out = false };
            return Ok(());
        }
        // SAFETY: `storage` is valid.
        let summaries = unsafe { (*storage).summaries };
        crate::guard::host_try(|eb| {
            // SAFETY: opens scope ref into `meta`.
            unsafe { sift_f2b_hook_storage_open_ref(summaries, sref, meta, flags, eb) }
        })?;
        // SAFETY: writes output.
        unsafe { *ok_out = true };
        Ok(())
    })
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Replaces `sift_scope_storage_publish` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_storage_publish(
    storage: *const CSiftScopeStorage,
    sref: *mut CSiftManifestScopeRef,
    expected: *const CSiftManifestScopeRef,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `storage` is valid.
    let summaries = unsafe { (*storage).summaries };
    // SAFETY: commits 1 scope ref via CAS.
    unsafe { sift_rs_f2b_commit_scopes_cas(summaries, sref, expected, 1, ok_out, err) }
}

/// Replaces `sift_f2s_write_sections` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// All pointers must be valid (`part` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_write_sections(
    rel: *mut c_void,
    ord: i32,
    sec: *const c_void,
    nsec: i32,
    gen_id: u64,
    nkeys: u32,
    part: *mut c_void,
    ref_out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: writes part sections through `BAS_BULKWRITE` ring.
            unsafe {
                sift_f2b_hook_write_sections_run(
                    rel, ord, sec, nsec, gen_id, nkeys, part, ref_out, eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_expect_refs` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_expect_refs(
    rel: *mut c_void,
    nscope: i32,
    out: *mut *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut old: *mut CSiftManifestScopeRef = ptr::null_mut();
        let mut n = 0i32;
        crate::guard::host_try(|eb| {
            // SAFETY: reads current manifest scope refs.
            unsafe { sift_f2b_hook_read_manifest_scopes(rel, &mut old, &mut n, eb) }
        })?;
        let alloc_n = nscope.max(1) as usize;
        let cur = host_palloc(alloc_n * size_of::<CSiftManifestScopeRef>(), true)?
            as *mut CSiftManifestScopeRef;
        for s in 0..(nscope.max(0) as usize) {
            // SAFETY: `s < alloc_n`.
            unsafe { (*cur.add(s)).scope_ord = s as u16 };
        }
        for i in 0..(n.max(0) as usize) {
            // SAFETY: `i < n`.
            let entry = unsafe { *old.add(i) };
            if i32::from(entry.scope_ord) < nscope {
                // SAFETY: `entry.scope_ord < nscope`.
                unsafe { *cur.add(usize::from(entry.scope_ord)) = entry };
            }
        }
        // SAFETY: frees `old` if non-null and writes output.
        unsafe {
            host_pfree(old as *mut c_void);
            *out = cur;
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_commit_scopes` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_commit_scopes(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    nrefs: i32,
    committed: *mut bool,
    released_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nrefs == 0 {
            // SAFETY: writes output.
            unsafe { *released_out = false };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: commits directory edit and releases replaced extents.
            unsafe {
                sift_f2b_hook_commit_scopes_run(rel, refs, nrefs, committed, released_out, eb)
            }
        })
    })
}

/// Replaces `sift_f2s_release_made_quiet` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// `rel` must be valid (`refs` may be null when `nrefs <= 0`).
pub(crate) unsafe extern "C" fn sift_f2s_release_made_quiet(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    nrefs: i32,
) {
    if refs.is_null() || nrefs <= 0 {
        return;
    }
    // SAFETY: releases uncommitted extents under `SIFT_PG_TRY_QUIET`.
    unsafe { sift_f2b_hook_release_made_quiet(rel, refs, nrefs) };
}

/// Replaces `sift_f2s_commit_scopes_cas` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_commit_scopes_cas(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    expect: *const CSiftManifestScopeRef,
    nrefs: i32,
    applied_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nrefs == 0 {
            // SAFETY: writes output.
            unsafe { *applied_out = true };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: performs CAS directory commit with rollback cleanup.
            unsafe {
                sift_f2b_hook_commit_scopes_cas_run(rel, refs, expect, nrefs, applied_out, eb)
            }
        })
    })
}

fn readiness_memo_eval(
    base: *mut c_void,
    summary: *mut c_void,
    snap: *mut c_void,
) -> Result<i32, sift_host::SiftError> {
    let (mut is_ser, mut is_mvcc, mut has_memo) = (false, false, false);
    let (mut epoch, mut inval) = (0u64, 0u64);
    let (mut base_oid, mut sum_oid, mut cid, mut snap_cid) = (0u32, 0u32, 0u32, 0u32);
    // SAFETY: reads memo/snapshot/inval environment.
    unsafe {
        sift_f2b_hook_readiness_env(
            base,
            summary,
            snap,
            &mut is_ser,
            &mut is_mvcc,
            &mut has_memo,
            &mut epoch,
            &mut base_oid,
            &mut sum_oid,
            &mut inval,
            &mut cid,
            &mut snap_cid,
        );
    }
    let key = ReadinessKey {
        base_oid,
        summary_oid: sum_oid,
        snap_ptr: snap as usize,
    };
    if has_memo {
        let hit = READINESS_MEMO.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.epoch != epoch {
                st.map.clear();
                st.epoch = epoch;
            }
            st.map.get(&key).and_then(|e| {
                if e.inval == inval && e.cid == cid && e.snap_cid == snap_cid {
                    Some(e.status)
                } else {
                    None
                }
            })
        });
        if let Some(status) = hit {
            return Ok(status);
        }
    }
    let mut status = SIFT_SCOPE_READY;
    crate::guard::host_try(|eb| {
        // SAFETY: evaluates readiness directly against PG catalog/manifest.
        unsafe { sift_f2b_hook_readiness_eval_uncached(base, summary, snap, &mut status, eb) }
    })?;
    if has_memo {
        READINESS_MEMO.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.epoch != epoch {
                st.map.clear();
                st.epoch = epoch;
            }
            st.map.insert(
                key,
                ReadinessVal {
                    inval,
                    cid,
                    snap_cid,
                    status,
                },
            );
        });
    }
    Ok(status)
}

/// Replaces `sift_f2s_readiness_memo` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// `rel`, `status_out`, and `err` must be valid pointers (`snap` may be null).
pub(crate) unsafe fn sift_rs_f2b_readiness_memo(
    rel: *mut c_void,
    snap: *mut c_void,
    status_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (mut is_ser, mut is_mvcc, mut has_memo) = (false, false, false);
        let (mut epoch, mut inval) = (0u64, 0u64);
        let (mut bo, mut so, mut cid, mut scid) = (0u32, 0u32, 0u32, 0u32);
        // SAFETY: checks isolation and snapshot type.
        unsafe {
            sift_f2b_hook_readiness_env(
                rel,
                ptr::null_mut(),
                snap,
                &mut is_ser,
                &mut is_mvcc,
                &mut has_memo,
                &mut epoch,
                &mut bo,
                &mut so,
                &mut inval,
                &mut cid,
                &mut scid,
            );
        }
        let status = if is_ser {
            SIFT_SCOPE_SERIALIZABLE
        } else if snap.is_null() || !is_mvcc {
            SIFT_SCOPE_SNAPSHOT
        } else {
            readiness_memo_eval(rel, ptr::null_mut(), snap)?
        };
        // SAFETY: writes output.
        unsafe { *status_out = status };
        Ok(())
    })
}

/// Replaces `sift_f2s_derived_readiness` (`src/col/f2/scope/storage.c`).
///
/// # Safety
/// `base`, `summary`, `status_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_derived_readiness(
    base: *mut c_void,
    summary: *mut c_void,
    snap: *mut c_void,
    status_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut base_status = SIFT_SCOPE_READY;
        crate::guard::host_try(|eb| {
            // SAFETY: checks base relation readiness.
            unsafe { sift_f2b_hook_base_readiness(base, snap, &mut base_status, eb) }
        })?;
        let status = if base_status != SIFT_SCOPE_READY {
            base_status
        } else {
            readiness_memo_eval(base, summary, snap)?
        };
        // SAFETY: writes output.
        unsafe { *status_out = status };
        Ok(())
    })
}

/* ---- 3. am_tail.c ---- */

/// Replaces `sift_scope_relocate_tail` (`src/col/f2/scope/am_tail.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_relocate_tail(
    index: *mut c_void,
    previous: *const c_void,
    guard: *mut c_void,
    skip_gen_from: u64,
    moved_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: relocates COW/idle tail extents below cut inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_relocate_tail_run(
                    index,
                    previous,
                    guard,
                    skip_gen_from,
                    moved_out,
                    eb,
                )
            }
        })
    })
}
