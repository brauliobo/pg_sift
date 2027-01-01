use crate::abi::ws::{
    SiftF1ScanC, SiftParPlanC, SiftSrcUnitC, SiftSrcZoneC, SiftUnitZoneC, rd_begin_try, rd_close_try, rd_next_try,
    rd_open_try, rd_zone_try,
};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::par::CSiftParPartHdr;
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
pub unsafe fn sift_rs_f1_par_plan(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    snap: Option<&HostSnap>,
    cx: McxtRef<'_>,
    out: &mut MaybeUninit<SiftParPlanC>,
) -> Result<(), SiftError> {
    unsafe {
        let rd = super::reader_for(index.is_none());
        let heap = heap.map_or(ptr::null_mut(), HostRel::as_ptr);
        let index = index.map_or(ptr::null_mut(), HostRel::as_ptr);
        let src =
            rd_open_try(rd, heap, index, snap.map_or(ptr::null_mut(), HostSnap::as_ptr), cx.as_ptr(), ptr::null())?;
        let nsb = sift_pg_base::pg::pg_try_call(|| (rd.nsb)(src))?;
        let bytes = (rd.view_size)(src);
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
                sift_pg_base::pg::pg_try_call(|| (rd.view_export)(src, plan.staged_dead.cast()))?;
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
    unsafe { sift_rs_f1_par_plan(s.heap.as_ref(), s.index.as_ref(), s.snap.as_ref(), McxtRef::from_raw(s.cx), out) }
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
    zones: &mut [MaybeUninit<SiftUnitZoneC>],
) -> Result<bool, SiftError> {
    unsafe {
        let Some(index) = s.index.as_ref() else { return Ok(false) };
        let rd = super::reader_for(false);
        let leaf = crate::leaf::pg::reader_col_rel(index.as_ptr().cast(), i64::from(attno)) as i64 as c_int;
        if rd.zone.is_none() || leaf < 0 {
            return Ok(false);
        }
        let view = if plan.nstaged > 0 { plan.staged_dead.cast() } else { ptr::null() };
        let src = rd_open_try(rd, s.heap, s.index, s.snap, s.cx, view)?;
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
