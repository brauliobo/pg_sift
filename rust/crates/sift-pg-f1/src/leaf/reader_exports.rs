use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColVecC, SiftF1RangeC, SiftParPlanC};
use crate::core::ctest::SiftColPredC;
use crate::core::src_zone::SiftColPruneC;
use crate::core::store_card::SiftSrcStatsC;
use crate::reader::meta::sift_rs_f1_idx_scope_stats;
use crate::scan::ColUnitC;
use crate::scan::filter::sift_rs_col_filter;
use crate::scan::point_scope::{
    SiftRsScopeGroupsArgs, SiftRsScopeMembersArgs, sift_rs_scope_columns, sift_rs_scope_groups,
    sift_rs_scope_members,
};
use crate::scan::read::ops::sift_rs_col_read;
use crate::scan::source::ops::{
    SiftRsColBeginZonesArgs, sift_rs_col_begin_zones, sift_rs_col_rescan,
};
use crate::scan::unit::seg::sift_rs_unit_pages_allvisible;
use crate::store_run::batch::sift_rs_f1_src_fetch;
use crate::store_run::open::sift_rs_f1_open_reader;
use crate::store_run::par::sift_rs_f1_par_plan;
use crate::store_run::prune::sift_rs_f1_source_range;
use crate::store_run::widescan::{sift_rs_colw_ovf_rows, sift_rs_colw_sel_copy};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
pub unsafe fn sift_colw_sel_copy(
    unit: *const SiftColUnitC,
    base: *const SiftColSelC,
) -> *mut SiftColSelC {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |o| {
            sift_rs_colw_sel_copy(&*unit, &*base, o)
        })
    }
}
pub unsafe fn sift_colw_ovf_rows(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    out: *mut u64,
) {
    unsafe { pg_global::result(|| sift_rs_colw_ovf_rows(unit, col, &*sel, out)) };
}
pub unsafe extern "C" fn sift_f1_idx_scope_stats(
    index: *mut HostRel,
    st: *mut SiftSrcStatsC,
) -> bool {
    unsafe { pg_result_out(index, false, |o| sift_rs_f1_idx_scope_stats(index, st, o)) }
}
pub unsafe extern "C" fn sift_scope_columns(
    i: *mut sift_abi::HostRel,
    kn: *const c_char,
    k: *mut c_int,
    a: *mut c_int,
) {
    unsafe { pg_global::result(|| sift_rs_scope_columns(i.cast(), kn, k, a)) };
}
pub unsafe extern "C" fn sift_scope_groups(
    h: *mut sift_abi::HostRel,
    i: *mut sift_abi::HostRel,
    ord: c_int,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    sn: *mut sift_abi::HostSnap,
    k: *const i64,
    nk: u32,
    n: *mut u32,
) -> *mut i64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |o| {
            sift_rs_scope_groups(SiftRsScopeGroupsArgs {
                heap: h.cast(),
                index: i.cast(),
                ord,
                km,
                snap: sn,
                keys: k,
                nkeys: nk,
                n,
                out: o,
            })
        })
    }
}
pub unsafe extern "C" fn sift_scope_members(
    h: *mut sift_abi::HostRel,
    i: *mut sift_abi::HostRel,
    kn: *const c_char,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    sn: *mut sift_abi::HostSnap,
    k: *const i64,
    nk: c_int,
    n: *mut u32,
) -> *mut i64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |o| {
            sift_rs_scope_members(SiftRsScopeMembersArgs {
                heap: h.cast(),
                index: i.cast(),
                key_name: kn,
                km,
                snap: sn,
                keys: k,
                nkeys: nk,
                n,
                out: o,
            })
        })
    }
}
pub unsafe extern "C" fn unit_pages_allvisible(cu: *mut ColUnitC) -> bool {
    unsafe { pg_global::call_out(false, |o, eb| sift_rs_unit_pages_allvisible(cu, o, eb)) }
}
pub unsafe extern "C" fn sift_col_read(
    u: *const SiftColUnitC,
    c: c_int,
    s: *const SiftColSelC,
    v: *mut SiftColVecC,
) {
    unsafe { pg_global::call(|eb| sift_rs_col_read(u, c, s, v, eb)) };
}
pub unsafe fn sift_col_filter(
    u: *const SiftColUnitC,
    p: *const SiftColPredC,
    n: c_int,
    s: *mut SiftColSelC,
) -> bool {
    unsafe { pg_global::call_out(false, |o, eb| sift_rs_col_filter(u, p, n, s, o, eb)) }
}
pub unsafe extern "C" fn sift_col_rescan(s: *mut crate::abi::src::SiftColSourceC) -> bool {
    unsafe { pg_global::call_out(false, |o, eb| sift_rs_col_rescan(s, o, eb)) }
}
pub unsafe fn sift_col_begin_zones(
    s: *mut crate::abi::src::SiftColSourceC,
    p: *const SiftColPredC,
    np: c_int,
    z: *const SiftColPruneC,
    nz: c_int,
    lo: u32,
    hi: u32,
) {
    unsafe {
        pg_global::call(|eb| {
            sift_rs_col_begin_zones(SiftRsColBeginZonesArgs {
                src: s.cast(),
                preds: p,
                npreds: np,
                zones: z,
                nzones: nz,
                sb_lo: lo,
                sb_hi: hi,
                err: eb,
            })
        })
    };
}
pub unsafe extern "C" fn sift_col_begin(
    s: *mut crate::abi::src::SiftColSourceC,
    p: *const SiftColPredC,
    np: c_int,
    lo: u32,
    hi: u32,
) {
    unsafe { sift_col_begin_zones(s, p, np, ptr::null(), 0, lo, hi) };
}
pub unsafe extern "C" fn sift_f1_source_range(
    base: *mut sift_abi::handles::SiftAggSource,
    range: *const SiftF1RangeC,
    cube: *const sift_abi::handles::SiftF1UnitSink,
) {
    unsafe { pg_global::result(|| sift_rs_f1_source_range(base.cast(), &*range, cube.cast())) };
}
pub unsafe extern "C" fn sift_f1_par_plan(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    cx: *mut HostMemCtx,
    out: *mut SiftParPlanC,
) {
    unsafe {
        pg_result(index, || {
            sift_rs_f1_par_plan(heap, index, snap, cx, &mut *out)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_fetch(
    base: *mut sift_abi::handles::SiftAggSource,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    unsafe {
        pg_global::result_out(false, |o| {
            sift_rs_f1_src_fetch(base.cast(), tag, attnos, n, values, isnull, o)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_open_reader(
    s: *mut sift_abi::handles::SiftF1Src,
    range: *const SiftF1RangeC,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |o| {
            sift_rs_f1_open_reader(s.cast(), range, o)
        })
    }
}
