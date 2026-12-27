//! Direct Rust C-ABI entrypoints replacing `CF_CALL`/`CF_RET` trampolines in `f1_pg_reader.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::frame::pg_rs_call_out;

use sift_abi::{HostMemCtx, HostRel};

use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColVecC, SiftF1RangeC, SiftParPlanC};
use crate::core::ctest::SiftColPredC;
use crate::core::src_zone::SiftColPruneC;
use crate::core::store_card::SiftSrcStatsC;
use crate::reader::meta::sift_rs_f1_idx_scope_stats;
use crate::scan::ColUnitC;
use crate::scan::filter::sift_rs_col_filter;
use crate::scan::point_scope::{
    sift_rs_scope_columns, sift_rs_scope_groups, sift_rs_scope_members,
};
use crate::scan::read::ops::sift_rs_col_read;
use crate::scan::source::ops::{sift_rs_col_begin_zones, sift_rs_col_rescan};
use crate::scan::unit::seg::sift_rs_unit_pages_allvisible;
use crate::store_run::batch::sift_rs_f1_src_fetch;
use crate::store_run::open::sift_rs_f1_open_reader;
use crate::store_run::par::sift_rs_f1_par_plan;
use crate::store_run::prune::sift_rs_f1_source_range;
use crate::store_run::widescan::sift_rs_colw_ovf_rows;
use crate::store_run::widescan::sift_rs_colw_sel_copy;
use sift_pg_base::pg::frame::pg_rs_call;

pub unsafe fn sift_colw_sel_copy(
    unit: *const SiftColUnitC,
    base: *const SiftColSelC,
) -> *mut SiftColSelC {
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |o| {
            sift_rs_colw_sel_copy(unit, base, o)
        })
    }
}

pub unsafe fn sift_colw_ovf_rows(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    out: *mut u64,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_colw_ovf_rows(unit, col, sel, out)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_idx_scope_stats(
    index: *mut HostRel,
    st: *mut SiftSrcStatsC,
) -> bool {
    unsafe { pg_result_out(index, false, |o| sift_rs_f1_idx_scope_stats(index, st, o)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_columns(
    i: *mut c_void,
    kn: *const c_char,
    k: *mut c_int,
    a: *mut c_int,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_scope_columns(i.cast(), kn, k, a)
        })
    };
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_groups(
    h: *mut c_void,
    i: *mut c_void,
    ord: c_int,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    sn: *mut sift_abi::HostSnap,
    k: *const i64,
    nk: u32,
    n: *mut u32,
) -> *mut i64 {
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |o| {
            sift_rs_scope_groups(h.cast(), i.cast(), ord, km, sn, k, nk, n, o)
        })
    }
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_members(
    h: *mut c_void,
    i: *mut c_void,
    kn: *const c_char,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    sn: *mut sift_abi::HostSnap,
    k: *const i64,
    nk: c_int,
    n: *mut u32,
) -> *mut i64 {
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |o| {
            sift_rs_scope_members(h.cast(), i.cast(), kn, km, sn, k, nk, n, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn unit_pages_allvisible(cu: *mut ColUnitC) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |o, eb| {
            sift_rs_unit_pages_allvisible(cu, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_read(
    u: *const SiftColUnitC,
    c: c_int,
    s: *const SiftColSelC,
    v: *mut SiftColVecC,
) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_read(u, c, s, v, eb)) };
}

pub unsafe fn sift_col_filter(
    u: *const SiftColUnitC,
    p: *const SiftColPredC,
    n: c_int,
    s: *mut SiftColSelC,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |o, eb| {
            sift_rs_col_filter(u, p, n, s, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rescan(s: *mut crate::abi::src::SiftColSourceC) -> bool {
    unsafe { pg_rs_call_out(ptr::null_mut(), false, |o, eb| sift_rs_col_rescan(s, o, eb)) }
}

#[allow(clippy::too_many_arguments)]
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_begin_zones(s.cast(), p, np, z, nz, lo, hi, eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_begin(
    s: *mut crate::abi::src::SiftColSourceC,
    p: *const SiftColPredC,
    np: c_int,
    lo: u32,
    hi: u32,
) {
    unsafe { sift_col_begin_zones(s, p, np, ptr::null(), 0, lo, hi) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_source_range(
    base: *mut c_void,
    range: *const SiftF1RangeC,
    cube: *const c_void,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_f1_source_range(base, range, cube)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_par_plan(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    cx: *mut HostMemCtx,
    out: *mut SiftParPlanC,
) {
    unsafe { pg_result(index, || sift_rs_f1_par_plan(heap, index, snap, cx, out)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_fetch(
    base: *mut c_void,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |o| {
            sift_rs_f1_src_fetch(base, tag, attnos, n, values, isnull, o)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_open_reader(
    s: *mut c_void,
    range: *const SiftF1RangeC,
) -> *mut c_void {
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |o| {
            sift_rs_f1_open_reader(s, range, o)
        })
    }
}
