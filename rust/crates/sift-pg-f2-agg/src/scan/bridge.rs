use crate::common::host_free_ptr;
use crate::preagg::core::source_live::read_dv_mask64;
use crate::scan::layout::ScanState;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
pub use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_host::SiftError;
use sift_pg_agg_exec::f2_bridge_stream::{
    sift_f2_bridge_granule_excluded, sift_f2_bridge_part_excluded, sift_f2_bridge_probe_rows, sift_f2_bridge_slab_rows,
    sift_f2_tid_range_excludes,
};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in};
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
#[inline]
pub(crate) unsafe fn sift_cdi_map_remaps(cd_map: *const c_void, g: u32) -> bool {
    unsafe {
        sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_map_remaps(
            cd_map.cast::<sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaPartMap>().as_ref(),
            g,
        )
    }
}
unsafe extern "C" fn pend_dead_cb(arg: *mut c_void, tid: u64) -> bool {
    unsafe { sift_f2e_pg_pdel_idx_has(arg.cast(), tid) }
}
pub unsafe fn sift_f2_scan_bridge_part_skip(
    s: *mut sift_abi::HostF2Scan,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
) -> bool {
    unsafe {
        let (Some(state), Some(d)) = (s.cast::<ScanState>().as_ref(), d.as_ref()) else {
            return false;
        };
        if state.bridge.get().is_null()
            || !sift_f2_bridge_part_excluded(state.bridge.get(), d.tid_min, d.tid_max, has_col_delta)
        {
            return false;
        }
        if let Some(skipped) = state.bridge_parts_skipped.get().as_mut() {
            *skipped += 1;
        }
        true
    }
}
pub unsafe fn sift_f2_scan_bridge_granule_miss(
    s: *mut sift_abi::HostF2Scan,
    cd_map: *const c_void,
    g: u32,
    tix: *const CSiftTidIndexEntry,
) -> bool {
    unsafe {
        if s.is_null() || tix.is_null() {
            return false;
        }
        let state = ScanState::of(s);
        let te = &*tix.add(g as usize);
        let remapped = sift_cdi_map_remaps(cd_map, g);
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
    }
}
fn tid_range_excludes_bounds(state: &ScanState, remapped: bool, tid_min: u64, tid_max: u64) -> bool {
    state.tid_range.get()
        && sift_f2_tid_range_excludes(state.tid_lo.get(), state.tid_hi.get(), remapped, tid_min, tid_max)
}
pub unsafe fn sift_f2_scan_tid_part_skip(
    s: *const sift_abi::HostF2Scan,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
) -> bool {
    match unsafe { (s.cast::<ScanState>().as_ref(), d.as_ref()) } {
        (Some(state), Some(d)) => tid_range_excludes_bounds(state, has_col_delta, d.tid_min, d.tid_max),
        _ => false,
    }
}
pub unsafe fn sift_f2_scan_tid_granule_miss(
    s: *const sift_abi::HostF2Scan,
    cd_map: *const c_void,
    g: u32,
    tix: *const CSiftTidIndexEntry,
) -> bool {
    if s.is_null() || tix.is_null() {
        return false;
    }
    let (state, te, remapped) = unsafe { (ScanState::of(s), &*tix.add(g as usize), sift_cdi_map_remaps(cd_map, g)) };
    tid_range_excludes_bounds(state, remapped, te.tid_min, te.tid_max)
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
pub unsafe fn sift_f2_scan_bridge_probe(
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
        let mut bytes_comp = 0;
        sift_r3_lazy_granule_load(rel, lg, &SIFT_COL_TID_IDX, 1, &mut bytes_comp)?;
        sift_rs_granule_tids_head(v, c_int::from((*(*v).hdr).nrows), tids)?;
        let patches = sift_cdi_map_granule(cd_map.cast(), g);
        if !patches.is_null() {
            sift_rs_cdi_remap_tids(patches, tids, n)?;
        }
        let any_dead = !dg.is_null() && read_dv_mask64(dg, snap.as_ref(), &mut *dead.cast())? > 0;
        sift_pg_base::guard::write_opt(any_dead_out, any_dead);
        sift_pg_base::guard::write_opt(dv_done_out, true);
        let bscores = alloc_typed::<f32>(nalloc, false)?;
        state.bscores.set(bscores);
        let cb = if pend_hit { Some(pend_dead_cb as _) } else { None };
        let kept = sift_f2_bridge_probe_rows(
            state.bridge.get(),
            tids,
            n,
            if any_dead { dead } else { ptr::null() },
            cb,
            crate::common::host_arg(px),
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
pub unsafe fn sift_f2_scan_slab_bridge(s: *mut sift_abi::HostF2Scan, tids: *const u64, n: c_int) -> *mut u64 {
    let result = (|| -> Result<*mut u64, SiftError> {
        Ok(unsafe {
            let Some(state) = s.cast::<ScanState>().as_ref().filter(|state| !state.bridge.get().is_null()) else {
                return Ok(ptr::null_mut());
            };
            let mwords = ((n.max(0) as usize).div_ceil(64)) + 1;
            let mask = alloc_typed_in::<u64>(state.cx.get(), mwords, false)?;
            let bscores = alloc_typed_in::<f32>(state.cx.get(), n.max(1) as usize, false)?;
            state.bscores.set(bscores);
            let _ = sift_f2_bridge_slab_rows(state.bridge.get(), tids, n, mask, bscores);
            mask
        })
    })();
    unsafe { sift_pg_base::pg::error::callback_result(result) }
}
pub unsafe extern "C" fn sift_f2_scan_append_ext(s: *mut sift_abi::HostF2Scan, kept: c_int) -> c_int {
    let Some(state) = (unsafe { s.cast::<ScanState>().as_ref() }) else {
        return kept;
    };
    let (preds, ext_preds, n) = (state.preds.get(), state.ext_preds.get(), state.n_ext_preds.get());
    if n > 0 && !preds.is_null() && !ext_preds.is_null() {
        unsafe {
            sift_pg_base::guard::copy_opt(ext_preds, preds.cast_mut().add(kept.max(0) as usize), n as usize);
        }
    }
    kept + n
}
