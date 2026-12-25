//! Direct C-ABI entrypoints for external F2 scope/agg callers of `f2a_cube_ffi`.

use core::ffi::c_void;
#[allow(unused_imports)]
use core::mem::MaybeUninit;
#[allow(unused_imports)]
use core::ptr;

#[allow(unused_imports)]
use sift_abi::HostMemCtx;

use super::abi::*;
use super::route_api::{rs_out, rs_void};

/// Direct C-ABI entrypoint `sift_scpool_stream_and_close`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_stream_and_close(
    out: *mut SiftScopeWriteC,
    p: *mut SiftScopePoolC,
) {
    // SAFETY: delegates via `rs_void` to `emit_stream::sift_rs_f2a_scpool_stream_and_close`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::emit_stream::sift_rs_f2a_scpool_stream_and_close(out, p, eb)
        })
    };
}

/// Direct C-ABI entrypoint `sift_scpool_write_cb`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_write_cb(
    p: *mut SiftScopePoolC,
    data: *const c_void,
    len: u64,
) {
    // SAFETY: delegates via `rs_void` to `pool::sift_rs_f2a_scpool_append`.
    unsafe { rs_void(|eb| crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_append(p, data, len, eb)) };
}

/// Direct C-ABI entrypoint `sift_scube_add_row`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_add_row(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) {
    // SAFETY: delegates via `rs_void` to `cube::ops::sift_rs_f2a_scube_add_row`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::cube::ops::sift_rs_f2a_scube_add_row(a, r, row, map, bin_cut, eb)
        })
    };
}

