//! Thin C-ABI FFI adapter for `cur.c`, `am.c`, `bridge.c`, `scope.c`, and `twohop.c`
//! safe Rust state machines (`cur_twohop_exec.rs`).

use core::cell::RefCell;
use core::ffi::c_void;
use std::collections::HashSet;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::cur_twohop_exec::{
    BridgeLookupRec, CONN_STAMP_BYTES, LocatorKey, RangeResumeState, SCOPE_JOURNALS,
    ScopeRootRingCache, WatermarkState, apply_layout_base_bins, filter_unkept_edits,
    walk_bridge_coverage,
};
use sift_host::SiftError;

use super::CRelFileLocator;
use crate::f2_storage::cube::SiftMeasMaskC;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

thread_local! {
    static WATERMARK: RefCell<WatermarkState> = RefCell::new(WatermarkState::default());
    static RANGE_RESUME: RefCell<RangeResumeState> = RefCell::new(RangeResumeState::default());
    static SCOPE_ROOT_CACHE: RefCell<ScopeRootRingCache> = RefCell::new(ScopeRootRingCache::new());
}

#[inline]
fn to_loc(loc: CRelFileLocator) -> LocatorKey {
    LocatorKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}

unsafe fn read_meta_stamps(
    stamps_24: *const u8,
    nj: usize,
) -> [[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS] {
    let mut out = [[0u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS];
    if stamps_24.is_null() {
        return out;
    }
    let n = nj.min(SCOPE_JOURNALS);
    // SAFETY: `stamps_24` points to `SIFT_SCOPE_JOURNALS` 24-byte `SiftScopeStampImage` entries.
    let raw = unsafe { opt_slice(stamps_24, n * 24) };
    for j in 0..n {
        out[j].copy_from_slice(&raw[j * 24..j * 24 + CONN_STAMP_BYTES]);
    }
    out
}

unsafe fn read_conn_stamps(stamps_16: *const u8) -> [[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS] {
    let mut out = [[0u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS];
    if stamps_16.is_null() {
        return out;
    }
    // SAFETY: `stamps_16` points to `SIFT_SCOPE_JOURNALS` 16-byte `SiftConnStamp` entries.
    let raw = unsafe { opt_slice(stamps_16, SCOPE_JOURNALS * CONN_STAMP_BYTES) };
    for j in 0..SCOPE_JOURNALS {
        out[j].copy_from_slice(&raw[j * CONN_STAMP_BYTES..(j + 1) * CONN_STAMP_BYTES]);
    }
    out
}

unsafe fn write_conn_stamps(dst_16: *mut u8, stamps: &[[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS]) {
    // SAFETY: `dst_16` holds `SCOPE_JOURNALS * CONN_STAMP_BYTES` writable bytes.
    let dst = unsafe { opt_slice_mut(dst_16, SCOPE_JOURNALS * CONN_STAMP_BYTES) };
    for j in 0..SCOPE_JOURNALS {
        dst[j * CONN_STAMP_BYTES..(j + 1) * CONN_STAMP_BYTES].copy_from_slice(&stamps[j]);
    }
}

/// Checks `watermark_ahead_of_meta` (`cur.c`).
///
/// # Safety
/// `meta_stamps_24` points to `SiftScopeStampImage[nj]`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_watermark_ahead(
    loc: CRelFileLocator,
    gen_id: u64,
    meta_stamps_24: *const u8,
    nj: u32,
) -> bool {
    // SAFETY: caller provides `nj` 24-byte stamp images.
    let ms = unsafe { read_meta_stamps(meta_stamps_24, nj as usize) };
    WATERMARK.with(|w| {
        w.borrow()
            .ahead_of_meta(to_loc(loc), gen_id, &ms, nj as usize)
    })
}

/// Resolves journal stamps (`journal_stamps` / `sift_f2s_pairs_unchanged_stamps` in `cur.c`).
///
/// # Safety
/// `meta_stamps_24` points to `SiftScopeStampImage[nj]`; `out_stamps_16` holds `SiftConnStamp[3]`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_watermark_resolve(
    loc: CRelFileLocator,
    gen_id: u64,
    meta_stamps_24: *const u8,
    nj: u32,
    out_stamps_16: *mut u8,
) {
    // SAFETY: caller provides valid input/output stamp buffers.
    let ms = unsafe { read_meta_stamps(meta_stamps_24, nj as usize) };
    let res = WATERMARK.with(|w| {
        w.borrow()
            .resolve_stamps(to_loc(loc), gen_id, &ms, nj as usize)
    });
    // SAFETY: `out_stamps_16` holds 48 bytes.
    unsafe { write_conn_stamps(out_stamps_16, &res) };
}

/// Updates backend watermark (`refresh_edits_read` in `cur.c`).
///
/// # Safety
/// `stamps_16` holds `SiftConnStamp[3]`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_watermark_set(
    loc: CRelFileLocator,
    gen_id: u64,
    stamps_16: *const u8,
) {
    // SAFETY: `stamps_16` holds 48 bytes.
    let st = unsafe { read_conn_stamps(stamps_16) };
    WATERMARK.with(|w| w.borrow_mut().update(to_loc(loc), gen_id, st));
}

/// Records range-resume position (`sift_f2s_range_resume_record` in `cur.c`).
///
/// # Safety
/// `stamps_16` holds `SiftConnStamp[3]` when `has_stamps` is true.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_range_resume_record(
    loc: CRelFileLocator,
    ord: i32,
    gen_id: u64,
    after_member: i64,
    has_stamps: bool,
    stamps_16: *const u8,
) {
    let st = if has_stamps {
        // SAFETY: `stamps_16` holds 48 bytes when `has_stamps` is true.
        Some(unsafe { read_conn_stamps(stamps_16) })
    } else {
        None
    };
    RANGE_RESUME.with(|r| {
        r.borrow_mut()
            .record(to_loc(loc), ord, gen_id, after_member, st)
    });
}

/// Clears range-resume position (`sift_f2s_range_resume_clear` in `cur.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_range_resume_clear(loc: CRelFileLocator, ord: i32) {
    RANGE_RESUME.with(|r| r.borrow_mut().clear(to_loc(loc), ord));
}

