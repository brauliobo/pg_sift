use crate::common::host_free_ptr;
use crate::preagg::core::source_live::read_dv_mask64;
use crate::scan::layout::ScanState;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostF2Scan, HostRel};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_bridge_stream::{
    sift_f2_bridge_granule_excluded, sift_f2_bridge_part_excluded, sift_f2_bridge_probe_rows,
    sift_f2_tid_range_excludes,
};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in};
use sift_pg_col::host::types::CTidIndexEntry;
use sift_pg_col::host::types::part::CLazyGranule;
use sift_pg_f2_storage::manifest::col_delta_idx::patch::sift_rs_cdi_remap_tids;
use sift_pg_f2_storage::storage::abi::consts::SIFT_COL_TID_IDX;
use sift_pg_f2_storage::storage::abi::granule::CGranuleView;
use sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_map_granule;
use sift_pg_f2_storage::storage::granule::core::sift_rs_granule_tids_head;
use sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_lazy_granule_load;
const _: () = {
    assert!(size_of::<CSiftTidIndexEntry>() == 24);
};
use crate::common::sift_f2e_pg_pdel_idx_has;
crate::scan::pg_safe_fns! {
    pub sift_f2_scan_part_skip(s: &HostF2Scan, has_col_delta: bool, d: &CSiftPartDesc) -> bool => {
        let state = ScanState::of(s);
        let bridge = state.bridge.get();
        if !bridge.is_null() && sift_f2_bridge_part_excluded(&*bridge.cast(), d.tid_min, d.tid_max, has_col_delta) {
            if let Some(skipped) = state.bridge_parts_skipped.get().as_mut() {
                *skipped += 1;
            }
            return true;
        }
        tid_range_excludes_bounds(state, has_col_delta, d.tid_min, d.tid_max)
    };
}
crate::scan::pg_safe_fns! {
    pub sift_f2_scan_bridge_granule_miss(s: &HostF2Scan, remapped: bool, te: &CTidIndexEntry) -> bool => {
        let state = ScanState::of(s);
        if !sift_f2_bridge_granule_excluded(state.bridge.get(), remapped, te.tid_min, te.tid_max, te.blk_bloom) {
            return false;
        }
        if let Some(grans) = state.grans.get().as_mut() {
            grans.pruned_search += 1;
        }
        if let Some(skipped) = state.bridge_skipped.get().as_mut() {
            *skipped += 1;
        }
        true
    };
}
fn tid_range_excludes_bounds(state: &ScanState, remapped: bool, tid_min: u64, tid_max: u64) -> bool {
    state.tid_range.get()
        && sift_f2_tid_range_excludes(state.tid_lo.get(), state.tid_hi.get(), remapped, tid_min, tid_max)
}
pub fn sift_f2_scan_tid_granule_miss(s: &HostF2Scan, remapped: bool, te: &CTidIndexEntry) -> bool {
    tid_range_excludes_bounds({ ScanState::of(s) }, remapped, te.tid_min, te.tid_max)
}
#[derive(Debug)]
pub struct SiftF2ScanBridgeProbeArgs {
    pub rel: *mut HostRel,
    pub s: *mut sift_abi::HostF2Scan,
    pub cd_map: *const c_void,
    pub g: u32,
    pub lg: *mut c_void,
    pub v: *const c_void,
    pub dg: *const c_void,
    pub px: *const sift_abi::HostPendingIndex,
    pub pend_hit: bool,
    pub snap: *mut sift_abi::HostSnap,
    pub active: *mut u64,
    pub tids_out: *mut *mut u64,
    pub dead_out: *mut u64,
    pub any_dead_out: *mut bool,
    pub dv_done_out: *mut bool,
}
pub fn sift_f2_scan_bridge_probe(
    SiftF2ScanBridgeProbeArgs {
        rel,
        s,
        cd_map,
        g,
        lg,
        v,
        dg,
        px,
        pend_hit,
        snap,
        active,
        tids_out,
        dead_out,
        any_dead_out,
        dv_done_out,
    }: SiftF2ScanBridgeProbeArgs,
) -> Result<c_int, SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(tids_out, ptr::null_mut());
        sift_pg_base::guard::write_opt(any_dead_out, false);
        sift_pg_base::guard::write_opt(dv_done_out, false);
        let Some(state) = s.cast::<ScanState>().as_ref() else {
            return Ok(0);
        };
        let lg = lg.cast::<CLazyGranule>();
        let n = (*lg).gd.nrows as c_int;
        if state.bridge.get().is_null() {
            if let Some(grans) = state.grans.get().as_mut()
                && state.preloaded.get().is_null()
            {
                grans.scanned += 1;
            }
            return Ok(n);
        }
        let nalloc = n.max(1) as usize;
        let tids = alloc_typed::<u64>(nalloc, false)?;

        let mut dead_local = [0u64; SIFT_DV_MASK_WORDS];
        let dead = if dead_out.is_null() { dead_local.as_mut_ptr() } else { dead_out };
        let v = v.cast::<CGranuleView>();
        let bytes_comp = sift_r3_lazy_granule_load(&*rel, &mut *lg, &[SIFT_COL_TID_IDX])?;
        sift_rs_granule_tids_head(&*v, sift_pg_base::guard::opt_slice_mut(tids, n as usize))?;
        let patches = sift_cdi_map_granule(cd_map.cast(), g);
        if !patches.is_null() {
            sift_rs_cdi_remap_tids(&*patches, sift_pg_base::guard::opt_slice_mut(tids, n as usize))?;
        }
        let any_dead = !dg.is_null() && read_dv_mask64(&*dg.cast(), snap.as_ref(), &mut *dead.cast())? > 0;
        sift_pg_base::guard::write_opt(any_dead_out, any_dead);
        sift_pg_base::guard::write_opt(dv_done_out, true);
        let bscores = alloc_typed::<f32>(nalloc, false)?;
        state.bscores.set(bscores);
        let cb = pend_hit.then_some(|tid| sift_f2e_pg_pdel_idx_has(px, tid));
        let kept = sift_f2_bridge_probe_rows(
            state.bridge.get(),
            tids,
            n,
            if any_dead { dead } else { ptr::null() },
            cb,
            active,
            bscores,
        );
        if let Some(grans) = state.grans.get().as_mut() {
            grans.bytes_compressed += bytes_comp;
            grans.bridge_rows += kept as u64;
            if kept > 0 {
                grans.scanned += 1;
            } else {
                grans.pruned_search += 1;
            }
        }
        if let Some(skipped) = state.bridge_skipped.get().as_mut()
            && kept == 0
        {
            *skipped += 1;
        }
        if kept > 0 && !tids_out.is_null() {
            *tids_out = tids;
        } else {
            host_free_ptr(tids);
        }
        Ok(kept)
    }
}
crate::scan::pg_safe_fns! {
    pub sift_f2_scan_slab_bridge(s: &HostF2Scan, tids: &[u64]) -> Result<Option<ptr::NonNull<u64>>, SiftError> => {
        let state = ScanState::of(s);
        let bridge = state.bridge.get();
        if bridge.is_null() {
            return Ok(None);
        }
        let mask = alloc_typed_in::<u64>(state.cx.get(), tids.len().div_ceil(64) + 1, false)?;
        let bscores = alloc_typed_in::<f32>(state.cx.get(), tids.len().max(1), false)?;
        state.bscores.set(bscores);
        sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_vec(
            bridge.cast(),
            tids.as_ptr(),
            ptr::null(),
            tids.len() as c_int,
            mask,
            bscores,
        );
        Ok(ptr::NonNull::new(mask))
    };
}
pub extern "C" fn sift_f2_scan_append_ext(s: Option<&mut sift_abi::HostF2Scan>, kept: c_int) -> c_int {
    let Some(s) = s else {
        return kept;
    };
    let state = ScanState::of(s);
    let (preds, ext_preds, n) = (state.preds.get(), state.ext_preds.get(), state.n_ext_preds.get());
    if n > 0 && !preds.is_null() && !ext_preds.is_null() {
        let (ku, nu) = (kept.max(0) as usize, n as usize);
        unsafe {
            let dst = &mut sift_pg_base::guard::opt_slice_mut(preds.cast_mut(), ku + nu)[ku..];
            dst.copy_from_slice(sift_pg_base::guard::opt_slice(ext_preds, nu));
        }
    }
    kept + n
}
