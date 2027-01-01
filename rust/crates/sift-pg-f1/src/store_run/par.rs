use crate::abi::ws::{
    SiftF1ScanC, SiftParPlanC, SiftSrcUnitC, SiftSrcZoneC, SiftUnitZoneC, col_rel_first_att, rd_begin_try,
    rd_close_try, rd_next_try, rd_nsb_try, rd_open_try, rd_view_size, rd_zone_try,
};
use crate::common::invariant_err;
use crate::store_run::zone::f1_key_scan_impl;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::par::CSiftParPartHdr;
use sift_pg_base::abi::agg_types::CSiftAggSpec;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::{McxtOps, McxtRef, mcxt_current};
use sift_pg_base::zero::FromZeros;
/// Layout-matched C-ABI mirror of `F1ParScan` used by thin C fold helpers.
#[repr(C)]
#[derive(Debug)]
pub struct F1ParScanC {
    pub spec: *const c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub keys: *mut sift_pg_base::sys::pg::ScanKeyData,
    pub nkeys: c_int,
    pub quals: *const sift_abi::PgList,
    pub snap: *mut HostSnap,
    pub stats: *mut c_void,
    pub star: *mut c_void,
    pub emit: *const c_void,
    pub emit_arg: *mut c_void,
    pub cx: *mut HostMemCtx,
    pub view: *const c_void,
    pub fold: *mut c_void,
    pub src: *mut u8,
    pub key_scan: SiftF1ScanC,
    pub cube: *mut c_void,
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_par_begin(
    spec: *const sift_abi::handles::SiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const sift_abi::PgList,
    snap: *mut HostSnap,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    emit: *const c_void,
    emit_arg: *mut c_void,
    out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        if index.is_null() == quals.is_null() {
            return Err(invariant_err(
                "a parallel scan of Format 1 reads a sift_col index by its scan keys or a sift_table by its quals",
            ));
        }
        let agg = &*spec.cast::<CSiftAggSpec>();
        agg.check_counts()?;
        let cx = crate::common::allocset_create(ptr::null_mut(), c"sift f1 parallel scan")?;
        let key_scan = if let Some(rel) = index.as_ref() {
            f1_key_scan_impl(
                rel,
                sift_pg_base::guard::opt_slice(keys.cast(), nkeys.max(0) as usize),
                Some(agg),
                star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
            )?
        } else {
            FromZeros::new_zeroed()
        };
        let s = McxtRef::from_raw(cx).alloc(F1ParScanC {
            spec: spec.cast(),
            heap,
            index,
            keys: keys.cast(),
            nkeys,
            quals,
            snap,
            stats: stats.cast(),
            star,
            emit,
            emit_arg,
            cx,
            view: ptr::null(),
            fold: ptr::null_mut(),
            src: ptr::null_mut(),
            key_scan,
            cube: ptr::null_mut(),
        })?;
        *out = ptr::from_mut(s).cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_f1_par_plan(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    snap: *mut HostSnap,
    cx: McxtRef<'_>,
    out: &mut MaybeUninit<SiftParPlanC>,
) -> Result<(), SiftError> {
    unsafe {
        let rd = super::reader_for(index.is_none());
        let heap = heap.map_or(ptr::null_mut(), HostRel::as_ptr);
        let index = index.map_or(ptr::null_mut(), HostRel::as_ptr);
        let src = rd_open_try(rd, heap, index, snap, cx.as_ptr(), ptr::null())?;
        let nsb = rd_nsb_try(rd, src.cast())?;
        let bytes = rd_view_size(rd, src.cast());
        let memory = McxtRef::from_raw(mcxt_current());
        let header = memory.alloc(CSiftParPartHdr { ngranules: nsb, ..Default::default() })?;
        let mut plan = SiftParPlanC::new_zeroed();
        plan.refs = ptr::from_mut(header).cast();
        plan.ref_bytes = size_of::<CSiftParPartHdr>();
        plan.nrefs = c_int::from(nsb != 0);
        if nsb != 0 {
            plan.nstaged = bytes.div_ceil(size_of::<u64>()) as u32;
            let staged = memory.alloc_zeroed_slice::<u64>(plan.nstaged.max(1) as usize)?;
            plan.staged_dead = staged.as_mut_ptr();
            if bytes > 0 {
                crate::leaf::pg::reader_view_export(rd, src, plan.staged_dead.cast())?;
            }
        }
        rd_close_try(rd, src.cast())?;
        out.write(plan);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_par_plan_cb(
    s: &F1ParScanC,
    out: &mut MaybeUninit<SiftParPlanC>,
) -> Result<(), SiftError> {
    unsafe { sift_rs_f1_par_plan(s.heap.as_ref(), s.index.as_ref(), s.snap, McxtRef::from_raw(s.cx), out) }
}
fn merge_zone(zone: &mut SiftUnitZoneC, part: &SiftSrcZoneC) {
    zone.exact &= !part.inexact;
    if part.nvals > part.nnull {
        if zone.vals {
            zone.min = zone.min.min(part.min);
            zone.max = zone.max.max(part.max);
        } else {
            zone.min = part.min;
            zone.max = part.max;
            zone.vals = true;
        }
    }
    zone.rows += part.nvals;
    zone.nnull += part.nnull;
}
pub(crate) unsafe fn sift_rs_f1_par_zones(
    s: &F1ParScanC,
    plan: &SiftParPlanC,
    attno: i16,
    out: *mut SiftUnitZoneC,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(index) = s.index.as_ref() else { return Ok(false) };
        let rd = super::reader_for(false);
        let leaf = col_rel_first_att(index.as_ptr(), attno);
        if rd.zone.is_none() || leaf < 0 {
            return Ok(false);
        }
        let view = if plan.nstaged > 0 { plan.staged_dead.cast() } else { ptr::null() };
        let src = rd_open_try(rd, s.heap, s.index, s.snap, s.cx, view)?;
        let ngran = if plan.nrefs > 0 { (*plan.refs.cast::<CSiftParPartHdr>()).ngranules } else { 0 };
        let zones = opt_slice_mut(out.cast::<MaybeUninit<SiftUnitZoneC>>(), ngran as usize);
        for (sb, slot) in zones.iter_mut().enumerate() {
            let sb = sb as u32;
            let mut zone = SiftUnitZoneC::new_zeroed();
            zone.exact = true;
            rd_begin_try(rd, src.cast(), sb, sb + 1, ptr::null(), 0)?;
            loop {
                let mut unit = SiftSrcUnitC::new_zeroed();
                if !rd_next_try(rd, src.cast(), &mut unit)? {
                    break;
                }
                let mut part = SiftSrcZoneC::new_zeroed();
                rd_zone_try(rd, src.cast(), &unit, leaf, &mut part)?;
                merge_zone(&mut zone, &part);
            }
            slot.write(zone);
        }
        rd_close_try(rd, src.cast())?;
        Ok(true)
    }
}