/// Checks if range-resume matches `(loc, ord, meta_gen)` and outputs `(start_member, stamps_16)`.
///
/// # Safety
/// `start_member_out` and `stamps_16_out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_range_resume_match(
    loc: CRelFileLocator,
    ord: i32,
    meta_gen: u64,
    start_member_out: *mut i64,
    stamps_16_out: *mut u8,
) -> bool {
    let found = RANGE_RESUME.with(|r| r.borrow().match_start(to_loc(loc), ord, meta_gen));
    let Some((start, st)) = found else {
        return false;
    };
    // SAFETY: output pointers are writable.
    unsafe {
        *start_member_out = start;
        write_conn_stamps(stamps_16_out, &st);
    }
    true
}

/// Invalidates range-resume after journal movement (`sift_f2s_range_resume_start`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_range_resume_invalidate() {
    RANGE_RESUME.with(|r| r.borrow_mut().invalidate());
}

/// Filters unkept pair edits in place (`sift_f2s_pair_edits` in `cur.c`).
///
/// # Safety
/// `keys` covers `n`; `kept` covers `n` when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cur_filter_edits(
    keys: *mut i64,
    kept: *const bool,
    n: u32,
    nkeys_filter: u32,
) -> u32 {
    let nu = n as usize;
    // SAFETY: slices cover `nu` entries.
    let (ks, kopt) = unsafe {
        (
            opt_slice_mut(keys, nu),
            if kept.is_null() {
                None
            } else {
                Some(opt_slice(kept, nu))
            },
        )
    };
    filter_unkept_edits(ks, kopt, nkeys_filter) as u32
}

/// Looks up `(loc, link_blk, nlinks, link_gen)` in the 32-slot AM scope root ring cache (`am.c`).
///
/// # Safety
/// `header_out` covers `hdr_len` bytes; `root_out` covers `root_len` bytes; `found_out` writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_am_root_cache_get(
    loc: CRelFileLocator,
    link_blk: u32,
    nlinks: u32,
    link_gen: u64,
    header_out: *mut u8,
    hdr_len: usize,
    root_out: *mut u8,
    root_len: usize,
    found_out: *mut bool,
) -> bool {
    SCOPE_ROOT_CACHE.with(|c| {
        let cache = c.borrow();
        let Some((found, h, r)) = cache.lookup(to_loc(loc), link_blk, nlinks, link_gen) else {
            return false;
        };
        if h.len() != hdr_len || (found && r.len() != root_len) {
            return false;
        }
        // SAFETY: caller provides writable buffers matching `hdr_len` and `root_len`.
        unsafe {
            opt_slice_mut(header_out, hdr_len).copy_from_slice(h);
            if found {
                opt_slice_mut(root_out, root_len).copy_from_slice(r);
            }
            *found_out = found;
        }
        true
    })
}

