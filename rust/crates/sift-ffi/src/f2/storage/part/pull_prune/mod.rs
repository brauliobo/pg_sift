//! Live C-ABI cutover for `src/col/f2/pull_prune.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::{SIFT_COLOP_IN, SIFT_COLOP_KEY_EXISTS};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::SiftSectionTag;

use crate::f2d_storage_ffi::abi::{
    CPartDesc, CVariantExcSummary, pg_alloc, pg_free, sift_f2d_part_section,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CGranuleView, CZone};
use crate::f2d_storage_ffi::prune_ffi::{
    CF2TimeWin, sift_f2_entry_meets_time, sift_f2_entry_overlaps, sift_f2_l0_bounds_wanted,
    sift_f2_part_meets_time, sift_f2_part_overlaps, sift_f2_time_window, sift_f2_time_window_leaf,
    sift_rs_f2_granule_spans, sift_rs_f2_key_set,
};
use crate::f2d_storage_ffi::{err_from_buf, oom_err};
use crate::ffi_guard;

pub mod abi;
use abi::*;

use crate::f2::storage::abi::consts::SIFT_CDLA_DIRTY_TIME0;
use crate::f2::storage::abi::consts::SIFT_CDLA_DIRTY_TIME1;
use crate::f2::storage::abi::consts::SIFT_CFILT_ALL_FALSE;
use crate::f2::storage::abi::consts::SIFT_CFILT_BITS;
use crate::f2::storage::abi::consts::SIFT_CFILT_WORDS;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
const Z_NONE: c_int = 1;
const Z_ALL: c_int = 2;
use crate::f2::storage::abi::consts::SIFT_SKIP_PRUNE;
const SIFT_F2_ELEMS_MAYBE: c_int = 0;
const SIFT_F2_ELEMS_NONE_ZONE: c_int = 1;
const SIFT_F2_ELEMS_NONE_DICT: c_int = 2;
use crate::f2::storage::abi::consts::SIFT_CHUNK_HAS_OVERFLOW;
use crate::f2::storage::abi::consts::SIFT_ENC_PART_DICT;
const SIFT_PRED_SET_SIZE: usize = 88;
#[allow(unused_imports)]
use crate::f2::consts::SEC_ZONES;

use crate::r3_f2_gp_ffi::f2d_rust_hooks_b::{
    sift_f2d_daymask_overlaps, sift_f2d_key_plan_try, sift_f2d_lazy_granule_load_try,
    sift_f2d_part_tail_read_try, sift_f2d_pin_daymask_try, sift_f2d_pin_exc_try,
    sift_f2d_pin_zones_try, sift_f2d_pred_sets_new, sift_f2d_prune_leaves,
    sift_f2d_router_filter_spans, sift_f2d_router_part_ngranules, sift_f2d_router_wants,
    sift_f2d_router_wants_part, sift_f2d_skip_open_try, sift_f2d_skip_probe_kind_try,
    sift_f2d_skip_query_try,
};

use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::{
    sift_f2d_cdi_exceptions_try, sift_f2d_cfilt_compile, sift_f2d_elem_dict_none_try,
    sift_f2d_granule_filter_live_try, sift_f2d_skip_kind_is_bloom, sift_f2d_zone_verdict_try,
};

use crate::f2d_storage_ffi::stor_pg::{
    sift_f2d_col_rel_schema, sift_f2d_f2_rel, sift_f2d_mask_and_gran,
    sift_f2d_mf_read_col_delta_flags_try, sift_f2d_part_cfilt_try, sift_f2d_prune_exclude_part_try,
};

fn exc_names(exc: *const CVariantExcSummary, n: c_int, g: u32, leaf: c_int) -> bool {
    if exc.is_null() || n <= 0 {
        return false;
    }
    // SAFETY: `exc` holds `n` sorted entries.
    let s = unsafe { slice::from_raw_parts(exc, n as usize) };
    let key = (g, leaf as u16);
    s.binary_search_by_key(&key, |e| (e.granule, e.col)).is_ok()
}

