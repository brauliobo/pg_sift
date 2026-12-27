//! Live C-ABI cutover for `src/col/f2/pull_prune.c`.

use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::col::{SIFT_COL_CMP_IN, SIFT_COL_CMP_KEY_EXISTS};
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{
    CPartDesc, CVariantExcSummary, pg_alloc, sift_f2d_part_section,
};
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleView, CZone};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::common::{err_from_buf, oom_err};
use crate::f2::storage::part::prune::{
    CF2TimeWin, sift_f2_entry_meets_time, sift_f2_entry_overlaps, sift_f2_l0_bounds_wanted,
    sift_f2_part_meets_time, sift_f2_part_overlaps, sift_f2_time_window, sift_f2_time_window_leaf,
    sift_rs_f2_granule_spans, sift_rs_f2_key_set,
};
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;

pub mod abi;
use abi::*;

use crate::f2::storage::abi::consts::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_CFILT_ALL_FALSE, SIFT_CFILT_BITS,
    SIFT_CFILT_WORDS, SIFT_PARTENTRY_HAS_COL_DELTA,
};
const Z_NONE: c_int = 1;
const Z_ALL: c_int = 2;
use crate::f2::storage::abi::consts::SIFT_SKIP_PRUNE;

use crate::f2::consts::SIFT_F2_ELEMS_MAYBE;
const SIFT_F2_ELEMS_NONE_ZONE: c_int = 1;

use crate::f2::consts::SIFT_F2_ELEMS_NONE_DICT;
use crate::f2::storage::abi::consts::{SIFT_CHUNK_HAS_OVERFLOW, SIFT_ENC_PART_DICT};
const SIFT_PRED_SET_SIZE: usize = 88;
use crate::f2::consts::SEC_ZONES;

use crate::f2::storage::build::pruning_hooks::{
    sift_f2d_daymask_overlaps, sift_f2d_key_plan_try, sift_f2d_lazy_granule_load_try,
    sift_f2d_part_tail_read_try, sift_f2d_pin_daymask_try, sift_f2d_pin_exc_try,
    sift_f2d_pin_zones_try, sift_f2d_pred_sets_new, sift_f2d_prune_leaves,
    sift_f2d_router_filter_spans, sift_f2d_router_part_ngranules, sift_f2d_router_wants,
    sift_f2d_router_wants_part, sift_f2d_skip_open_try, sift_f2d_skip_probe_kind_try,
    sift_f2d_skip_query_try,
};

use crate::f2::storage::build::metadata_hooks::{
    sift_f2d_cdi_exceptions_try, sift_f2d_cfilt_compile, sift_f2d_elem_dict_none_try,
    sift_f2d_granule_filter_live_try, sift_f2d_skip_kind_is_bloom, sift_f2d_zone_verdict_try,
};

