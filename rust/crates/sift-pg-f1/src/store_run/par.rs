use crate::abi::ws::{
    SiftF1ScanC, SiftParPlanC, SiftSrcUnitC, SiftSrcZoneC, SiftUnitZoneC, rd_begin_try, rd_close_try, rd_idx_open_try,
    rd_next_try, rd_tbl_open_try, rd_zone_try,
};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::par::CSiftParPartHdr;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef, mcxt_current};
use sift_pg_base::zero::FromZeros;
/// Layout-matched C-ABI mirror of `F1ParScan` used by thin C fold helpers.
#[repr(C)]
#[derive(Debug)]
pub struct F1ParScanC<'a> {
    pub spec: &'a sift_pg_base::abi::agg_types::CSiftAggSpec,
    pub heap: Option<&'a HostRel>,
    pub index: Option<&'a HostRel>,
    pub keys: Option<PgRef<'a, sift_pg_base::sys::pg::ScanKeyData>>,
    pub nkeys: c_int,
    pub quals: Option<PgRef<'a, sift_abi::handles::SiftStoreQuals>>,
    pub snap: Option<&'a HostSnap>,
    pub stats: Option<PgRef<'a, sift_abi::handles::SiftAggScanStats>>,
    pub star: Option<PgRef<'a, sift_abi::handles::SiftAggStarRun>>,
    pub emit: Option<NonNull<c_void>>,
    pub emit_arg: Option<NonNull<c_void>>,
    pub cx: McxtRef<'a>,
    pub view: Option<NonNull<c_void>>,
    pub fold: Option<NonNull<sift_abi::handles::SiftSrcFold>>,
    pub src: Option<NonNull<sift_abi::handles::SiftAggSource>>,
    pub key_scan: SiftF1ScanC,
    pub cube: Option<NonNull<sift_abi::handles::SiftF1UnitSink>>,
}
pub fn sift_rs_f1_par_plan(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    snap: Option<&HostSnap>,
    cx: McxtRef<'_>,
    out: &mut MaybeUninit<SiftParPlanC>,
) -> Result<(), SiftError> {
    unsafe {
        let rd = super::reader_for(index.is_none());
        let heap = heap.ok_or_else(|| SiftError::invariant("a Format 1 reader open needs the heap"))?;
        let snap = snap.ok_or_else(|| SiftError::invariant("a Format 1 reader open needs a snapshot"))?;
        let src = if let Some(index) = index {
            rd_idx_open_try(heap, index, snap, cx, None)?
        } else {
            rd_tbl_open_try(heap, snap, cx, None)?
        };
        let src_v = PgRef::from_raw(src.as_ptr().cast()).ok_or_else(|| SiftError::invariant("missing reader"))?;
        let nsb = sift_pg_base::pg::pg_try_call(|| (rd.ops().nsb)(src_v))?;
        let bytes = (rd.ops().view_size)(src_v);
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
                let dst =
                    PgRef::from_raw(plan.staged_dead.cast()).ok_or_else(|| SiftError::invariant("missing staged"))?;
                sift_pg_base::pg::pg_try_call(|| (rd.ops().view_export)(src_v, dst))?;
            }
        }
        rd_close_try(rd, src)?;
        out.write(plan);
        Ok(())
    }
}
pub(crate) fn sift_rs_f1_par_plan_cb(s: &F1ParScanC<'_>, out: &mut MaybeUninit<SiftParPlanC>) -> Result<(), SiftError> {
    sift_rs_f1_par_plan(s.heap, s.index, s.snap, s.cx, out)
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
pub(crate) fn sift_rs_f1_par_zones(
    s: &F1ParScanC<'_>,
    plan: &SiftParPlanC,
    attno: i16,
    zones: &mut [MaybeUninit<SiftUnitZoneC>],
) -> Result<bool, SiftError> {
    unsafe {
        let Some(index) = s.index else { return Ok(false) };
        let rd = super::reader_for(false);
        let leaf = crate::leaf::pg::reader_col_rel(index, i64::from(attno)) as i64 as c_int;
        if rd.ops().zone.is_none() || leaf < 0 {
            return Ok(false);
        }
        let heap = s.heap.ok_or_else(|| SiftError::invariant("an index zone scan needs the heap"))?;
        let snap = s.snap.ok_or_else(|| SiftError::invariant("an index zone scan needs a snapshot"))?;
        let view =
            (plan.nstaged > 0).then(|| sift_pg_base::pg::borrow::PgRef::from_raw(plan.staged_dead.cast())).flatten();
        let src = rd_idx_open_try(heap, index, snap, s.cx, view)?;
        for (sb, slot) in zones.iter_mut().enumerate() {
            let sb = sb as u32;
            let mut zone = SiftUnitZoneC::new_zeroed();
            zone.exact = true;
            rd_begin_try(rd, src, sb, sb + 1, &[])?;
            loop {
                let mut unit = SiftSrcUnitC::new_zeroed();
                if !rd_next_try(rd, src, &mut unit)? {
                    break;
                }
                let mut part = SiftSrcZoneC::new_zeroed();
                rd_zone_try(rd, src, &unit, leaf, &mut part)?;
                merge_zone(&mut zone, &part);
            }
            slot.write(zone);
        }
        rd_close_try(rd, src)?;
        Ok(true)
    }
}
