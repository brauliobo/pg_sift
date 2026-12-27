use crate::cd::compact::CSiftColDeltaChain;
use crate::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::cd::flush::sift_rs_col_delta_stage_event;
use crate::cd::fold::{CSiftColDeltaGc, sift_rs_col_delta_fold_gens, sift_rs_col_delta_gc};
use crate::cd::io::{
    sift_rs_col_delta_fresh_entry, sift_rs_col_delta_head_mask, sift_rs_col_delta_load_chain,
    sift_rs_col_delta_load_map_pruned, sift_rs_col_delta_part_att_bloom,
    sift_rs_col_delta_read_captured_chain,
};
use crate::cd::mapcache_ops::sift_rs_col_delta_mapcache_get;
use crate::cd::point::{CSiftColDeltaTarget, sift_rs_col_delta_data_head, sift_rs_col_delta_point};
use crate::cd::scan::{
    SiftColDeltaScanRs, sift_rs_col_delta_scan_attach, sift_rs_col_delta_scan_begin,
    sift_rs_col_delta_scan_granule,
};
use crate::common::{INVALID_BLOCK_NUMBER, rs_void};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_core::sys::common::CFullTransactionId;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaDiskReader {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u32,
    pub snap_manifest_ver: u64,
    pub head_mask: *mut u32,
}
use crate::leaf::cd_exec::cd_entry_zero;
use crate::leaf::cd_fold::cd_phase_visit as sift_pg_cd_phase_visit;
/* =========================================================================
 * 2. Point, Scan, IO, MapCache, Maint direct C-ABI exports
 * ========================================================================= */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_data_head(
    d: *mut CSiftColDeltaDiskReader,
    tv: *const c_void,
) -> u32 {
    unsafe {
        let dr = &*d;
        crate::common::tbl_pg_out(dr.rel, INVALID_BLOCK_NUMBER, |o| {
            sift_rs_col_delta_data_head(dr.rel, dr.part_id, dr.snap_manifest_ver, tv, o)
        })
    }
}
pub unsafe fn sift_col_delta_point(
    r: *mut c_void,
    p: u32,
    tv: *const c_void,
    v: u64,
    t: *mut CSiftColDeltaTarget,
    o: *const c_void,
    c: *mut c_void,
) {
    unsafe {
        sift_pg_cd_phase_visit(1);
        crate::common::tbl_pg_void(r.cast(), || {
            sift_rs_col_delta_point(r.cast(), p, tv, v, t, o, c)
        });
    }
}
pub unsafe fn sift_col_delta_scan_begin(
    r: *mut c_void,
    v: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    pl: bool,
) -> *mut SiftColDeltaScanRs {
    unsafe {
        crate::common::tbl_pg_out(r.cast(), ptr::null_mut(), |o| {
            sift_rs_col_delta_scan_begin(r.cast(), v, cx, pl, o)
        })
    }
}
pub unsafe fn sift_col_delta_scan_granule(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    p: *const c_void,
    g: u32,
) -> *const c_void {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), ptr::null(), |o| {
            sift_rs_col_delta_scan_granule(ds, e, p, g, o)
        })
    }
}
pub unsafe fn sift_col_delta_scan_attach(
    ds: *mut SiftColDeltaScanRs,
    e: *const c_void,
    gb: *mut c_void,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || sift_rs_col_delta_scan_attach(ds, e, gb))
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_head_mask(
    d: *mut CSiftColDeltaDiskReader,
    tv: *const c_void,
) -> u32 {
    unsafe {
        crate::common::tbl_pg_out((*d).rel, u32::MAX, |m| {
            sift_rs_col_delta_head_mask(d.cast(), tv, m)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_read_captured_chain(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    smv: u64,
    p: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(r.cast(), false, |o| {
            sift_rs_col_delta_read_captured_chain(r.cast(), e, tv, smv, p, c, o)
        })
    }
}
pub unsafe fn sift_col_delta_load_chain(
    r: *mut c_void,
    e: *const c_void,
    smv: u64,
    c: *mut CSiftColDeltaChain,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(r.cast(), false, |o| {
            sift_rs_col_delta_load_chain(r.cast(), e, smv, c, o)
        })
    }
}
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_load_map_pruned(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    p: *const CSiftColDeltaPrune,
    ng: u32,
    v: *mut c_void,
    smv: u64,
    set: *mut bool,
) -> *mut c_void {
    unsafe {
        crate::common::tbl_pg_out(r.cast(), ptr::null_mut(), |m| {
            sift_rs_col_delta_load_map_pruned(r.cast(), e, tv, p, ng, v, smv, set, m)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_load_part_map_view(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    pg: u64,
    ng: u32,
    v: *mut c_void,
    smv: u64,
) -> *mut c_void {
    let p = CSiftColDeltaPrune {
        part_gen: pg,
        granule_lo: 0,
        granule_hi: 0,
        by_granule: false,
        attnum_bloom: 0,
    };
    unsafe { sift_col_delta_load_map_pruned(r, e, tv, &p, ng, v, smv, ptr::null_mut()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_part_att_bloom(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    p: *const c_void,
    v: *mut c_void,
    ver: u64,
    inp: u64,
) -> u64 {
    unsafe {
        crate::common::tbl_pg_out(r.cast(), 0, |b| {
            sift_rs_col_delta_part_att_bloom(r.cast(), e, tv, p, v, ver, inp, b)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_cd_fresh_entry_into(
    r: *mut c_void,
    pid: u64,
    klo: *const u8,
    out: *mut c_void,
) {
    unsafe {
        cd_entry_zero(out);
        crate::common::tbl_pg_void(r.cast(), || {
            sift_rs_col_delta_fresh_entry(r.cast(), pid, klo, out)
        });
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_col_delta_mapcache_get(
    r: *mut c_void,
    e: *const c_void,
    vt: *const c_void,
    ver: u64,
    pg: u64,
    ng: u32,
    g: u32,
    sc: u32,
    v: *mut c_void,
    ab: u64,
    m: &mut *mut c_void,
    set: &mut bool,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(r.cast(), false, |hit| {
            sift_rs_col_delta_mapcache_get(r.cast(), e, vt, ver, pg, ng, g, sc, v, ab, m, set, hit)
        })
    }
}
pub unsafe extern "C" fn sift_col_delta_stage_event(
    r: *mut c_void,
    st: *mut sift_abi::HostTransactionStage,
    ev: c_int,
    sub: u32,
    par: u32,
) {
    unsafe {
        rs_void(r.cast(), |eb| {
            sift_rs_col_delta_stage_event(r.cast(), st, ev, sub, par, eb)
        })
    };
}
pub unsafe fn sift_col_delta_gc(
    r: *mut c_void,
    p: u64,
    k: *const u8,
    fx: CFullTransactionId,
) -> CSiftColDeltaGc {
    unsafe {
        pg_result_out(r.cast(), crate::cd::fold::CSiftColDeltaGc::default(), |o| {
            sift_rs_col_delta_gc(r.cast(), p, k, fx.value, o)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_col_delta_fold_gens(
    r: *mut c_void,
    e: *const c_void,
    p: *const c_void,
    np: c_int,
    hz: CFullTransactionId,
    fs: bool,
    g: *mut u64,
    ng: c_int,
) -> c_int {
    unsafe {
        sift_pg_cd_phase_visit(2);
        pg_result_out(r.cast(), ng, |o| {
            sift_rs_col_delta_fold_gens(r.cast(), e, p, np, hz.value, fs, g, ng, o)
        })
    }
}