fn pr_has_exc(pr: &CSiftF2PullPrune, g: u32, leaf: c_int, is_key_exists: bool) -> bool {
    if is_key_exists {
        exc_names(pr.patch, pr.npatch, g, leaf)
    } else {
        exc_names(pr.exc, pr.nexc, g, leaf)
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_pull_prune_begin`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pull_prune_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_begin(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *const c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_1, |eb| sift_rs_f2_pull_prune_begin(p_0, p_1, p_2, eb))
    };
}

pub unsafe extern "C" fn sift_rs_f2_pull_prune_begin(
    pr: *mut c_void,
    index: *mut c_void,
    spec: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let prp = pr.cast::<CSiftF2PullPrune>();
        // SAFETY: zeroes `SiftF2PullPrune` and reads `SiftF2PullSpec`.
        let (prr, sr) = unsafe {
            ptr::write_bytes(prp, 0, 1);
            (&mut *prp, &*spec.cast::<CSiftF2PullSpec>())
        };
        let npred = sr.npred;
        let pred = sr.pred;
        prr.index = index;
        prr.npred = npred;
        prr.pred = pred;
        prr.nzone_tests = sr.nzones;
        prr.zone_tests = sr.zones;
        prr.nelem = sr.nelem_pred;
        prr.elem = sr.elem_pred;
        prr.possible = true;
        prr.router = sr.router;
        // SAFETY: allocates predicate set array.
        prr.psets = unsafe { sift_f2d_pred_sets_new(npred + sr.nelem_pred) };
        if npred == 0 {
            return Ok(());
        }
        // SAFETY: allocates `cf` and `cf_ok` in CurrentMemoryContext.
        let cf = unsafe {
            pg_alloc(
                ptr::null_mut(),
                (npred as usize) * core::mem::size_of::<CSiftCfiltPred>(),
                false,
            )
        }
        .cast::<CSiftCfiltPred>();
        // SAFETY: allocates `cf_ok`.
        let cf_ok = unsafe { pg_alloc(ptr::null_mut(), npred as usize, false) }.cast::<bool>();
        if cf.is_null() || cf_ok.is_null() {
            return Err(oom_err());
        }
        prr.cf = cf;
        prr.cf_ok = cf_ok;
        // SAFETY: reads schema and F2 rel.
        let schema = unsafe { sift_f2d_col_rel_schema(index) }.cast::<CSiftColSchema>();
        // SAFETY: `schema` points to a valid `SiftColSchema`.
        let cols = unsafe { (*schema).cols };
        for k in 0..(npred as usize) {
            // SAFETY: `k < npred`.
            let pk = unsafe { pred.add(k) };
            // SAFETY: `(*pk).col` indexes `cols`.
            let cdef = unsafe { cols.add((*pk).col as usize) }.cast::<c_void>();
            // SAFETY: compiles compressed filter predicate.
            let ok = unsafe { sift_f2d_cfilt_compile(cf.add(k).cast::<c_void>(), cdef, pk) };
            // SAFETY: `k < npred`.
            unsafe { *cf_ok.add(k) = ok };
        }
        // SAFETY: reads `SiftF2Rel`.
        let f = unsafe { sift_f2d_f2_rel(index) };
        let keys_ptr = ptr::from_mut(&mut prr.keys);
        let win_ptr = ptr::from_mut(&mut prr.win);
        let plan_ptr = ptr::from_mut(&mut prr.plan).cast::<c_void>();
        let mut ks_ok = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: builds key set.
        let st = unsafe {
            sift_rs_f2_key_set(index, f.cast(), pred, npred, keys_ptr, &mut ks_ok, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: narrows time window.
        let tw_ok = ks_ok && unsafe { sift_f2_time_window(f.cast(), pred, npred, win_ptr) };
        let mut keb = SiftErrBuf::zeroed();
        // SAFETY: builds key plan under SIFT_HOST_TRY.
        let kst = unsafe {
            sift_f2d_key_plan_try(
                f.cast(),
                cols.cast::<c_void>(),
                pred,
                npred,
                keys_ptr,
                plan_ptr,
                &mut keb,
            )
        };
        if kst != SiftStatus::Ok {
            return Err(err_from_buf(kst, &keb));
        }
        prr.possible = tw_ok && prr.plan.state != 1;
        Ok(())
    })
}

/// # Safety
/// `w` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_time_window_clean_flags(
    anchor_flags: u16,
    w: *const CF2TimeWin,
) -> CF2TimeWin {
    // SAFETY: `w` is readable.
    let mut clean = unsafe { *w };
    clean.ruse[0] &= (anchor_flags & SIFT_CDLA_DIRTY_TIME0) == 0;
    clean.ruse[1] &= (anchor_flags & SIFT_CDLA_DIRTY_TIME1) == 0;
    clean
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_time_window_clean`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_time_window_clean(
    index: *mut c_void,
    e: *const c_void,
    w: *const CF2TimeWin,
) -> CF2TimeWin {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(index, CF2TimeWin::default(), |out, eb| {
            sift_rs_f2_time_window_clean(index, e, w, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_time_window_clean(
    index: *mut c_void,
    e: *const c_void,
    w: *const CF2TimeWin,
    out: *mut CF2TimeWin,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `e` points to a valid `SiftPartitionEntry`.
        let eflags = unsafe { (*e.cast::<CSiftPartitionEntry>()).flags };
        let mut dirty = 0u16;
        if (eflags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: reads column delta anchor flags under SIFT_HOST_TRY.
                unsafe { sift_f2d_mf_read_col_delta_flags_try(index, e, &mut dirty, eb) }
            })?;
        }
        // SAFETY: computes clean window and writes output.
        unsafe { *out = sift_f2_time_window_clean_flags(dirty, w) };
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_pull_prune_entry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_entry(pr: *const c_void, e: *const c_void) -> bool {
    let idx = unsafe { (*pr.cast::<CSiftF2PullPrune>()).index };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(idx, false, |b, eb| {
            sift_rs_f2_pull_prune_entry(pr, e, b, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pull_prune_entry(
    pr: *const c_void,
    e: *const c_void,
    prune_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pr` points to a valid `SiftF2PullPrune`.
        let prr = unsafe { &*pr.cast::<CSiftF2PullPrune>() };
        if prr.npred == 0 {
            // SAFETY: `prune_out` is writable.
            unsafe { *prune_out = false };
            return Ok(());
        }
        let keys = ptr::from_ref(&prr.keys);
        // SAFETY: C-ABI pointers and verified offsets.
        if !prr.possible || !unsafe { sift_f2_entry_overlaps(e, keys) } {
            // SAFETY: `prune_out` is writable.
            unsafe { *prune_out = true };
            return Ok(());
        }
        let index = prr.index;
        // SAFETY: `CSiftPartTailView` is a plain-old-data C struct valid when zeroed.
        let mut tv: CSiftPartTailView = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: reads part tail view under SIFT_HOST_TRY.
            unsafe {
                sift_f2d_part_tail_read_try(index, e, ptr::from_mut(&mut tv).cast::<u8>(), eb)
            }
        })?;
        let cd_flags = if tv.has_col_delta {
            // `SiftColDeltaAnchor.flags` is u16 at offset 12 (word 1, bits 32..48).
            ((tv.col_delta[1] >> 32) & 0xFFFF) as u16
        } else {
            0
        };
        let win_ptr = ptr::from_ref(&prr.win);
        // SAFETY: cleans time window.
        let clean = unsafe { sift_f2_time_window_clean_flags(cd_flags, win_ptr) };
        // SAFETY: reads `SiftF2Rel`.
        let f = unsafe { sift_f2d_f2_rel(index) }.cast::<CSiftF2Rel>();
        // SAFETY: computes key sig for L0 bounds check.
        let sig = unsafe { sift_f2_spec_key_sig(ptr::from_ref(&(*f).spec).cast::<c_void>()) };
        // SAFETY: checks entry time and L0 bounds.
        let prune = !unsafe { sift_f2_entry_meets_time(e, &clean) }
            && !unsafe {
                sift_f2_l0_bounds_wanted(ptr::from_ref(&tv).cast::<c_void>(), keys, win_ptr, sig)
            };
        // SAFETY: `prune_out` is writable.
        unsafe { *prune_out = prune };
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_pull_prune_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_prune_part(
    pr: *const c_void,
    e: *const c_void,
    d: *const c_void,
    st_ptr: *mut c_void,
) -> bool {
    let idx = unsafe { (*pr.cast::<CSiftF2PullPrune>()).index };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(idx, false, |b, eb| {
            sift_rs_f2_pull_prune_part(pr, e, d, st_ptr, b, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_pull_prune_part(
    pr: *const c_void,
    e: *const c_void,
    d: *const c_void,
    st_ptr: *mut c_void,
    prune_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pr` points to a valid `SiftF2PullPrune`.
        let prr = unsafe { &*pr.cast::<CSiftF2PullPrune>() };
        if prr.npred != 0 {
            let win_ptr = ptr::from_ref(&prr.win);
            let mut clean = CF2TimeWin::default();
            crate::guard::host_try(|eb| {
                // SAFETY: reads clean time window.
                unsafe { sift_rs_f2_time_window_clean(prr.index, e, win_ptr, &mut clean, eb) }
            })?;
            let keys = ptr::from_ref(&prr.keys);
            if !prr.possible
                // SAFETY: C-ABI pointers and verified offsets.
                || !unsafe { sift_f2_part_overlaps(d, keys) }
                // SAFETY: C-ABI pointers and verified offsets.
                || !unsafe { sift_f2_part_meets_time(d, &clean) }
            {
                // SAFETY: `prune_out` is writable.
                unsafe { *prune_out = true };
                return Ok(());
            }
        }
        let router = prr.router;
        if !router.is_null() {
            // SAFETY: `d` points to a valid `SiftPartDesc`.
            let pgen = unsafe { (*d.cast::<CPartDesc>()).part_gen };
            // SAFETY: C-ABI pointers and verified offsets.
            if !unsafe { sift_f2d_router_wants_part(router, pgen) } {
                if !st_ptr.is_null() {
                    // SAFETY: updates `SiftF2PullStats.granules_router_skipped`.
                    let add = unsafe { sift_f2d_router_part_ngranules(router, pgen) } as i64;
                    // SAFETY: `st_ptr` points to a valid `SiftF2PullStats`.
                    unsafe { (*st_ptr.cast::<CSiftF2PullStats>()).granules_router_skipped += add };
                }
                // SAFETY: `prune_out` is writable.
                unsafe { *prune_out = true };
                return Ok(());
            }
        }
        // SAFETY: `prune_out` is writable.
        unsafe { *prune_out = false };
        Ok(())
    })
}

mod open;
mod rows;
pub use open::*;
pub use rows::*;
