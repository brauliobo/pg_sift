//! Direct Rust forwarding (part 2) replacing former `scan/pg.c` 2-hop C↔Rust bounces.

use super::*;
use crate::r3_f1_bm_ffi::seg::hooks::seg_direct_status;

/// # Safety
/// Caller upholds `sift_rs_cseg_dirty_any` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dirty_any_try(
    seg: *mut c_void,
    from: u32,
    n: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dirty_any`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_dirty_any(
                seg.cast(),
                from,
                n,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_pagemask` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_pagemask_try(
    seg: *mut c_void,
    u: u32,
    pm: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_pagemask`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::pagg_super_ffi::sift_rs_cseg_unit_pagemask(
                seg.cast(),
                u,
                pm,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_pagemasks` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_pagemasks_try(
    seg: *mut c_void,
    first: u32,
    n: u32,
    pm: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_pagemasks`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::pagg_super_ffi::sift_rs_cseg_unit_pagemasks(
                seg.cast(),
                first,
                n,
                pm,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_count` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_count_try(
    seg: *mut c_void,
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
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::dict_search_ffi::sift_rs_cseg_dict_count(
                seg.cast(),
                col,
                op,
                c,
                rows,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_ktab` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_ktab_try(
    seg: *mut c_void,
    col: c_int,
    out: *mut *const SiftCHistDimC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_ktab`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::sets_ffi::sift_rs_cseg_ktab(seg.cast(), col, out, err),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_info_try(
    seg: *mut c_void,
    col: c_int,
    entries: *mut u32,
    values: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder(
                seg.cast(),
                col,
                entries,
                values,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_view_lazy` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_view_lazy_try(
    seg: *mut c_void,
    col: c_int,
    d: *mut SiftColDictC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict_view_lazy`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict_view_lazy(
                seg.cast(),
                col,
                d,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_get` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_get_try(
    seg: *mut c_void,
    col: c_int,
    code: u32,
    len: *mut u32,
    buf: *mut c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict_get`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict_get(
                seg.cast(),
                col,
                code,
                len,
                buf,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_live` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_live_try(
    seg: *mut c_void,
    u: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_live`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_live(seg.cast(), u, bits, err),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_group_at` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_group_at_try(
    seg: *mut c_void,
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
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder_group_at(
                seg.cast(),
                slot,
                gi,
                group,
                vs,
                ve,
                ns,
                ne,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_ends` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_ends_try(
    seg: *mut c_void,
    slot: c_int,
    entries: *mut u32,
    values: *mut u32,
    head: *mut u32,
    vtotal: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_ends`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder_ends(
                seg.cast(),
                slot,
                entries,
                values,
                head,
                vtotal,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_range` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_range_try(
    seg: *mut c_void,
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
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder_range(
                seg.cast(),
                slot,
                gval,
                vs,
                ve,
                ns,
                ne,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_seek` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_seek_try(
    seg: *mut c_void,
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
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_scan::sift_rs_cseg_gorder_seek(
                seg.cast(),
                slot,
                vs,
                ve,
                key,
                after,
                keep.cast(),
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_before` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_before_try(
    seg: *mut c_void,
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
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_scan::sift_rs_cseg_gorder_before(
                seg.cast(),
                slot,
                vs,
                ve,
                v,
                desc,
                clo,
                chi,
                memo.cast(),
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_fill` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_fill_try(
    seg: *mut c_void,
    slot: c_int,
    p: u32,
    w: u32,
    buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_fill`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder_fill(
                seg.cast(),
                slot,
                p,
                w,
                buf.cast(),
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_str` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_str_try(
    seg: *mut c_void,
    slot: c_int,
    key: u32,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_str`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_ffi::sift_rs_cseg_gorder_str(
                seg.cast(),
                slot,
                key,
                len,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_strrank` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_strrank_try(
    seg: *mut c_void,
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
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_ffi::sift_rs_cseg_gorder_strrank(
                seg.cast(),
                slot,
                s,
                len,
                after,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_view` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_view_try(
    seg: *mut c_void,
    u: u32,
    v: *mut SiftCUnitViewC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_view`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_unit_view(
                seg.cast(),
                u,
                v,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_live_rows` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_live_rows_try(
    seg: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_live_rows`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_live_rows(seg.cast(), out, err),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dirty_units` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dirty_units_try(
    seg: *mut c_void,
    dirty: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dirty_units`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_dirty_units(
                seg.cast(),
                dirty,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_dead` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_dead_try(
    seg: *mut c_void,
    u: u32,
    cx: *mut HostMemCtx,
    dead: *mut *mut u64,
    ndead: *mut u32,
    room: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_dead`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::dead::sift_rs_cseg_unit_dead(
                seg.cast(),
                u,
                cx,
                dead,
                ndead,
                room,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_is_tid` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_point_is_tid(seg: *const c_void, col: c_int) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_point_is_tid`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::points::sift_rs_cseg_point_is_tid(
            seg.cast_mut().cast(),
            col,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_count` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_point_count(seg: *const c_void, col: c_int) -> u32 {
    let (mut out, mut eb) = (0, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_point_count`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::points_stream::sift_rs_cseg_point_count(
            seg.cast_mut().cast(),
            col,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_nkeys` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_point_nkeys(seg: *const c_void, col: c_int) -> u32 {
    let (mut out, mut eb) = (0, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_point_nkeys`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::points_stream::sift_rs_cseg_point_nkeys(
            seg.cast_mut().cast(),
            col,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_grouped_by` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_grouped_by(seg: *mut c_void, col: c_int, gcol: c_int) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_grouped_by`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::gorder_ffi::sift_rs_cseg_gorder_grouped_by(
            seg.cast(),
            col,
            gcol,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_set_kinds` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_set_kinds(seg: *const c_void, col: c_int) -> u32 {
    let (mut out, mut eb) = (0, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_set_kinds`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::sets_ffi::sift_rs_cseg_set_kinds(
            seg.cast_mut().cast(),
            col,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_counted` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_counted(seg: *mut c_void, col: c_int) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_dict_counted`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict_counted(
            seg.cast(),
            col,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_group` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_group(seg: *mut c_void, slot: c_int) -> c_int {
    let (mut out, mut eb) = (-1, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_group`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder_group(
            seg.cast(),
            slot,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_super_fan` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_super_fan(seg: *const c_void) -> u32 {
    let (mut out, mut eb) = (0, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_super_fan`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::pagg_super_ffi::sift_rs_cseg_super_fan(
            seg.cast_mut().cast(),
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_super_at` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_super_at(seg: *const c_void, u: u32, skip: u32, k: *mut u32) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_super_at`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::pagg_super_ffi::sift_rs_cseg_super_at(
            seg.cast_mut().cast(),
            u,
            skip,
            k,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_super_range` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_super_range(seg: *const c_void, k: u32, first: *mut u32, n: *mut u32) {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_super_range`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::pagg_super_ffi::sift_rs_cseg_super_range(
            seg.cast_mut().cast(),
            k,
            first,
            n,
            eb.as_mut_ptr(),
        )
    };
}
/// # Safety
/// Caller upholds `sift_rs_cseg_super_of` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_super_of(seg: *const c_void, u: u32, nsu: u32, k: *mut u32) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_super_of`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::pagg_super_ffi::sift_rs_cseg_super_of(
            seg.cast_mut().cast(),
            u,
            nsu,
            k,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_lazy` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_lazy(seg: *mut c_void, col: c_int, m: u32) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_dict_lazy`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict_lazy(
            seg.cast(),
            col,
            m,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_inplace` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_inplace(seg: *mut c_void, col: c_int) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_dict_inplace`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::vers_live::sift_rs_cseg_dict_inplace(
            seg.cast(),
            col,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_has` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_has(seg: *mut c_void, col: c_int) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_has`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::gorder_ffi::sift_rs_cseg_gorder_has(
            seg.cast(),
            col,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_slot` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_slot(seg: *mut c_void, col: c_int, grouped: bool) -> c_int {
    let (mut out, mut eb) = (-1, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_slot`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder_slot(
            seg.cast(),
            col,
            grouped,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_ngroups` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_ngroups(seg: *mut c_void, slot: c_int) -> u32 {
    let (mut out, mut eb) = (0, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_ngroups`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder_ngroups(
            seg.cast(),
            slot,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_collation` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_collation(seg: *mut c_void, slot: c_int) -> u32 {
    let (mut out, mut eb) = (0, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_collation`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::gorder_ffi::sift_rs_cseg_gorder_collation(
            seg.cast(),
            slot,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_compact` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_compact(seg: *mut c_void, slot: c_int) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_gorder_compact`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::gorder_core_ffi::sift_rs_cseg_gorder_compact(
            seg.cast(),
            slot,
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dead_fits` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dead_fits(seg: *mut c_void) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: forwards validated `seg` pointer directly to Rust `sift_rs_cseg_dead_fits`.
    let _ = unsafe {
        crate::r3_f1_bm_ffi::seg::dead::sift_rs_cseg_dead_fits(
            seg.cast(),
            &mut out,
            eb.as_mut_ptr(),
        )
    };
    out
}
