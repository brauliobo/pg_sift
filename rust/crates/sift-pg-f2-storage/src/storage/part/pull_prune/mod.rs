use crate::f2::storage::abi::base::{CColPred, CPartDesc, CVariantExcSummary, sift_f2d_part_section};
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleView, CZone};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry};
use sift_pg_base::pg::mem::alloc_typed;

use crate::f2::storage::part::prune::{
    CF2TimeWin, SiftRsF2GranuleSpansArgs, sift_f2_entry_meets_time, sift_f2_entry_overlaps, sift_f2_l0_bounds_wanted,
    sift_f2_part_meets_time, sift_f2_part_overlaps, sift_f2_time_window, sift_f2_time_window_leaf,
    sift_rs_f2_granule_spans, sift_rs_f2_key_set,
};
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::col::{SIFT_COL_CMP_IN, SIFT_COL_CMP_KEY_EXISTS};
use sift_pg_base::zero::FromZeros;
pub mod abi;
use crate::f2::storage::abi::consts::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_CFILT_ALL_FALSE, SIFT_CFILT_BITS, SIFT_CFILT_WORDS,
    SIFT_PARTENTRY_HAS_COL_DELTA,
};
use abi::*;
const Z_NONE: c_int = 1;
const Z_ALL: c_int = 2;
use crate::f2::consts::SIFT_F2_ELEMS_MAYBE;
use crate::f2::storage::abi::consts::SIFT_SKIP_PRUNE;
const SIFT_F2_ELEMS_NONE_ZONE: c_int = 1;
use crate::f2::consts::SIFT_F2_ELEMS_NONE_DICT;
use crate::f2::storage::abi::consts::{SIFT_CHUNK_HAS_OVERFLOW, SIFT_ENC_PART_DICT};
const SIFT_PRED_SET_SIZE: usize = 88;
use crate::f2::consts::SEC_ZONES;
use crate::f2::storage::build::metadata_hooks::{
    sift_f2d_cfilt_compile, sift_f2d_elem_dict_none_try, sift_f2d_skip_kind_is_bloom, sift_f2d_zone_verdict_try,
    sift_r3_granule_filter_compressed_live, sift_rs_cdi_exceptions,
};
use crate::f2::storage::build::pruning_hooks::{
    sift_f2d_lazy_granule_load_try, sift_f2d_pin_daymask_try, sift_f2d_pin_exc_try, sift_f2d_skip_probe_kind_try,
};
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::schema_of;
pub(super) struct PullPruneView<'a> {
    pub index: &'a HostRel,
    pub part: Option<&'a sift_pg_col::host::types::CSiftPart>,
    pub preds: &'a [CColPred],
    pub elems: &'a [CColPred],
    pub elem_dict_none: &'a [bool],
    pub zone_tests: &'a [CSiftColPrune],
    pub exc: &'a [CVariantExcSummary],
    pub patch: &'a [CVariantExcSummary],
    pub router: Option<&'a sift_abi::handles::SiftScopeRouter>,
}
impl CSiftF2PullPrune {
    #[inline]
    pub(super) unsafe fn view(&self) -> PullPruneView<'_> {
        unsafe {
            let np = self.npred.max(0) as usize;
            let ne = self.nelem.max(0) as usize;
            PullPruneView {
                index: &*self.index,
                part: self.part.as_ref(),
                preds: sift_pg_base::guard::opt_slice(self.pred, np),
                elems: sift_pg_base::guard::opt_slice(self.elem, ne),
                elem_dict_none: sift_pg_base::guard::opt_slice(self.elem_dict_none, ne),
                zone_tests: sift_pg_base::guard::opt_slice(self.zone_tests, self.nzone_tests.max(0) as usize),
                exc: sift_pg_base::guard::opt_slice(self.exc, self.nexc.max(0) as usize),
                patch: sift_pg_base::guard::opt_slice(self.patch, self.npatch.max(0) as usize),
                router: self.router.cast::<sift_abi::handles::SiftScopeRouter>().as_ref(),
            }
        }
    }
}
fn exc_names(exc: &[CVariantExcSummary], g: u32, leaf: c_int) -> bool {
    exc.binary_search_by_key(&(g, leaf as u16), |e| (e.granule, e.col)).is_ok()
}
fn pr_has_exc(pr: &CSiftF2PullPrune, g: u32, leaf: c_int, is_key_exists: bool) -> bool {
    let pv = unsafe { pr.view() };
    let slice = if is_key_exists { pv.patch } else { pv.exc };
    !slice.is_empty() && exc_names(slice, g, leaf)
}
pub unsafe fn sift_rs_f2_pull_prune_begin(
    prr: &mut CSiftF2PullPrune,
    index: &HostRel,
    sr: &CSiftF2PullSpec,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *prr = sift_pg_base::zero::FromZeros::new_zeroed();
        let (npred, pred) = (sr.npred, sr.pred.cast::<CColPred>());
        prr.index = index.as_ptr();
        prr.npred = npred;
        prr.pred = pred;
        prr.nzone_tests = sr.nzones;
        prr.zone_tests = sr.zones;
        prr.nelem = sr.nelem_pred;
        prr.elem = sr.elem_pred;
        prr.possible = true;
        prr.router = sr.router;
        prr.psets = (crate::host::bindings().agg.sift_f2_pred_sets_new)(
            crate::storage::abi::base::sift_f2d_current_mcxt(),
            npred + sr.nelem_pred,
        )
        .cast();
        if npred == 0 {
            return Ok(());
        }
        let cf = alloc_typed::<CSiftCfiltPred>(npred as usize, false)?;
        let cf_ok = alloc_typed::<bool>(npred as usize, false)?;
        prr.cf = cf;
        prr.cf_ok = cf_ok;
        let schema = schema_of(index)?;
        let cols = schema.cols_ptr();
        for k in 0..(npred as usize) {
            let pk = pred.add(k);
            let cdef = cols.add((&*pk).col as usize).cast();
            let ok = sift_f2d_cfilt_compile(cf.add(k).cast(), cdef, pk);
            *cf_ok.add(k) = ok;
        }
        let f = sift_f2_rel(index.as_ptr());
        let ks_ok = sift_rs_f2_key_set(
            index,
            &*f.cast(),
            sift_pg_base::guard::opt_slice(pred, npred.max(0) as usize),
            &mut prr.keys,
        )?;
        let keys_ptr = ptr::from_mut(&mut prr.keys);
        let win_ptr = ptr::from_mut(&mut prr.win);
        let plan_ptr = ptr::from_mut(&mut prr.plan).cast();
        let tw_ok = ks_ok && sift_f2_time_window(f.cast(), pred, npred, win_ptr);
        crate::storage::part::marks::sift_f2_key_plan(f.cast(), cols.cast(), pred, npred, keys_ptr, plan_ptr);
        prr.possible = tw_ok && prr.plan.state != 1;
        Ok(())
    }
}
pub fn sift_f2_time_window_clean_flags(anchor_flags: u16, w: &CF2TimeWin) -> CF2TimeWin {
    let mut clean = *w;
    clean.ruse[0] &= (anchor_flags & SIFT_CDLA_DIRTY_TIME0) == 0;
    clean.ruse[1] &= (anchor_flags & SIFT_CDLA_DIRTY_TIME1) == 0;
    clean
}
pub unsafe fn sift_rs_f2_time_window_clean(
    index: &HostRel,
    e: &CSiftPartitionEntry,
    w: &CF2TimeWin,
) -> Result<CF2TimeWin, sift_host::SiftError> {
    unsafe {
        let mut dirty = 0u16;
        if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
            dirty = crate::manifest::mf::rt_parts::read_col_delta_inner(index, &*ptr::from_ref(e).cast())?.flags;
        }
        Ok(sift_f2_time_window_clean_flags(dirty, w))
    }
}
pub unsafe fn sift_rs_f2_pull_prune_entry(
    prr: &CSiftF2PullPrune,
    e: &CSiftPartitionEntry,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if prr.npred == 0 {
            return Ok(false);
        }
        let keys = &prr.keys;
        if !prr.possible || !sift_f2_entry_overlaps(e, keys) {
            return Ok(true);
        }
        let index = prr.view().index;
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        crate::f2::storage::l0::del::sift_r3_del_part_tail_read_try(
            index,
            &*ptr::from_ref(e).cast(),
            &mut *ptr::from_mut(&mut tv).cast(),
        )?;
        let cd_flags = if tv.has_col_delta { tv.col_delta.flags } else { 0 };
        let clean = sift_f2_time_window_clean_flags(cd_flags, &prr.win);
        let f = sift_f2_rel(index.as_ptr());
        let sig = sift_f2_spec_key_sig(ptr::from_ref(&(&*f).spec));
        Ok(!sift_f2_entry_meets_time(ptr::from_ref(e).cast(), &clean)
            && !sift_f2_l0_bounds_wanted(ptr::from_ref(&tv).cast(), keys, &prr.win, sig))
    }
}
pub unsafe fn sift_rs_f2_pull_prune_part(
    prr: &CSiftF2PullPrune,
    e: &CSiftPartitionEntry,
    d: &CPartDesc,
    st: Option<&mut CSiftF2PullStats>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let pv = prr.view();
        if prr.npred != 0 {
            let clean = sift_rs_f2_time_window_clean(pv.index, e, &prr.win)?;
            let keys = ptr::from_ref(&prr.keys);
            if !prr.possible
                || !sift_f2_part_overlaps(ptr::from_ref(d).cast(), keys)
                || !sift_f2_part_meets_time(ptr::from_ref(d).cast(), &clean)
            {
                return Ok(true);
            }
        }
        if let Some(router) = pv.router {
            let pgen = d.part_gen;
            let rptr = router.as_ptr();
            if !crate::f2::storage::cube::scope::sift_scope_router_wants_part(
                rptr.cast::<crate::storage::cube::scope::SiftScopeRouter>().as_ref(),
                pgen,
            ) {
                if let Some(stats) = st {
                    stats.granules_router_skipped +=
                        i64::from(crate::storage::cube::scope::sift_scope_router_part_ngranules(
                            rptr.cast::<crate::storage::cube::scope::SiftScopeRouter>().as_ref(),
                            pgen,
                        ));
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
}
mod open;
mod rows;
mod subgran;
pub use open::*;
pub use rows::*;