/// Inserts an entry into the 32-slot AM scope root ring cache (`am.c`).
///
/// # Safety
/// `header` covers `hdr_len` bytes; `root` covers `root_len` bytes when `found` is true.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_am_root_cache_put(
    loc: CRelFileLocator,
    link_blk: u32,
    nlinks: u32,
    link_gen: u64,
    found: bool,
    header: *const u8,
    hdr_len: usize,
    root: *const u8,
    root_len: usize,
) {
    // SAFETY: caller provides valid byte slices.
    let (h, r) = unsafe {
        (
            opt_slice(header, hdr_len),
            if found {
                opt_slice(root, root_len)
            } else {
                &[]
            },
        )
    };
    SCOPE_ROOT_CACHE.with(|c| {
        c.borrow_mut()
            .insert(to_loc(loc), link_blk, nlinks, link_gen, found, h, r)
    });
}

/// Applies base-bins mask overrides onto `cfg` (`sift_f2_scope_layout_storage` in `scope.c`).
///
/// # Safety
/// `meta_bin_cuts` and `cfg_bin_cuts` cover `base_nmeas` `[f64; 2]` pairs; `cfg_bin_meas` writable.
pub(crate) unsafe fn sift_rs_f2b_layout_apply_base_bins(
    base_nmeas: u32,
    has_base_bins: bool,
    meta_bin_meas: SiftMeasMaskC,
    meta_bin_cuts: *const [f64; 2],
    cfg_bin_meas: *mut SiftMeasMaskC,
    cfg_bin_cuts: *mut [f64; 2],
) {
    let nb = base_nmeas as usize;
    // SAFETY: slices cover `nb` entries; `cfg_bin_meas` writable.
    unsafe {
        let mut bm = (*cfg_bin_meas).to_wire();
        let mc = opt_slice(meta_bin_cuts, nb);
        let cc = opt_slice_mut(cfg_bin_cuts, nb);
        apply_layout_base_bins(nb, has_base_bins, meta_bin_meas.to_wire(), mc, &mut bm, cc);
        *cfg_bin_meas = SiftMeasMaskC::from_wire(bm);
    }
}

pub type BridgeCovLookupFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    gen_id: u64,
    found_out: *mut bool,
    old_gens_out: *mut u64,
    old_rows_out: *mut u64,
    nold_out: *mut u32,
    new_gens_out: *mut u64,
    nnew_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Executes `sift_f2s_bridge_coverage` (`bridge.c`) graph walk in safe Rust.
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_bridge_coverage_walk(
    retired: *const u64,
    nretired: u32,
    live_gens: *const u64,
    nlive: u32,
    named_gens: *const u64,
    nnamed: u32,
    max_hops: u32,
    ctx: *mut c_void,
    lookup_cb: BridgeCovLookupFn,
    covered_out: *mut *mut u64,
    ncovered_out: *mut u32,
    unnamed_rows_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: slices bounded by caller counts.
        let (ret, live_sl, named_sl) = unsafe {
            (
                opt_slice(retired, nretired as usize),
                opt_slice(live_gens, nlive as usize),
                opt_slice(named_gens, nnamed as usize),
            )
        };
        let live: HashSet<u64> = live_sl.iter().copied().filter(|&g| g != 0).collect();
        let named: HashSet<u64> = named_sl.iter().copied().filter(|&g| g != 0).collect();
        let res = walk_bridge_coverage::<SiftError>(ret, &live, &named, max_hops, |gen_id| {
            let mut found = false;
            let mut old_gens = [0u64; 32];
            let mut old_rows = [0u64; 32];
            let mut new_gens = [0u64; 16];
            let (mut nold, mut nnew) = (0u32, 0u32);
            crate::guard::host_try(|eb| {
                // SAFETY: invokes SIFT_HOST_TRY-guarded C lookup callback.
                unsafe {
                    lookup_cb(
                        ctx,
                        gen_id,
                        &mut found,
                        old_gens.as_mut_ptr(),
                        old_rows.as_mut_ptr(),
                        &mut nold,
                        new_gens.as_mut_ptr(),
                        &mut nnew,
                        eb,
                    )
                }
            })?;
            if !found {
                return Ok(None);
            }
            let o = (0..(nold as usize).min(32))
                .map(|i| (old_gens[i], old_rows[i]))
                .collect();
            let n = new_gens[..(nnew as usize).min(16)].to_vec();
            Ok(Some(BridgeLookupRec {
                old_gens: o,
                new_gens: n,
            }))
        })?;
        match res {
            Some((cov, unnamed)) => {
                let ptr = super::scope_state_ffi::alloc_copy_host(&cov)?;
                // SAFETY: output pointers are writable.
                unsafe {
                    *covered_out = ptr;
                    *ncovered_out = cov.len() as u32;
                    *unnamed_rows_out = unnamed;
                    *ok_out = true;
                }
            }
            None => {
                // SAFETY: output pointers are writable.
                unsafe {
                    *covered_out = core::ptr::null_mut();
                    *ncovered_out = 0;
                    *ok_out = false;
                }
            }
        }
        Ok(())
    })
}
