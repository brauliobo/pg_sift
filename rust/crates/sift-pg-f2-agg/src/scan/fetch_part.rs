use super::layout::{PartPin, ScanState, scan_state};
use crate::common::call_eb;
use crate::leaf::pg::{
    sift_f2_pred_nleaves, sift_f2as_pg_pa_call_zone_sink, sift_f2as_pg_pin_aux, sift_f2as_pg_pin_exc,
};
use crate::scan::am_exec::scan_whole_parts;
use core::cell::Cell;
use core::ffi::c_void;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel};
use sift_f2_part::prune::SIFT_ZONE_NONE;
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_table::col::api::SiftColSchema;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2PartZone {
    pub min: i64,
    pub max: i64,
}
pub unsafe fn sift_f2_scan_configure(o: &sift_pg_table::types::CSiftStoreScanOpts) {
    unsafe {
        let state = scan_state(&*o.scan);
        if !o.bridge.is_null() {
            state.bridge.set(o.bridge.cast());
            state.bridge_seen.set(o.bridge_seen);
            state.bridge_skipped.set(o.bridge_skipped);
        }
        if o.nskip_gens > 0 {
            state.skip_gens.set(o.skip_gens);
            state.nskip_gens.set(o.nskip_gens);
        }
    }
}
pub unsafe extern "C" fn sift_f2_scan_set_scope_router(scan: *mut c_void, router: *const c_void) {
    unsafe { scan_state(&*scan.cast()).router.set(router) };
}
pub unsafe extern "C" fn sift_f2_scan_set_plan(scan: *mut c_void, plan: *const c_void) {
    unsafe { scan_state(&*scan.cast()).pinned_plan.set(plan) };
}
pub unsafe fn sift_f2_scan_used_cols(s: &HostF2Scan, schema: &SiftColSchema, used: &mut [bool]) -> usize {
    unsafe { ScanState::of(s).used_cols(schema, used, false) }
}
impl ScanState {
    pub(crate) unsafe fn used_cols(
        &self,
        schema: &SiftColSchema,
        used_sl: &mut [bool],
        predicates_only: bool,
    ) -> usize {
        unsafe {
            let base = self;
            let (preds, npreds, sink, nret, sink_leaves, nsink_leaves) = (
                base.preds.get(),
                base.npred.get(),
                base.sink.get(),
                base.nret.get(),
                base.sink_leaves.get(),
                base.nsink_leaves.get(),
            );
            let ncols = schema.ncols();
            let cols_sl = schema.cols();
            let mut n = 0usize;
            let mut mark = |idx: usize| {
                if !used_sl[idx] {
                    used_sl[idx] = true;
                    n += 1;
                }
            };
            for pred in opt_slice(preds, npreds.max(0) as usize) {
                let col = pred.col;
                let nl = sift_f2_pred_nleaves(schema.cols_ptr(), pred);
                for c in col..(col + nl) {
                    mark(c as usize);
                }
            }
            if predicates_only {
                return n;
            }
            if sink.is_null() {
                for rl in base.ret_leaf[..nret.max(0) as usize].iter().map(Cell::get) {
                    mark(rl as usize);
                }
            }
            for &sl in opt_slice(sink_leaves, nsink_leaves.max(0) as usize) {
                mark(sl as usize);
            }
            for c in 0..ncols {
                if used_sl[c] {
                    let par = cols_sl[c].parent;
                    if par >= 0 {
                        let pu = par as usize;
                        if !used_sl[pu] {
                            used_sl[pu] = true;
                            n += 1;
                        }
                    }
                }
            }
            n
        }
    }
}
/* ---- Guarded Rust workers for `am.c`, `fetch.c`, `part_answer.c` ---- */
pub(crate) unsafe fn pa_zones_answer_impl(
    rel: &HostRel,
    base: &ScanState,
    pin: PartPin,
    has_col_delta: bool,
    d: &CSiftPartDesc,
    px: Option<&HostPendingIndex>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let nsink = base.nsink_leaves.get();
        let sink_leaves = base.sink_leaves.get();
        if base.zone_sink.get().is_null()
            || !scan_whole_parts(base)
            || nsink <= 0
            || sink_leaves.is_null()
            || !px.is_none()
            || d.dv_blk != u32::MAX
            || has_col_delta
        {
            return Ok(false);
        }
        let mut nexc = 0;
        call_eb(|eb| sift_f2as_pg_pin_exc(rel.as_ptr(), pin.as_ptr(), &mut nexc, eb))?;
        if nexc != 0 {
            return Ok(false);
        }
        let ng = pin.as_ref().granules().len();
        if ng == 0 {
            return Ok(false);
        }
        let nsu = nsink as usize;
        let zbuf: *mut CSiftF2PartZone = sift_pg_base::pg::mem::alloc_typed(nsu, false)?;
        let zbuf_sl = opt_slice_mut(zbuf, nsu);
        for (j, &leaf) in opt_slice(sink_leaves, nsu).iter().enumerate() {
            let z =
                call_eb(|eb| sift_f2as_pg_pin_aux(rel.as_ptr(), pin.as_ptr(), 3, leaf as u32, eb))?.cast::<SiftZone>();
            if z.is_null() {
                return Ok(false);
            }
            let mut mn = i64::MAX;
            let mut mx = i64::MIN;
            for zg in opt_slice(z, ng) {
                if (zg.flags & SIFT_ZONE_NONE) != 0 {
                    return Ok(false);
                }
                mn = mn.min(zg.min_bits as i64);
                mx = mx.max(zg.max_bits as i64);
            }
            zbuf_sl[j] = CSiftF2PartZone { min: mn, max: mx };
        }
        call_eb(|eb| {
            sift_f2as_pg_pa_call_zone_sink(base.host().as_ptr().cast(), core::ptr::from_ref(d).cast(), zbuf.cast(), eb)
        })
    }
}
