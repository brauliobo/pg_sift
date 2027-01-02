use crate::abi::ws::src_fetch_row_try;
use crate::abi::ws::{SiftColSelC, SiftColUnitC, SiftColVecC, SiftF1RangeC, SiftParPlanC};
use crate::core::ctest::SiftColPredC;
use crate::core::store_card::SiftSrcStatsC;
use crate::leaf::scope_pairs;
use crate::reader::meta::sift_rs_f1_idx_scope_stats;
use crate::scan::filter::sift_rs_col_filter;
use crate::scan::read::ops::sift_rs_col_read;
use crate::scan::source::ops::sift_rs_col_rescan;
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
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::{McxtOps, McxtRef};
pub fn sift_colw_sel_copy<'a>(unit: &'a SiftColUnitC, base: &SiftColSelC) -> &'a mut SiftColSelC {
    unsafe {
        &mut *crate::common::global_result_out(ptr::null_mut(), |out| {
            let sel = sift_rs_colw_sel_copy(unit, base)?;
            *out = McxtRef::from_raw(ptr::null_mut()).alloc(sel)?;
            Ok(())
        })
    }
}
pub fn sift_colw_ovf_rows(unit: &SiftColUnitC, col: c_int, sel: &SiftColSelC, out: &mut [u64]) {
    out.fill(0);
    crate::common::global_result(|| colw_ovf_rows_impl(unit, col, sel, out))
}
pub extern "C" fn sift_f1_idx_scope_stats(
    index: Option<&HostRel>,
    st: Option<&mut core::mem::MaybeUninit<SiftSrcStatsC>>,
) -> bool {
    let (Some(index), Some(st)) = (index, st) else { return false };
    crate::common::rel_result_out(Some(index), false, |o| sift_rs_f1_idx_scope_stats(index, st, o))
}
pub unsafe extern "C" fn sift_scope_columns(
    i: Option<&sift_abi::HostRel>,
    kn: *const c_char,
    k: Option<&mut c_int>,
    a: Option<&mut c_int>,
) {
    let (Some(i), Some(k), Some(a)) = (i, k, a) else { return };
    crate::common::global_result(|| {
        (*k, *a) = scope_pairs::scope_columns(i, (!kn.is_null()).then(|| unsafe { CStr::from_ptr(kn) }))?;
        Ok(())
    });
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
    h: Option<&sift_abi::HostRel>,
    i: Option<&sift_abi::HostRel>,
    ord: c_int,
    km: Option<PgRef<'_, sift_pg_base::abi::engine::CSiftKeyMap>>,
    sn: Option<&sift_abi::HostSnap>,
    k: *const i64,
    nk: u32,
    n: Option<&mut u32>,
) -> *mut i64 {
    unsafe {
        let (Some(h), Some(i), Some(sn), Some(n)) = (h, i, sn, n) else { return ptr::null_mut() };
        crate::common::global_result_out(ptr::null_mut(), |o| {
            let keys = (!k.is_null()).then(|| crate::guard::opt_slice(k, nk as usize));
            let pairs = scope_pairs::scope_groups(h, i, ord, km, sn, keys)?;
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
    crate::common::global_result_out(ptr::null_mut(), |o| unsafe {
        let keys = (nk == 0 || !k.is_null()).then(|| crate::guard::opt_slice(k, nk.max(0) as usize));
        let name = (!kn.is_null()).then(|| CStr::from_ptr(kn));
        let pairs = scope_pairs::scope_key_pairs(&*h, &*i, name, PgRef::from_raw(km), Some(&*sn), keys)?;
        let values = scope_values(McxtRef::from_raw(ptr::null_mut()), &pairs)?;
        *n = values.len() as u32;
        *o = values.as_mut_ptr();
        Ok(())
    })
}
pub unsafe extern "C" fn sift_col_read(u: *const SiftColUnitC, c: c_int, s: *const SiftColSelC, v: *mut SiftColVecC) {
    unsafe {
        crate::common::global_result(|| {
            let mut vec = SiftColVecC::default();
            sift_rs_col_read(&*u, c, s.as_ref(), &mut vec)?;
            v.write(vec);
            Ok(())
        })
    };
}
pub fn sift_col_filter(u: &SiftColUnitC, p: &[SiftColPredC], s: &mut SiftColSelC) -> bool {
    crate::common::global_result_out(false, |o| sift_rs_col_filter(u, p, s).map(|keep| *o = keep))
}
pub extern "C" fn sift_col_rescan(s: Option<&mut crate::abi::src::SiftColSourceC>) -> bool {
    let Some(s) = s else { return false };
    crate::common::global_result_out(false, |o| {
        *o = sift_rs_col_rescan(s)?;
        Ok(())
    })
}
pub extern "C" fn sift_f1_source_range(
    base: Option<PgRef<'_, sift_abi::handles::SiftAggSource>>,
    range: Option<&SiftF1RangeC>,
    cube: Option<&sift_abi::handles::SiftF1UnitSink>,
) {
    let (Some(base), Some(range)) = (base, range) else { return };
    unsafe { crate::common::global_result(|| f1_source_range_impl(&*base.as_ptr().cast(), range, cube)) };
}
pub extern "C" fn sift_f1_par_plan(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    snap: Option<&sift_abi::HostSnap>,
    cx: Option<&HostMemCtx>,
    out: Option<&mut core::mem::MaybeUninit<SiftParPlanC>>,
) {
    let (Some(cx), Some(out)) = (cx, out) else { return };
    unsafe {
        pg_result(index.map_or(ptr::null_mut(), HostRel::as_ptr), || sift_rs_f1_par_plan(heap, index, snap, cx, out))
    };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_src_fetch(
    base: PgRef<'_, sift_abi::handles::SiftAggSource>,
    tag: u64,
    attnos: Option<PgRef<'_, i16>>,
    n: c_int,
    values: Option<PgRef<'_, usize>>,
    isnull: Option<PgRef<'_, bool>>,
) -> bool {
    unsafe {
        crate::common::global_result_out(false, |o| {
            let n = n.max(0) as usize;
            let attnos = sift_pg_base::guard::opt_slice(attnos.map_or(ptr::null(), |p| p.as_ptr().cast_const()), n);
            let values = sift_pg_base::guard::opt_slice_mut(values.map_or(ptr::null_mut(), PgRef::as_ptr), n);
            let isnull = sift_pg_base::guard::opt_slice_mut(isnull.map_or(ptr::null_mut(), PgRef::as_ptr), n);
            *o = src_fetch_row_try(&mut *base.as_ptr().cast(), tag, attnos, values, isnull)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_open_reader(
    s: Option<PgRef<'_, sift_abi::handles::SiftF1Src>>,
    range: Option<&SiftF1RangeC>,
) -> *mut c_void {
    let Some(s) = s else { return ptr::null_mut() };
    unsafe {
        crate::common::global_result_out(ptr::null_mut(), |o| {
            let source = &mut *s.as_ptr().cast();
            sift_rs_f1_open_reader(source, range)?;
            *o = source.source().as_ptr().cast();
            Ok(())
        })
    }
}
