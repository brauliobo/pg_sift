//! Direct Rust forwarding (part 2) replacing former `scan/pg.c` 2-hop C↔Rust bounces.

use super::*;
use crate::seg::hooks::seg_direct_status;

/// Runs an export that answers through `out`, which keeps `init` when it fails.
#[inline]
fn direct_out<T>(init: T, call: impl FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus) -> T {
    let (mut out, mut eb) = (init, SiftErrBuf::uninit_header());
    let _ = call(&mut out, eb.as_mut_ptr());
    out
}

/// # Safety
/// Caller upholds `sift_rs_cseg_dirty_any` pointer contracts.
#[inline]
pub unsafe fn cseg_dirty_any_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    from: u32,
    n: u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dirty_any`.
    unsafe {
        seg_direct_status(
            seg,
            crate::seg::seg_core_exports::sift_rs_cseg_dirty_any(seg, from, n, out, err),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_pagemask` pointer contracts.
#[inline]
pub unsafe fn cseg_unit_pagemask_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    pm: *mut u64,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_pagemask`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::pagg_super_exports::sift_rs_cseg_unit_pagemask(seg, u, pm, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_pagemasks` pointer contracts.
#[inline]
pub unsafe fn cseg_unit_pagemasks_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    first: u32,
    n: u32,
    pm: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_pagemasks`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::pagg_super_exports::sift_rs_cseg_unit_pagemasks(seg, first, n, pm)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_count` pointer contracts.
#[inline]
pub unsafe fn cseg_dict_count_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict_count`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::dict_search_exports::sift_rs_cseg_dict_count(seg, col, op, c, rows, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_ktab` pointer contracts.
#[inline]
pub unsafe fn cseg_ktab_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    out: *mut *const SiftCHistDimC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_ktab`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::sets_exports::sift_rs_cseg_ktab(seg, col, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_info_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    entries: *mut u32,
    values: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_core_exports::sift_rs_cseg_gorder(seg, col, entries, values, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_view_lazy` pointer contracts.
#[inline]
pub unsafe fn cseg_dict_view_lazy_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    d: *mut SiftColDictC,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict_view_lazy`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::dict_exports::sift_rs_cseg_dict_view_lazy(seg, col, d, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_get` pointer contracts.
#[inline]
pub unsafe fn cseg_dict_get_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    code: u32,
    len: &mut u32,
    buf: *mut c_char,
    out: &mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict_get`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::dict_exports::sift_rs_cseg_dict_get(seg, col, code, len, buf, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_live` pointer contracts.
#[inline]
pub unsafe fn cseg_live_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_live`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::seg_core_exports::sift_rs_cseg_live(seg, u, bits)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_group_at` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_group_at_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    gi: u32,
    group: *mut i64,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_group_at`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_core_exports::sift_rs_cseg_gorder_group_at(
                    seg, slot, gi, group, vs, ve, ns, ne,
                )
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_ends` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_ends_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    entries: *mut u32,
    values: *mut u32,
    head: &mut u32,
    vtotal: &mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_ends`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_core_exports::sift_rs_cseg_gorder_ends(
                    seg, slot, entries, values, head, vtotal, out,
                )
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_range` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_range_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    gval: i64,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_range`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_core_exports::sift_rs_cseg_gorder_range(
                    seg, slot, gval, vs, ve, ns, ne,
                )
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_seek` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_seek_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    vs: u32,
    ve: u32,
    key: i64,
    after: bool,
    keep: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_seek`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_scan::sift_rs_cseg_gorder_seek(
                    seg,
                    slot,
                    vs,
                    ve,
                    key,
                    after,
                    keep.cast(),
                    out,
                )
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_before` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_before_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    vs: u32,
    ve: u32,
    v: i64,
    desc: bool,
    clo: *mut u32,
    chi: *mut u32,
    memo: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_before`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_scan::sift_rs_cseg_gorder_before(
                    seg,
                    slot,
                    vs,
                    ve,
                    v,
                    desc,
                    clo,
                    chi,
                    memo.cast(),
                    out,
                )
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_fill` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_fill_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    p: u32,
    w: u32,
    buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_fill`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_core_exports::sift_rs_cseg_gorder_fill(
                    seg,
                    slot,
                    p,
                    w,
                    buf.cast(),
                )
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_str` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_str_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    key: u32,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_str`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_exports::sift_rs_cseg_gorder_str(seg, slot, key, len, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_strrank` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_strrank_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    s: *const c_char,
    len: u32,
    after: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_strrank`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::gorder_exports::sift_rs_cseg_gorder_strrank(
                    seg, slot, s, len, after, out,
                )
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_view` pointer contracts.
#[inline]
pub unsafe fn cseg_unit_view_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    v: &mut SiftCUnitViewC,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_view`.
    unsafe {
        seg_direct_status(
            seg,
            crate::seg::seg_core_exports::sift_rs_cseg_unit_view(seg, u, v, out, err),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_live_rows` pointer contracts.
