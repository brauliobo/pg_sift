use super::abi::*;
use super::route_api::{rs_out, rs_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::pg::PgBytes;
pub(crate) unsafe fn sift_scube_add_row(a: &mut SiftScopeCubeAccC, r: &SiftScopeRowsC, row: u32, bin_cut: &[[f64; 2]]) {
    unsafe { rs_void(|| crate::f2::cube::cube::ops::scube_add_row_inner(a, r, row, bin_cut)) };
}
pub unsafe fn sift_scube_add_rows(
    a: &mut SiftScopeCubeAccC,
    r: &SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    bin_cut: &[[f64; 2]],
) {
    unsafe {
        rs_void(|| crate::f2::cube::cube::ops::sift_rs_f2a_scube_add_rows(a, r, selected_rows(sel, nsel), bin_cut))
    };
}
pub unsafe fn sift_scube_init(a: &mut SiftScopeCubeAccC, shape: SiftScopeShapeC) {
    unsafe { rs_void(|| crate::f2::cube::cube::sift_rs_f2a_scube_init(a, shape)) };
}
pub unsafe extern "C" fn sift_scube_widen(a: Option<&mut SiftScopeCubeAccC>, to: Option<&SiftScopeShapeC>) {
    if let (Some(a), Some(to)) = (a, to) {
        unsafe { rs_void(|| crate::f2::cube::dim::idix_widen::sift_rs_f2a_scube_widen(a, to)) };
    }
}
pub unsafe fn sift_scube_write(out: *mut sift_abi::ffi::CStringInfoData, a: *const SiftScopeCubeAccC) {
    unsafe { rs_void(|| crate::f2::cube::cubewire::sift_rs_f2a_scube_write(PgBytes::from_mut(out.cast()), &*a)) };
}
pub(crate) unsafe fn sift_sday_add_rows(
    t: &mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    r: &SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    bin_cut: &[[f64; 2]],
) {
    unsafe {
        rs_void(|| {
            crate::f2::cube::dayblock::sift_rs_f2a_sday_add_rows(t, shape, &*r, selected_rows(sel, nsel), bin_cut)
        })
    };
}
pub unsafe fn sift_sday_merge_cube(
    t: &mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: &SiftScopeCubeAccC,
) {
    unsafe { rs_void(|| crate::f2::cube::dayblock::sift_rs_f2a_sday_merge_cube(&mut *t, shape, day_id, &*src)) };
}
pub(crate) unsafe fn sift_smonth_add_rows(
    t: &mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    r: &SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    bin_cut: &[[f64; 2]],
) {
    unsafe {
        rs_void(|| {
            crate::f2::cube::cube::sub_month::sift_rs_f2a_smonth_add_rows(
                &mut *t,
                shape,
                r,
                selected_rows(sel, nsel),
                bin_cut,
            )
        })
    };
}
pub unsafe fn sift_smonth_merge_cube(
    t: &mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    month_id: i32,
    src: &SiftScopeCubeAccC,
) {
    unsafe { rs_void(|| crate::f2::cube::cube::sub_month::sift_rs_f2a_smonth_merge_cube(t, shape, month_id, src)) };
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_spm_free(pm: *mut SiftScopePairMapC) {
    unsafe { rs_void(|| crate::f2::cube::pairmap::sift_rs_f2a_spm_free(pm)) };
}
pub(crate) unsafe fn sift_spm_member_at(pm: &SiftScopePairMapC, pos: u32) -> SiftScopeMemberSpanC {
    unsafe {
        rs_out(SiftScopeMemberSpanC::default(), |o| {
            crate::f2::cube::pairmap::sift_rs_f2a_spm_member_at(pm, pos, &mut *o)
        })
    }
}
pub(crate) unsafe fn sift_spm_ordinal_at(pm: &SiftScopePairMapC, pos: u64) -> u32 {
    unsafe { rs_out(0u32, |o| crate::f2::cube::pairmap::sift_rs_f2a_spm_ordinal_at(pm, pos, &mut *o)) }
}
pub(crate) unsafe fn sift_spm_patched(
    pm: &SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    now: *const SiftScopeMemberKeyC,
    nnow: u32,
) -> *mut SiftScopePairMapC {
    unsafe {
        rs_out(ptr::null_mut(), |o| {
            crate::f2::cube::pairmap::sift_rs_f2a_spm_patched(&*pm, members, nm, now, nnow, &mut *o)
        })
    }
}
pub(crate) unsafe fn sift_topk_order_add(o: &mut SiftTopKOrderC, cx: &HostMemCtx, base: u32, rank: u32) {
    unsafe { rs_void(|| crate::f2::cube::heap::sift_rs_f2a_topk_order_add(o, cx, base, rank)) };
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_v3_key_months(
    m: &crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    months_out: *mut *mut i32,
) -> u32 {
    unsafe {
        rs_out(0u32, |o| {
            crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_key_months(m, key_ord, &mut *months_out, &mut *o)
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_v3_part_owner_at(m: &crate::cube::abi::SiftScopeMetaC, i: u32) -> u64 {
    unsafe { rs_out(0u64, |o| crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_part_owner_at(m, i, &mut *o)) }
}
pub(crate) unsafe fn sift_v3_part_phys_first_at(m: &crate::cube::abi::SiftScopeMetaC, i: u32) -> u32 {
    unsafe { rs_out(0u32, |o| crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_part_phys_first_at(m, i, &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_v3_resolve_local(
    m: &crate::cube::abi::SiftScopeMetaC,
    partition_id: u64,
    local_granule: u64,
    part_gen: Option<&mut u64>,
    physical_granule: Option<&mut u32>,
) -> bool {
    unsafe {
        rs_out(false, |o| {
            crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_resolve_local(
                m,
                partition_id,
                local_granule,
                part_gen,
                physical_granule,
                &mut *o,
            )
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_v3_unreachable_bytes(m: &crate::cube::abi::SiftScopeMetaC) -> u64 {
    unsafe { rs_out(0u64, |o| crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_unreachable_bytes(m, &mut *o)) }
}
pub(crate) unsafe fn sift_scope_dirty_fast(
    old: &SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    out: *mut *mut SiftScopeDirtyC,
) -> u32 {
    unsafe { super::api_build::sift_scope_dirty_rows(old, pm, members, nm, ptr::null(), 0, false, out) }
}

unsafe fn selected_rows<'a>(sel: *const u32, n: u32) -> impl Iterator<Item = u32> + 'a {
    let rows = (!sel.is_null()).then(|| unsafe { sift_pg_base::guard::opt_slice(sel, n as usize) });
    (0..n).map(move |i| rows.map_or(i, |r| r[i as usize]))
}