/// Direct C-ABI entrypoint `sift_scube_add_rows`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_add_rows(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) {
    // SAFETY: delegates via `rs_void` to `cube::ops::sift_rs_f2a_scube_add_rows`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::cube::ops::sift_rs_f2a_scube_add_rows(
                a, r, sel, nsel, map, bin_cut, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scube_init`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_init(a: *mut SiftScopeCubeAccC, shape: SiftScopeShapeC) {
    // SAFETY: delegates via `rs_void` to `cube::sift_rs_f2a_scube_init`.
    unsafe { rs_void(|eb| crate::f2a_cube_ffi::cube::sift_rs_f2a_scube_init(a, shape, eb)) };
}

/// Direct C-ABI entrypoint `sift_scube_merge`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_merge(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
) {
    // SAFETY: delegates via `rs_void` to `cube::ops::sift_rs_f2a_scube_merge`.
    unsafe {
        rs_void(|eb| crate::f2a_cube_ffi::cube::ops::sift_rs_f2a_scube_merge(dst, src, map, eb))
    };
}

/// Direct C-ABI entrypoint `sift_scube_widen`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_widen(a: *mut SiftScopeCubeAccC, to: *const SiftScopeShapeC) {
    // SAFETY: delegates via `rs_void` to `dim::idix_widen::sift_rs_f2a_scube_widen`.
    unsafe {
        rs_void(|eb| crate::f2a_cube_ffi::dim::idix_widen::sift_rs_f2a_scube_widen(a, to, eb))
    };
}

/// Direct C-ABI entrypoint `sift_scube_write`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_write(out: *mut c_void, a: *const SiftScopeCubeAccC) {
    // SAFETY: delegates via `rs_void` to `cubewire::sift_rs_f2a_scube_write`.
    unsafe { rs_void(|eb| crate::f2a_cube_ffi::cubewire::sift_rs_f2a_scube_write(out, a, eb)) };
}

/// Direct C-ABI entrypoint `sift_sday_add_rows`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sday_add_rows(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    _map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) {
    // SAFETY: delegates via `rs_void` to `dayblock::sift_rs_f2a_sday_add_rows`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::dayblock::sift_rs_f2a_sday_add_rows(
                t, shape, r, sel, nsel, _map, bin_cut, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_sday_merge_cube`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sday_merge_cube(
    t: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    day_id: i32,
    src: *const SiftScopeCubeAccC,
    _map: *const SiftScopeDictMapC,
) {
    // SAFETY: delegates via `rs_void` to `dayblock::sift_rs_f2a_sday_merge_cube`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::dayblock::sift_rs_f2a_sday_merge_cube(
                t, shape, day_id, src, _map, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_smonth_add_rows`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_smonth_add_rows(
    t: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) {
    // SAFETY: delegates via `rs_void` to `cube::sub_month::sift_rs_f2a_smonth_add_rows`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::cube::sub_month::sift_rs_f2a_smonth_add_rows(
                t, shape, r, sel, nsel, map, bin_cut, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_smonth_get`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_smonth_get(
    t: *mut SiftScopeMonthTableC,
    month_id: i32,
    shape: SiftScopeShapeC,
) -> *mut SiftScopeCubeAccC {
    // SAFETY: delegates via `rs_out` to `cube::sub_month::sift_rs_f2a_smonth_get`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2a_cube_ffi::cube::sub_month::sift_rs_f2a_smonth_get(t, month_id, shape, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_smonth_merge_cube`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_smonth_merge_cube(
    t: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    month_id: i32,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
) {
    // SAFETY: delegates via `rs_void` to `cube::sub_month::sift_rs_f2a_smonth_merge_cube`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::cube::sub_month::sift_rs_f2a_smonth_merge_cube(
                t, shape, month_id, src, map, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_spm_diff`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_diff(
    a: *const SiftScopePairMapC,
    b: *const SiftScopePairMapC,
    dirty_out: *mut *mut SiftScopeDirtyC,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `pairmap::diff::sift_rs_f2a_spm_diff`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::pairmap::diff::sift_rs_f2a_spm_diff(a, b, dirty_out, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_find`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_find(
    pm: *mut SiftScopePairMapC,
    member: i64,
    lo: *mut u64,
    hi: *mut u64,
) -> bool {
    // SAFETY: delegates via `rs_out` to `pairmap::diff::sift_rs_f2a_spm_find`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::pairmap::diff::sift_rs_f2a_spm_find(pm, member, lo, hi, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_free`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_free(pm: *mut SiftScopePairMapC) {
    // SAFETY: delegates via `rs_void` to `pairmap::sift_rs_f2a_spm_free`.
    unsafe { rs_void(|eb| crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_free(pm, eb)) };
}

/// Direct C-ABI entrypoint `sift_spm_iter_open`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_iter_open(pm: *const SiftScopePairMapC) -> *mut SiftPairIterC {
    // SAFETY: delegates via `rs_out` to `pair_ckpt::iter::sift_rs_f2a_spm_iter_open`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2a_cube_ffi::pair_ckpt::iter::sift_rs_f2a_spm_iter_open(pm, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_iter_open_from`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_iter_open_from(
    pm: *const SiftScopePairMapC,
    start_member: i64,
) -> *mut SiftPairIterC {
    // SAFETY: delegates via `rs_out` to `pair_ckpt::iter::sift_rs_f2a_spm_iter_open_from`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2a_cube_ffi::pair_ckpt::iter::sift_rs_f2a_spm_iter_open_from(
                pm,
                start_member,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_key_of`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_key_of(pm: *const SiftScopePairMapC, ord: u32) -> i64 {
    // SAFETY: delegates via `rs_out` to `pairmap::sift_rs_f2a_spm_key_of`.
    unsafe {
        rs_out(0i64, |o, eb| {
            crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_key_of(pm, ord, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_key_ordinal`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_key_ordinal(pm: *const SiftScopePairMapC, key: i64) -> i32 {
    // SAFETY: delegates via `rs_out` to `pairmap::sift_rs_f2a_spm_key_ordinal`.
    unsafe {
        rs_out(0i32, |o, eb| {
            crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_key_ordinal(pm, key, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_member_at`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_member_at(
    pm: *const SiftScopePairMapC,
    pos: u32,
) -> SiftScopeMemberSpanC {
    // SAFETY: delegates via `rs_out` to `pairmap::sift_rs_f2a_spm_member_at`.
    unsafe {
        rs_out(
            MaybeUninit::<SiftScopeMemberSpanC>::zeroed().assume_init(),
            |o, eb| crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_member_at(pm, pos, o, eb),
        )
    }
}

/// Direct C-ABI entrypoint `sift_spm_member_lower_bound`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_member_lower_bound(
    pm: *const SiftScopePairMapC,
    member: i64,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `pairmap::sift_rs_f2a_spm_member_lower_bound`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_member_lower_bound(pm, member, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_next`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_next(it: *mut SiftScopeOwnersC, ord: *mut u32) -> bool {
    // SAFETY: delegates via `rs_out` to `pairmap::diff::sift_rs_f2a_spm_next`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::pairmap::diff::sift_rs_f2a_spm_next(it, ord, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_ordinal_at`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_ordinal_at(pm: *const SiftScopePairMapC, pos: u64) -> u32 {
    // SAFETY: delegates via `rs_out` to `pairmap::sift_rs_f2a_spm_ordinal_at`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_ordinal_at(pm, pos, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_owners`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_owners(
    pm: *const SiftScopePairMapC,
    member: i64,
) -> SiftScopeOwnersC {
    // SAFETY: delegates via `rs_out` to `pairmap::diff::sift_rs_f2a_spm_owners`.
    unsafe {
        rs_out(
            MaybeUninit::<SiftScopeOwnersC>::zeroed().assume_init(),
            |o, eb| crate::f2a_cube_ffi::pairmap::diff::sift_rs_f2a_spm_owners(pm, member, o, eb),
        )
    }
}

/// Direct C-ABI entrypoint `sift_spm_owns_key`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_owns_key(
    pm: *const SiftScopePairMapC,
    member: i64,
    key: i64,
) -> bool {
    // SAFETY: delegates via `rs_out` to `pairmap::diff::sift_rs_f2a_spm_owns_key`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::pairmap::diff::sift_rs_f2a_spm_owns_key(pm, member, key, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_patched`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_patched(
    pm: *const SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    now: *const SiftScopeMemberKeyC,
    nnow: u32,
) -> *mut SiftScopePairMapC {
    // SAFETY: delegates via `rs_out` to `pairmap::sift_rs_f2a_spm_patched`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_patched(pm, members, nm, now, nnow, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_spm_primary_key`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_primary_key(
    pm: *mut SiftScopePairMapC,
    member: i64,
    multi: *mut bool,
) -> i64 {
    // SAFETY: delegates via `rs_out` to `pairmap::diff::sift_rs_f2a_spm_primary_key`.
    unsafe {
        rs_out(0i64, |o, eb| {
            crate::f2a_cube_ffi::pairmap::diff::sift_rs_f2a_spm_primary_key(
                pm, member, multi, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_topk_order_add`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_topk_order_add(
    o: *mut SiftTopKOrderC,
    cx: *mut HostMemCtx,
    base: u32,
    rank: u32,
) {
    // SAFETY: delegates via `rs_void` to `heap::sift_rs_f2a_topk_order_add`.
    unsafe {
        rs_void(|eb| crate::f2a_cube_ffi::heap::sift_rs_f2a_topk_order_add(o, cx, base, rank, eb))
    };
}

/// Direct C-ABI entrypoint `sift_topk_write`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_topk_write(
    h: *const SiftTopKHeapC,
    wide: bool,
    out: *mut c_void,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `heap::sift_rs_f2a_topk_write`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::heap::sift_rs_f2a_topk_write(h, wide, out, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_v3_key_months`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_v3_key_months(
    m: *const c_void,
    key_ord: u32,
    months_out: *mut *mut i32,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `native_v3_read::query::sift_rs_f2a_v3_key_months`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::native_v3_read::query::sift_rs_f2a_v3_key_months(
                m, key_ord, months_out, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_v3_part_at`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_v3_part_at(
    m: *const c_void,
    i: u32,
    out: *mut SiftScopePartMapEntryC,
) {
    // SAFETY: delegates via `rs_void` to `native_v3::lookup::sift_rs_f2a_v3_part_at`.
    unsafe {
        rs_void(|eb| crate::f2a_cube_ffi::native_v3::lookup::sift_rs_f2a_v3_part_at(m, i, out, eb))
    };
}

/// Direct C-ABI entrypoint `sift_v3_part_dir_find_at`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_v3_part_dir_find_at(
    m: *const c_void,
    partition_id: u64,
    pidx_out: *mut u64,
    out: *mut ScopePartitionV3C,
) -> bool {
    // SAFETY: delegates via `rs_out` to `native_v3::lookup::sift_rs_f2a_v3_part_dir_find_at`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::native_v3::lookup::sift_rs_f2a_v3_part_dir_find_at(
                m,
                partition_id,
                pidx_out,
                out,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_v3_part_owner_at`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_v3_part_owner_at(m: *const c_void, i: u32) -> u64 {
    // SAFETY: delegates via `rs_out` to `native_v3::lookup::sift_rs_f2a_v3_part_owner_at`.
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::f2a_cube_ffi::native_v3::lookup::sift_rs_f2a_v3_part_owner_at(m, i, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_v3_part_phys_first_at`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_v3_part_phys_first_at(m: *const c_void, i: u32) -> u32 {
    // SAFETY: delegates via `rs_out` to `native_v3::lookup::sift_rs_f2a_v3_part_phys_first_at`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::native_v3::lookup::sift_rs_f2a_v3_part_phys_first_at(m, i, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_v3_resolve_local`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_v3_resolve_local(
    m: *const c_void,
    partition_id: u64,
    local_granule: u64,
    part_gen: *mut u64,
    physical_granule: *mut u32,
) -> bool {
    // SAFETY: delegates via `rs_out` to `native_v3::lookup::sift_rs_f2a_v3_resolve_local`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::native_v3::lookup::sift_rs_f2a_v3_resolve_local(
                m,
                partition_id,
                local_granule,
                part_gen,
                physical_granule,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_v3_unreachable_bytes`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_v3_unreachable_bytes(m: *const c_void) -> u64 {
    // SAFETY: delegates via `rs_out` to `native_v3::lookup::sift_rs_f2a_v3_unreachable_bytes`.
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::f2a_cube_ffi::native_v3::lookup::sift_rs_f2a_v3_unreachable_bytes(m, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_dirty_fast`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dirty_fast(
    old: *const SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    out: *mut *mut SiftScopeDirtyC,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `dirty::sift_rs_f2a_scope_dirty_rows`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::dirty::sift_rs_f2a_scope_dirty_rows(
                old,
                pm,
                members,
                nm,
                ptr::null(),
                0,
                false,
                out,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_excl_cube_mask_stored`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_cube_mask_stored(
    m: *const c_void,
    key_ord: u32,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_excl_cube_mask_stored`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_cube_mask_stored(
                m, key_ord, month, need, out, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_excl_year_cube_mask_stored`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_year_cube_mask_stored(
    m: *const c_void,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_excl_year_cube_mask_stored`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_year_cube_mask_stored(
                m, key_ord, year, need, out, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_excl_dayrange_cube_stored`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_dayrange_cube_stored(
    m: *const c_void,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_excl_dayrange_cube_stored`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_dayrange_cube_stored(
                m, key_ord, lo_day, hi_day, out, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_excl_days_cubes_stored`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_days_cubes_stored(
    m: *const c_void,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
) -> bool {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_excl_days_cubes_stored`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_days_cubes_stored(
                m, key_ord, lo_day, hi_day, day, has, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scube_sub`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_sub(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `cube::sub_month::sift_rs_f2a_scube_sub_tracked`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::cube::sub_month::sift_rs_f2a_scube_sub_tracked(
                dst,
                src,
                crate::f2a_cube_ffi::delta::need_all_mask(),
                ptr::null_mut(),
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scube_view`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_view(
    a: *mut SiftScopeCubeAccC,
    shape: SiftScopeShapeC,
    leaf: *mut SiftScopeLeafAggC,
) {
    // SAFETY: delegates via `rs_void` to `cube::sift_rs_f2a_scube_view`.
    unsafe {
        rs_void(|eb| crate::f2a_cube_ffi::cube::sift_rs_f2a_scube_view(a, shape, leaf, eb));
    }
}

/// Direct C-ABI entrypoint `sift_spm_range_hits`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spm_range_hits(
    pm: *const SiftScopePairMapC,
    lo: i64,
    hi: i64,
) -> bool {
    // SAFETY: delegates via `rs_out` to `pairmap::diff::sift_rs_f2a_spm_range_hits`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::pairmap::diff::sift_rs_f2a_spm_range_hits(pm, lo, hi, o, eb)
        })
    }
}