#[inline]
pub unsafe fn cseg_live_rows_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_live_rows`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::seg_core_exports::sift_rs_cseg_live_rows(seg, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dirty_units` pointer contracts.
#[inline]
pub unsafe fn cseg_dirty_units_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    dirty: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dirty_units`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::seg_core_exports::sift_rs_cseg_dirty_units(seg, dirty)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_dead` pointer contracts.
#[inline]
pub unsafe fn cseg_unit_dead_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    cx: *mut HostMemCtx,
    dead: &mut *mut u64,
    ndead: &mut u32,
    room: &mut u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_dead`.
    unsafe {
        seg_direct_status(
            seg,
            sift_pg_base::guard::run_ffi(err, || {
                crate::seg::dead::sift_rs_cseg_unit_dead(seg, u, cx, dead, ndead, room, out)
            }),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_is_tid` pointer contracts.
#[inline]
pub unsafe fn cseg_point_is_tid(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_point_is_tid`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::points::sift_rs_cseg_point_is_tid(seg.cast_mut(), col, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_count` pointer contracts.
#[inline]
pub unsafe fn cseg_point_count(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> u32 {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_point_count`.
    direct_out(0, |out, eb| unsafe {
        crate::seg::points_stream::sift_rs_cseg_point_count(seg.cast_mut(), col, out, eb)
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_nkeys` pointer contracts.
#[inline]
pub unsafe fn cseg_point_nkeys(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> u32 {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_point_nkeys`.
    direct_out(0, |out, eb| unsafe {
        crate::seg::points_stream::sift_rs_cseg_point_nkeys(seg.cast_mut(), col, out, eb)
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_grouped_by` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_grouped_by(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    gcol: c_int,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_grouped_by`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::gorder_exports::sift_rs_cseg_gorder_grouped_by(seg, col, gcol, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_set_kinds` pointer contracts.
#[inline]
pub unsafe fn cseg_set_kinds(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> u32 {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_set_kinds`.
    direct_out(0, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::sets_exports::sift_rs_cseg_set_kinds(seg.cast_mut(), col, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_counted` pointer contracts.
#[inline]
pub unsafe fn cseg_dict_counted(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_dict_counted`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::dict_exports::sift_rs_cseg_dict_counted(seg, col, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_group` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_group(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
) -> c_int {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_group`.
    direct_out(-1, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::gorder_core_exports::sift_rs_cseg_gorder_group(seg, slot, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_super_fan` pointer contracts.
#[inline]
pub unsafe fn cseg_super_fan(seg: *const sift_pg_col::host::types::SiftColSegmentC) -> u32 {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_super_fan`.
    direct_out(0, |out, eb| unsafe {
        crate::seg::pagg_super_exports::sift_rs_cseg_super_fan(seg.cast_mut(), out, eb)
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_super_at` pointer contracts.
#[inline]
pub unsafe fn cseg_super_at(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    skip: u32,
    k: &mut u32,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_super_at`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::pagg_super_exports::sift_rs_cseg_super_at(seg.cast_mut(), u, skip, k, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_super_range` pointer contracts.
#[inline]
pub unsafe fn cseg_super_range(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    k: u32,
    first: &mut u32,
    n: &mut u32,
) {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_super_range`.
    let _ = unsafe {
        sift_pg_base::guard::run_ffi(eb.as_mut_ptr(), || {
            crate::seg::pagg_super_exports::sift_rs_cseg_super_range(seg.cast_mut(), k, first, n)
        })
    };
}
/// # Safety
/// Caller upholds `sift_rs_cseg_super_of` pointer contracts.
#[inline]
pub unsafe fn cseg_super_of(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    nsu: u32,
    k: *mut u32,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_super_of`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::pagg_super_exports::sift_rs_cseg_super_of(seg.cast_mut(), u, nsu, k, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_lazy` pointer contracts.
#[inline]
pub unsafe fn cseg_dict_lazy(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    m: u32,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_dict_lazy`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::dict_exports::sift_rs_cseg_dict_lazy(seg, col, m, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_inplace` pointer contracts.
#[inline]
pub unsafe fn cseg_dict_inplace(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_dict_inplace`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::vers_live::sift_rs_cseg_dict_inplace(seg, col, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_has` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_has(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_has`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::gorder_exports::sift_rs_cseg_gorder_has(seg, col, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_slot` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_slot(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    grouped: bool,
) -> c_int {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_slot`.
    direct_out(-1, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::gorder_core_exports::sift_rs_cseg_gorder_slot(seg, col, grouped, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_ngroups` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_ngroups(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
) -> u32 {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_ngroups`.
    direct_out(0, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::gorder_core_exports::sift_rs_cseg_gorder_ngroups(seg, slot, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_collation` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_collation(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
) -> u32 {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_collation`.
    direct_out(0, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::gorder_exports::sift_rs_cseg_gorder_collation(seg, slot, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_compact` pointer contracts.
#[inline]
pub unsafe fn cseg_gorder_compact(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
) -> bool {
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_compact`.
    direct_out(false, |out, eb| unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            crate::seg::gorder_core_exports::sift_rs_cseg_gorder_compact(seg, slot, out)
        })
    })
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dead_fits` pointer contracts.
#[inline]
pub unsafe fn cseg_dead_fits(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_dead_fits`.
    let _ = unsafe { crate::seg::dead::sift_rs_cseg_dead_fits(seg, &mut out, eb.as_mut_ptr()) };
    out
}
