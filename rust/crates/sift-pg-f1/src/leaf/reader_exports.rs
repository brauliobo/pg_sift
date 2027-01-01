use crate::abi::ws::src_fetch_row_try;
use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColVecC, SiftF1RangeC, SiftParPlanC};
use crate::core::ctest::SiftColPredC;
use crate::core::store_card::SiftSrcStatsC;
use crate::leaf::scope_pairs;
use crate::reader::meta::sift_rs_f1_idx_scope_stats;
use crate::scan::filter::sift_rs_col_filter;
use crate::scan::read::ops::sift_rs_col_read;
use crate::scan::source::ops::{SiftRsColBeginZonesArgs, sift_rs_col_begin_zones, sift_rs_col_rescan};
use crate::store_run::open::sift_rs_f1_open_reader;
use crate::store_run::par::sift_rs_f1_par_plan;
use crate::store_run::prune::f1_source_range_impl;
use crate::store_run::widescan::{colw_ovf_rows_impl, sift_rs_colw_sel_copy};
use core::ffi::CStr;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::{McxtOps, McxtRef};
pub unsafe fn sift_colw_sel_copy<'a>(unit: &'a SiftColUnitC, base: &SiftColSelC) -> &'a mut SiftColSelC {
    unsafe {
        &mut *pg_global::result_out(ptr::null_mut(), |out| {
            let sel = sift_rs_colw_sel_copy(unit, base)?;
            *out = McxtRef::from_raw(ptr::null_mut()).alloc(sel)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_colw_ovf_rows(unit: &SiftColUnitC, col: c_int, sel: &SiftColSelC, out: &mut [u64]) {
    out.fill(0);
    unsafe { pg_global::result(|| colw_ovf_rows_impl(unit, col, sel, out)) }
}
pub unsafe extern "C" fn sift_f1_idx_scope_stats(index: *mut HostRel, st: *mut SiftSrcStatsC) -> bool {
    unsafe { pg_result_out(index, false, |o| sift_rs_f1_idx_scope_stats(&*index, &mut *st.cast(), o)) }
}
pub unsafe extern "C" fn sift_scope_columns(
    i: *mut sift_abi::HostRel,
    kn: *const c_char,
    k: *mut c_int,
    a: *mut c_int,
) {
    unsafe {
        pg_global::result(|| {
            (*k, *a) = scope_pairs::scope_columns(&*i, (!kn.is_null()).then(|| CStr::from_ptr(kn)))?;
            Ok(())
        })
    };
}
fn scope_values<'a>(
    cx: McxtRef<'a>,
    pairs: &[crate::scope::SiftScopePairC],
) -> Result<&'a mut [i64], sift_host::SiftError> {
    let values = cx.alloc_zeroed_slice::<i64>(pairs.len().max(1))?;
    let mut n = 0;
    for pair in pairs {
        if n == 0 || values[n - 1] != pair.member {
            values[n] = pair.member;
            n += 1;
        }
    }
    Ok(&mut values[..n])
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
            let keys = (!k.is_null()).then(|| crate::guard::opt_slice(k, nk as usize));
            let pairs = scope_pairs::scope_groups(&*h, &*i, ord, PgRef::from_raw(km), &*sn, keys)?;
            let values = scope_values(McxtRef::from_raw(ptr::null_mut()), &pairs)?;
            *n = values.len() as u32;
            *o = values.as_mut_ptr();
            Ok(())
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
            let keys = (nk == 0 || !k.is_null()).then(|| crate::guard::opt_slice(k, nk.max(0) as usize));
            let name = (!kn.is_null()).then(|| CStr::from_ptr(kn));
            let pairs = scope_pairs::scope_key_pairs(&*h, &*i, name, PgRef::from_raw(km), Some(&*sn), keys)?;
            let values = scope_values(McxtRef::from_raw(ptr::null_mut()), &pairs)?;
            *n = values.len() as u32;
            *o = values.as_mut_ptr();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_read(u: *const SiftColUnitC, c: c_int, s: *const SiftColSelC, v: *mut SiftColVecC) {
    unsafe { pg_global::call(|eb| sift_rs_col_read(u, c, s, v, eb)) };
}
pub unsafe fn sift_col_filter(u: &SiftColUnitC, p: &[SiftColPredC], s: &mut SiftColSelC) -> bool {
    unsafe { pg_global::result_out(false, |o| sift_rs_col_filter(u, p, s).map(|keep| *o = keep)) }
}
pub unsafe extern "C" fn sift_col_rescan(s: *mut crate::abi::src::SiftColSourceC) -> bool {
    unsafe {
        pg_global::result_out(false, |o| {
            *o = sift_rs_col_rescan(&mut *s)?;
            Ok(())
        })
    }
}
pub(crate) unsafe fn sift_col_begin(src: &mut crate::abi::src::SiftColSourceC, preds: &[SiftColPredC]) {
    unsafe {
        pg_global::call(|err| {
            sift_rs_col_begin_zones(SiftRsColBeginZonesArgs {
                src,
                preds: preds.as_ptr(),
                npreds: preds.len() as c_int,
                zones: ptr::null(),
                nzones: 0,
                sb_lo: 0,
                sb_hi: u32::MAX,
                err,
            })
        })
    }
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
            let n = n.max(0) as usize;
            let attnos = sift_pg_base::guard::opt_slice(attnos, n);
            let values = sift_pg_base::guard::opt_slice_mut(values, n);
            let isnull = sift_pg_base::guard::opt_slice_mut(isnull, n);
            *o = src_fetch_row_try(&mut *base.cast(), tag, attnos, values, isnull)?;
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
            *o = source.source().as_ptr().cast();
            Ok(())
        })
    }
}