use crate::f2::storage::root::stor_pg::{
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

pub unsafe fn sift_rs_f2_pull_prune_begin(
    pr: *mut c_void,
    index: *mut HostRel,
    spec: *const c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let prp = pr.cast::<CSiftF2PullPrune>();
        let (prr, sr) = {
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
        prr.psets = sift_f2d_pred_sets_new(npred + sr.nelem_pred);
        if npred == 0 {
            return Ok(());
        }
        let cf = pg_alloc(
            ptr::null_mut(),
            (npred as usize) * core::mem::size_of::<CSiftCfiltPred>(),
            false,
        )
        .cast::<CSiftCfiltPred>();
        let cf_ok = pg_alloc(ptr::null_mut(), npred as usize, false).cast::<bool>();
        if cf.is_null() || cf_ok.is_null() {
            return Err(oom_err());
        }
        prr.cf = cf;
        prr.cf_ok = cf_ok;
        let schema = sift_f2d_col_rel_schema(index);
        let cols = (*schema).cols;
        for k in 0..(npred as usize) {
            let pk = pred.add(k);
            let cdef = cols.add((*pk).col as usize).cast::<c_void>();
            let ok = sift_f2d_cfilt_compile(cf.add(k).cast::<c_void>(), cdef, pk);
            *cf_ok.add(k) = ok;
        }
        let f = sift_f2d_f2_rel(index);
        let keys_ptr = ptr::from_mut(&mut prr.keys);
        let win_ptr = ptr::from_mut(&mut prr.win);
        let plan_ptr = ptr::from_mut(&mut prr.plan).cast::<c_void>();
        let mut ks_ok = false;
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_f2_key_set(index, f.cast(), pred, npred, keys_ptr, &mut ks_ok, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let tw_ok = ks_ok && sift_f2_time_window(f.cast(), pred, npred, win_ptr);

        sift_f2d_key_plan_try(
            f.cast(),
            cols.cast::<c_void>(),
            pred,
            npred,
            keys_ptr,
            plan_ptr,
        )?;
        prr.possible = tw_ok && prr.plan.state != 1;
        Ok(())
    }
}

/// # Safety
/// `w` is readable.
pub unsafe fn sift_f2_time_window_clean_flags(
    anchor_flags: u16,
    w: *const CF2TimeWin,
) -> CF2TimeWin {
    // SAFETY: `w` is readable.
    let mut clean = unsafe { *w };
    clean.ruse[0] &= (anchor_flags & SIFT_CDLA_DIRTY_TIME0) == 0;
    clean.ruse[1] &= (anchor_flags & SIFT_CDLA_DIRTY_TIME1) == 0;
    clean
}

pub unsafe fn sift_rs_f2_time_window_clean(
    index: *mut HostRel,
    e: *const c_void,
    w: *const CF2TimeWin,
    out: *mut CF2TimeWin,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let eflags = (*e.cast::<CSiftPartitionEntry>()).flags;
        let mut dirty = 0u16;
        if (eflags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
            host_result!(sift_f2d_mf_read_col_delta_flags_try(index, e, &mut dirty))?;
        }
        *out = sift_f2_time_window_clean_flags(dirty, w);
        Ok(())
    }
}

pub unsafe fn sift_rs_f2_pull_prune_entry(
    pr: *const c_void,
    e: *const c_void,
    prune_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let prr = &*pr.cast::<CSiftF2PullPrune>();
        if prr.npred == 0 {
            *prune_out = false;
            return Ok(());
        }
        let keys = ptr::from_ref(&prr.keys);
        if !prr.possible || !sift_f2_entry_overlaps(e, keys) {
            *prune_out = true;
            return Ok(());
        }
        let index = prr.index;
        let tv: CSiftPartTailView = sift_pg_base::guard::host_out(
            core::mem::zeroed::<CSiftPartTailView>(),
            |output, eb| {
                sift_f2d_part_tail_read_try(index, e, ptr::from_mut(output).cast::<u8>(), eb)
            },
        )?;
        let cd_flags = if tv.has_col_delta {
            tv.col_delta.flags
        } else {
            0
        };
        let win_ptr = ptr::from_ref(&prr.win);
        let clean = sift_f2_time_window_clean_flags(cd_flags, win_ptr);
        let f = sift_f2d_f2_rel(index);
        let sig = sift_f2_spec_key_sig(ptr::from_ref(&(*f).spec));
        let prune = !sift_f2_entry_meets_time(e, &clean)
            && !sift_f2_l0_bounds_wanted(ptr::from_ref(&tv).cast::<c_void>(), keys, win_ptr, sig);
        *prune_out = prune;
        Ok(())
    }
}

pub unsafe fn sift_rs_f2_pull_prune_part(
    pr: *const c_void,
    e: *const c_void,
    d: *const c_void,
    st_ptr: *mut c_void,
    prune_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let prr = &*pr.cast::<CSiftF2PullPrune>();
        if prr.npred != 0 {
            let win_ptr = ptr::from_ref(&prr.win);
            let mut clean = CF2TimeWin::default();
            sift_rs_f2_time_window_clean(prr.index, e, win_ptr, &mut clean)?;
            let keys = ptr::from_ref(&prr.keys);
            if !prr.possible
                || !sift_f2_part_overlaps(d, keys)
                || !sift_f2_part_meets_time(d, &clean)
            {
                *prune_out = true;
                return Ok(());
            }
        }
        let router = prr.router;
        if !router.is_null() {
            let pgen = (*d.cast::<CPartDesc>()).part_gen;
            if !sift_f2d_router_wants_part(router, pgen) {
                if !st_ptr.is_null() {
                    let add = sift_f2d_router_part_ngranules(router, pgen) as i64;
                    (*st_ptr.cast::<CSiftF2PullStats>()).granules_router_skipped += add;
                }
                *prune_out = true;
                return Ok(());
            }
        }
        *prune_out = false;
        Ok(())
    }
}

mod open;
mod rows;
pub use open::*;
pub use rows::*;
