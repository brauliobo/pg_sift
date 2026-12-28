use crate::abi::ws::{
    RdOpenTryArgs, SiftF1ScanC, SiftParPlanC, SiftSrcUnitC, SiftSrcZoneC, SiftUnitZoneC,
    col_rel_first_att, f1_idx_reader_ptr, f1_tbl_reader_ptr, par_end_try, par_morsel_begin_try,
    par_morsel_try, par_unmatched_try, rd_begin_try, rd_close_try, rd_has_zone, rd_next_try,
    rd_nsb_try, rd_open_try, rd_view_size, rd_zone_try,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::{host_out, invariant_err};
use crate::store_run::zone::{f1_key_scan_impl, f1_star_prunes_impl};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::par::CSiftParPartHdr;
use sift_pg_base::host_result;
/// Layout-matched C-ABI mirror of `F1ParScan` used by thin C fold helpers.
#[repr(C)]
#[derive(Debug)]
pub struct F1ParScanC {
    pub spec: *const c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub keys: *mut sift_abi::handles::ScanKeyData,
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
pub(crate) struct SiftRsF1ParBeginArgs {
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) keys: *mut c_void,
    pub(crate) nkeys: c_int,
    pub(crate) quals: *const sift_abi::PgList,
    pub(crate) snap: *mut HostSnap,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) star: *mut c_void,
    pub(crate) emit: *const c_void,
    pub(crate) emit_arg: *mut c_void,
    pub(crate) out: *mut *mut c_void,
}
pub(crate) unsafe fn sift_rs_f1_par_begin(
    SiftRsF1ParBeginArgs {
        spec,
        heap,
        index,
        keys,
        nkeys,
        quals,
        snap,
        stats,
        star,
        emit,
        emit_arg,
        out,
    }: SiftRsF1ParBeginArgs,
) -> Result<(), SiftError> {
    unsafe {
        if index.is_null() == quals.is_null() {
            return Err(invariant_err(
                "a parallel scan of Format 1 reads a sift_col index by its scan keys or a sift_table by its quals",
            ));
        }
        let cx = crate::common::allocset_create(ptr::null_mut(), c"sift f1 parallel scan")?;
        let s = pg_alloc(cx, size_of::<F1ParScanC>(), 8, true)? as *mut F1ParScanC;
        let mut key_scan: SiftF1ScanC = if !index.is_null() {
            f1_key_scan_impl(index, keys.cast(), nkeys, spec.cast())?
        } else {
            core::mem::zeroed()
        };
        if !index.is_null() {
            f1_star_prunes_impl(index, star, &mut key_scan)?;
        }
        *s = F1ParScanC {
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
        };
        *out = s.cast();
        Ok(())
    }
}
pub(crate) unsafe fn f1_par_plan_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    cx: *mut HostMemCtx,
    out: &mut SiftParPlanC,
) -> Result<(), SiftError> {
    unsafe {
        let rd = if index.is_null() {
            f1_tbl_reader_ptr()
        } else {
            f1_idx_reader_ptr()
        };
        let src: *mut c_void = host_out(ptr::null_mut(), |output, err| {
            rd_open_try(RdOpenTryArgs {
                rd,
                heap,
                index,
                snap,
                cx,
                view: ptr::null(),
                out: output,
                err,
            })
        })?;
        let nsb = rd_nsb_try(rd, src.cast())?;
        let bytes = rd_view_size(rd.cast(), src.cast());
        let rref = pg_alloc(ptr::null_mut(), size_of::<CSiftParPartHdr>(), 8, true)?
            as *mut CSiftParPartHdr;
        (*rref).ngranules = nsb;
        *out = core::mem::zeroed();
        out.refs = rref.cast();
        out.ref_bytes = size_of::<CSiftParPartHdr>();
        out.nrefs = c_int::from(nsb != 0);
        if nsb == 0 {
            rd_close_try(rd, src.cast())?;
            return Ok(());
        }
        let nstaged = bytes.div_ceil(size_of::<u64>()) as u32;
        out.nstaged = nstaged;
        out.staged_dead = pg_alloc(
            ptr::null_mut(),
            (nstaged.max(1) as usize) * size_of::<u64>(),
            8,
            true,
        )? as *mut u64;
        if bytes > 0 {
            crate::leaf::pg::reader_view_export(rd.cast_mut().cast(), src, out.staged_dead.cast())?;
        }
        rd_close_try(rd, src.cast())
    }
}
pub(crate) unsafe fn sift_rs_f1_par_plan(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    cx: *mut HostMemCtx,
    out: &mut SiftParPlanC,
) -> Result<(), SiftError> {
    unsafe { f1_par_plan_impl(heap, index, snap, cx, out) }
}
pub(crate) unsafe fn sift_rs_f1_par_plan_cb(
    scan: *mut F1ParScanC,
    out: *mut SiftParPlanC,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*(scan as *const F1ParScanC);
        f1_par_plan_impl(s.heap, s.index, s.snap, s.cx, &mut *out)
    }
}
pub(crate) unsafe fn sift_rs_f1_par_morsel_begin(
    scan: *mut sift_abi::handles::SiftAggScan,
    view: *const u64,
    nview: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| par_morsel_begin_try(scan.cast(), view, nview, eb))
    }
}
pub(crate) unsafe fn sift_rs_f1_par_morsel(
    scan: *mut sift_abi::handles::SiftAggScan,
    into: *mut c_void,
    first: u32,
    n: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_host_try(err, |eb| par_morsel_try(scan.cast(), into, first, n, eb)) }
}
pub(crate) unsafe fn sift_rs_f1_par_zones(
    scan: *mut F1ParScanC,
    plan: *const SiftParPlanC,
    attno: i16,
    out: *mut SiftUnitZoneC,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (s, pl) = (&*(scan as *const F1ParScanC), &*plan);
        let rd = if s.index.is_null() {
            f1_tbl_reader_ptr()
        } else {
            f1_idx_reader_ptr()
        };
        let leaf = if s.index.is_null() {
            -1
        } else {
            col_rel_first_att(s.index, attno)
        };
        if !rd_has_zone(rd.cast()) || leaf < 0 {
            *ok_out = false;
            return Ok(());
        }
        let view = if pl.nstaged > 0 {
            pl.staged_dead.cast()
        } else {
            ptr::null()
        };
        let src: *mut c_void = host_out(ptr::null_mut(), |output, err| {
            rd_open_try(RdOpenTryArgs {
                rd,
                heap: s.heap,
                index: s.index,
                snap: s.snap,
                cx: s.cx,
                view,
                out: output,
                err,
            })
        })?;
        let ngran = if pl.nrefs > 0 {
            (*(pl.refs as *const CSiftParPartHdr)).ngranules
        } else {
            0
        };
        for sb in 0..ngran {
            let uz = &mut *out.add(sb as usize);
            *uz = core::mem::zeroed();
            uz.exact = true;
            rd_begin_try(rd, src.cast(), sb, sb + 1, ptr::null(), 0)?;
            loop {
                let mut unit: SiftSrcUnitC = core::mem::zeroed();
                let has = rd_next_try(rd, src.cast(), &mut unit)?;
                if !has {
                    break;
                }
                let mut z: SiftSrcZoneC = core::mem::zeroed();
                host_result!(rd_zone_try(rd, src.cast(), &unit, leaf, &mut z))?;
                uz.exact &= !z.inexact;
                if z.nvals > z.nnull {
                    if uz.rows > uz.nnull {
                        uz.min = uz.min.min(z.min);
                        uz.max = uz.max.max(z.max);
                    } else {
                        uz.min = z.min;
                        uz.max = z.max;
                    }
                }
                uz.rows += z.nvals;
                uz.nnull += z.nnull;
            }
            uz.vals = uz.rows > uz.nnull;
        }
        rd_close_try(rd, src.cast())?;
        *ok_out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_par_unmatched(
    scan: *mut sift_abi::handles::SiftAggScan,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_host_try(err, |eb| par_unmatched_try(scan.cast(), eb)) }
}
pub(crate) unsafe fn sift_rs_f1_par_end(
    scan: *mut sift_abi::handles::SiftAggScan,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_host_try(err, |eb| par_end_try(scan.cast(), eb)) }
}
