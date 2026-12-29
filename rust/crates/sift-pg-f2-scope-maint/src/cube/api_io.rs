use super::abi::*;
use super::route_api::{rs_out, rs_void};
use core::ptr;
use sift_abi::HostMemCtx;
pub unsafe extern "C" fn sift_scpool_stream_and_close(
    out: *mut SiftScopeWriteC,
    p: *mut SiftScopePoolC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::emit_stream::sift_rs_f2a_scpool_stream_and_close(out, p),
            )
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_write_cb(p: *mut SiftScopePoolC, data: *const u8, len: u64) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pool::sift_rs_f2a_scpool_append(p, data.cast(), len),
            )
        })
    };
}
pub(crate) unsafe fn sift_scube_add_row(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::cube::ops::sift_rs_f2a_scube_add_row(a, r, row, map, bin_cut),
            )
        })
    };
}
pub unsafe extern "C" fn sift_scube_add_rows(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::cube::ops::sift_rs_f2a_scube_add_rows(
                    a, r, sel, nsel, map, bin_cut,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_scube_init(a: *mut SiftScopeCubeAccC, shape: SiftScopeShapeC) {
    unsafe {
        rs_void(|eb| crate::status_of(eb, crate::f2::cube::cube::sift_rs_f2a_scube_init(a, shape)))
    };
}
pub unsafe extern "C" fn sift_scube_widen(a: *mut SiftScopeCubeAccC, to: *const SiftScopeShapeC) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dim::idix_widen::sift_rs_f2a_scube_widen(&mut *a, &*to),
            )
        })
    };
}
pub unsafe extern "C" fn sift_scube_write(
    out: *mut sift_abi::ffi::CStringInfoData,
    a: *const SiftScopeCubeAccC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::cubewire::sift_rs_f2a_scube_write(out.cast(), a),
            )
        })
    };
}
pub(crate) unsafe fn sift_sday_add_rows(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    _map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dayblock::sift_rs_f2a_sday_add_rows(
                    t, shape, &*r, sel, nsel, _map, bin_cut,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_sday_merge_cube(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: *const SiftScopeCubeAccC,
    _map: *const SiftScopeDictMapC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dayblock::sift_rs_f2a_sday_merge_cube(
                    t, shape, day_id, &*src, _map,
                ),
            )
        })
    };
}
pub(crate) unsafe fn sift_smonth_add_rows(
    t: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::cube::sub_month::sift_rs_f2a_smonth_add_rows(
                    t, shape, r, sel, nsel, map, bin_cut,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_smonth_get(
    t: *mut SiftScopeMonthTableC,
    month_id: i32,
    shape: SiftScopeShapeC,
) -> *mut SiftScopeCubeAccC {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::cube::sub_month::sift_rs_f2a_smonth_get(t, month_id, shape, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_smonth_merge_cube(
    t: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    month_id: i32,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::cube::sub_month::sift_rs_f2a_smonth_merge_cube(
                    t, shape, month_id, src, map,
                ),
            )
        })
    };
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_spm_free(pm: *mut SiftScopePairMapC) {
    unsafe {
        rs_void(|eb| crate::status_of(eb, crate::f2::cube::pairmap::sift_rs_f2a_spm_free(pm)))
    };
}
pub(crate) unsafe fn sift_spm_iter_open(pm: *const SiftScopePairMapC) -> *mut SiftPairIterC {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_spm_iter_open(pm, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_spm_iter_open_from(
    pm: *const SiftScopePairMapC,
    start_member: i64,
) -> *mut SiftPairIterC {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_spm_iter_open_from(
                    pm,
                    start_member,
                    o,
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_spm_key_of(pm: *const SiftScopePairMapC, ord: u32) -> i64 {
    unsafe {
        rs_out(0i64, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pairmap::sift_rs_f2a_spm_key_of(pm, ord, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_spm_member_at(pm: &SiftScopePairMapC, pos: u32) -> SiftScopeMemberSpanC {
    unsafe {
        rs_out(SiftScopeMemberSpanC::default(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pairmap::sift_rs_f2a_spm_member_at(pm, pos, &mut *o),
            )
        })
    }
}
pub(crate) unsafe fn sift_spm_ordinal_at(pm: &SiftScopePairMapC, pos: u64) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pairmap::sift_rs_f2a_spm_ordinal_at(pm, pos, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_spm_patched(
    pm: *const SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    now: *const SiftScopeMemberKeyC,
    nnow: u32,
) -> *mut SiftScopePairMapC {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pairmap::sift_rs_f2a_spm_patched(pm, members, nm, now, nnow, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_topk_order_add(
    o: *mut SiftTopKOrderC,
    cx: *mut HostMemCtx,
    base: u32,
    rank: u32,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::heap::sift_rs_f2a_topk_order_add(o, cx, base, rank),
            )
        })
    };
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_v3_key_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    months_out: *mut *mut i32,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::native_v3_read::query::sift_rs_f2a_v3_key_months(
                    m, key_ord, months_out, o,
                ),
            )
        })
    }
}
pub unsafe extern "C" fn sift_v3_part_at(
    m: *const crate::cube::abi::SiftScopeMetaC,
    i: u32,
    out: *mut SiftScopePartMapEntryC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_part_at(m, i, out),
            )
        })
    };
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_v3_part_owner_at(
    m: *const crate::cube::abi::SiftScopeMetaC,
    i: u32,
) -> u64 {
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_part_owner_at(m, i, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_v3_part_phys_first_at(
    m: *const crate::cube::abi::SiftScopeMetaC,
    i: u32,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_part_phys_first_at(m, i, o),
            )
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_v3_resolve_local(
    m: *const crate::cube::abi::SiftScopeMetaC,
    partition_id: u64,
    local_granule: u64,
    part_gen: *mut u64,
    physical_granule: *mut u32,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_resolve_local(
                    m,
                    partition_id,
                    local_granule,
                    part_gen,
                    physical_granule,
                    o,
                ),
            )
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_v3_unreachable_bytes(m: *const crate::cube::abi::SiftScopeMetaC) -> u64 {
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::native_v3::lookup::sift_rs_f2a_v3_unreachable_bytes(m, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_scope_dirty_fast(
    old: *const SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    out: *mut *mut SiftScopeDirtyC,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dirty::sift_rs_f2a_scope_dirty_rows(
                    old,
                    pm,
                    members,
                    nm,
                    ptr::null(),
                    0,
                    false,
                    out,
                    o,
                ),
            )
        })
    }
}
pub unsafe fn sift_scube_view(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    leaf: *mut SiftScopeLeafAggC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::cube::sift_rs_f2a_scube_view(a, shape, leaf),
            )
        })
    };
}
pub unsafe extern "C" fn sift_spm_range_hits(
    pm: *const SiftScopePairMapC,
    lo: i64,
    hi: i64,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pairmap::diff::sift_rs_f2a_spm_range_hits(pm, lo, hi, o),
            )
        })
    }
}
