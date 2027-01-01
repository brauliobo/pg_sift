use crate::abi::ws::src_fetch_row_try;
use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColVecC, SiftF1RangeC, SiftParPlanC};
use crate::core::ctest::SiftColPredC;
use crate::core::src_zone::SiftColPruneC;
use crate::core::store_card::SiftSrcStatsC;
use crate::reader::meta::sift_rs_f1_idx_scope_stats;
use crate::scan::filter::sift_rs_col_filter;
use crate::scan::point_scope::{sift_rs_scope_columns, sift_rs_scope_groups, sift_rs_scope_members};
use crate::scan::read::ops::sift_rs_col_read;
use crate::scan::source::ops::{SiftRsColBeginZonesArgs, sift_rs_col_begin_zones, sift_rs_col_rescan};
use crate::store_run::open::sift_rs_f1_open_reader;
use crate::store_run::par::sift_rs_f1_par_plan;
use crate::store_run::prune::f1_source_range_impl;
use crate::store_run::widescan::{colw_ovf_rows_impl, sift_rs_colw_sel_copy};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::{McxtOps, McxtRef};
pub unsafe fn sift_colw_sel_copy(unit: *const SiftColUnitC, base: *const SiftColSelC) -> *mut SiftColSelC {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |o| {
            let sel = sift_rs_colw_sel_copy(&*unit, &*base)?;
            *o = sift_pg_base::pg::mem::alloc_typed::<SiftColSelC>(1, false)?;
            (*o).write(sel);
            Ok(())
        })
    }
}
pub unsafe fn sift_colw_ovf_rows(unit: *const SiftColUnitC, col: c_int, sel: *const SiftColSelC, out: *mut u64) {
    unsafe {
        let nw = (*sel).nwords as usize;
        sift_pg_base::zero::zero_slice(out, nw);
        pg_global::result(|| colw_ovf_rows_impl(&*unit, col, &*sel, sift_pg_base::guard::opt_slice_mut(out, nw)))
    };
}
pub unsafe extern "C" fn sift_f1_idx_scope_stats(index: *mut HostRel, st: *mut SiftSrcStatsC) -> bool {
    unsafe { pg_result_out(index, false, |o| sift_rs_f1_idx_scope_stats(&*index, st, o)) }
}
pub unsafe extern "C" fn sift_scope_columns(
    i: *mut sift_abi::HostRel,
    kn: *const c_char,
    k: *mut c_int,
    a: *mut c_int,
) {
    unsafe { pg_global::result(|| sift_rs_scope_columns(&*i.cast::<sift_abi::HostRel>(), kn, k, a)) };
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
            sift_rs_scope_groups(&*h.cast(), &*i.cast(), ord, km, sn, k, nk, n, o)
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
            sift_rs_scope_members(&*h.cast(), &*i.cast(), kn, km, sn, k, nk, n, o)
        })
    }
}
pub unsafe extern "C" fn sift_col_read(u: *const SiftColUnitC, c: c_int, s: *const SiftColSelC, v: *mut SiftColVecC) {
    unsafe { pg_global::call(|eb| sift_rs_col_read(u, c, s, v, eb)) };
}
pub unsafe fn sift_col_filter(u: *const SiftColUnitC, p: *const SiftColPredC, n: c_int, s: *mut SiftColSelC) -> bool {
    unsafe { pg_global::call_out(false, |o, eb| sift_rs_col_filter(u, p, n, s, o, eb)) }
}
pub unsafe extern "C" fn sift_col_rescan(s: *mut crate::abi::src::SiftColSourceC) -> bool {
    unsafe { pg_global::call_out(false, |o, eb| sift_rs_col_rescan(&mut *s, o, eb)) }
}
pub unsafe fn sift_col_begin_zones(
    s: &mut crate::abi::src::SiftColSourceC,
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
                src: s,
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
pub unsafe fn sift_col_begin(
    s: &mut crate::abi::src::SiftColSourceC,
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
    unsafe { pg_global::result(|| f1_source_range_impl(&*base.cast(), &*range, cube.as_ref())) };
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
            sift_rs_f1_par_plan(heap.as_ref(), index.as_ref(), snap.as_ref(), McxtRef::from_raw(cx), &mut *out.cast())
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
            *o = src_fetch_row_try(base.cast(), tag, attnos, n, values, isnull)?;
            Ok(())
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
            let source = &mut *s.cast();
            sift_rs_f1_open_reader(source, range.as_ref())?;
            *o = source.src.cast();
            Ok(())
        })
    }
}
