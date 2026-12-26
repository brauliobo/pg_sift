//! Direct `pg_rs_call` / `seg_rs_call` C-ABI exports replacing C trampolines from
//! `f1_pg_order_write.c`, `f1_pg_scope.c`, and `f1_pg_seg.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::{SiftCUnitViewC, SiftColBatchC};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::SiftColFillC;
use crate::r3_f1_bm_ffi::leaf_b1::{seg_gen_rs_call, seg_rs_call, seg_rs_call_out};
use crate::r3_f1_bm_ffi::scope::fill::SiftScopeFillHeadC;
use crate::r3_f1_bm_ffi::seg::{SegPrivC, SiftColSegmentC};

// ---- order / seg_write ----

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_colk_write(
    w: *mut c_void,
    in_b: *const *mut SiftColBatchC,
    nin: c_int,
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    unit_rows: u32,
    cx: *mut HostMemCtx,
    unit_base: u32,
) -> c_int {
    let mut out = 0 as c_int;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::order::sift_rs_colk_write(
                w.cast(),
                in_b,
                nin,
                schema,
                leaf,
                nleaf,
                unit_rows,
                cx,
                unit_base,
                &mut out,
                eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_colw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    schema: *const SiftColSchema,
    pol: *const c_void,
    format: c_int,
    parent: *mut HostMemCtx,
    budget: usize,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::seg_write::begin::sift_rs_colw_begin(
                wt,
                seg_gen,
                schema,
                pol.cast(),
                format,
                parent,
                budget,
                &mut out,
                eb,
            )
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_set_preagg(w: *mut c_void, spec: *const c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::seg_write::sift_rs_colw_set_preagg(w.cast(), spec.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_set_keyed(
    w: *mut c_void,
    aim_rows: u32,
    cut: *const c_int,
    ncut: c_int,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::seg_write::sift_rs_colw_set_keyed(
                w.cast(),
                aim_rows,
                cut,
                ncut,
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_set_fill(w: *mut c_void, fill: *mut SiftColFillC) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::seg_write::sift_rs_colw_set_fill(w.cast(), fill, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_add(w: *mut c_void, b: *const SiftColBatchC) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::seg_write::sift_rs_colw_add(w.cast(), b, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_finish(w: *mut c_void, entry: *mut SiftSegEntry) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish(w.cast(), entry, eb)
        });
    }
}

// ---- scope ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_fill_begin(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    rows: u64,
) -> *mut SiftScopeFillHeadC {
    let mut out = ptr::null_mut();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::scope::fill::sift_rs_scope_fill_begin(
                index, mcxt, rows, &mut out, eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_fill_member(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    ty: u32,
    d: usize,
) -> i64 {
    let mut out = 0i64;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::scope::fill::sift_rs_scope_fill_member(
                f, scope, ty, d, &mut out, eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_fill_members(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    b: *const SiftColBatchC,
) -> *const i64 {
    let mut out = ptr::null();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::scope::fill::sift_rs_scope_fill_members(f, scope, b, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_scope_fill_expand(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    fk: *const i64,
    nulls: *const u64,
    nrows: u32,
    row: *mut *mut u32,
    key: *mut *mut i64,
    cap: *mut u32,
) -> u32 {
    let mut out = 0u32;
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::scope::fill::sift_rs_scope_fill_expand(
                f, scope, fk, nulls, nrows, row, key, cap, &mut out, eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_floor_after_build(index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::scope::floor_sample::sift_rs_scope_floor_after_build(index, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_precheck(heap: *mut c_void, index: *mut c_void) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::scope::floor_sample::sift_rs_scope_precheck(heap, index, eb)
        });
    }
}

// ---- seg ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_ver_range(
    seg: *mut SiftColSegmentC,
    xmin_lo: *mut u32,
    xmin_hi: *mut u32,
) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        seg_rs_call(seg, |eb| {
            crate::r3_f1_bm_ffi::seg::vers_live::sift_rs_cseg_ver_range(seg, xmin_lo, xmin_hi, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_zone(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    out: *mut c_void,
) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        seg_rs_call(seg, |eb| {
            crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_zone(seg, col, u, out.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_live_dead(
    seg: *mut SiftColSegmentC,
    u: u32,
    live: *mut u64,
) -> u32 {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, 0u32, |o, eb| {
            crate::r3_f1_bm_ffi::seg::net_ffi::sift_rs_cseg_live_dead(seg, u, live, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_net_has(seg: *mut SiftColSegmentC, u: u32, ndead: u32) -> bool {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, false, |o, eb| {
            crate::r3_f1_bm_ffi::seg::net_ffi::sift_rs_cseg_net_has(seg, u, ndead, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_net_due(seg: *mut SiftColSegmentC) -> bool {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, false, |o, eb| {
            crate::r3_f1_bm_ffi::seg::net_ffi::sift_rs_cseg_net_due(seg, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_net_build(seg: *mut SiftColSegmentC) -> *mut StringInfoDataC {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, ptr::null_mut(), |o, eb| {
            crate::r3_f1_bm_ffi::seg::net_ffi::sift_rs_cseg_net_build(seg, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_verify_super(seg: *mut SiftColSegmentC) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        seg_rs_call(seg, |eb| {
            crate::r3_f1_bm_ffi::seg::verify_super::sift_rs_cseg_verify_super(seg, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_preagg_bytes(seg: *mut SiftColSegmentC) -> u64 {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, 0u64, |o, eb| {
            crate::r3_f1_bm_ffi::seg::pagg::sift_rs_cseg_preagg_bytes(seg, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_unit_room(
    seg: *mut SiftColSegmentC,
    pv: *mut SegPrivC,
    len: u32,
) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        seg_rs_call(seg, |eb| {
            crate::r3_f1_bm_ffi::seg::unitbuf::sift_rs_cseg_unit_room(seg, pv, len, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_open(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
) -> *mut SiftColSegmentC {
    let mut out = ptr::null_mut();
    // SAFETY: `entry` valid; zero live Drops across `seg_gen_rs_call`.
    let seg_gen = unsafe { (*entry).seg_gen };
    unsafe {
        seg_gen_rs_call(index, seg_gen, |eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_open(
                index, entry, mcxt, &mut out, eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_close(seg: *mut SiftColSegmentC) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        seg_rs_call(seg, |eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_close(seg, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_unit_view(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *mut SiftCUnitViewC,
) -> bool {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, false, |o, eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_unit_view(seg, u, v, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dir_read(index: *mut c_void, scope: bool) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_col_dir_read(
                index,
                0,
                scope,
                ptr::null(),
                &mut out,
                eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dir_read_segs(index: *mut c_void, scope: bool) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_col_dir_read(
                index,
                1,
                scope,
                ptr::null(),
                &mut out,
                eb,
            )
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dir_read_families(
    index: *mut c_void,
    entity: *mut *mut c_void,
    scope: *mut *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_col_dir_read_families(
                index, entity, scope, eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dirty(seg: *mut SiftColSegmentC, u: u32) -> bool {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, false, |o, eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_unit_dirty(seg, u, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_live_rows(seg: *mut SiftColSegmentC) -> u64 {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, 0u64, |o, eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_live_rows(seg, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_decode_unit_leaves(
    seg: *mut SiftColSegmentC,
    u: u32,
    want: *const bool,
    dst: *mut SiftColBatchC,
) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        seg_rs_call(seg, |eb| {
            crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_decode_unit(
                seg,
                u,
                dst,
                want,
                ptr::null(),
                ptr::null_mut(),
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_verify(seg: *mut SiftColSegmentC) -> u64 {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, 0u64, |o, eb| {
            crate::r3_f1_bm_ffi::seg::maint_verify::sift_rs_cseg_verify(seg, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dict_full(gctx: *const c_void, self_p: *mut c_void) {
    let idx = unsafe {
        let seg = *gctx.cast::<*mut crate::r3_f1_bm_ffi::seg::SiftColSegmentC>();
        if seg.is_null() {
            ptr::null_mut()
        } else {
            (*seg).index
        }
    };
    unsafe {
        pg_rs_call(idx, |eb| {
            crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_col_dict_full(gctx, self_p.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dir_read_range(
    index: *mut c_void,
    scope: bool,
    keys: *const c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(index, |eb| {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_col_dir_read(
                index, 2, scope, keys, &mut out, eb,
            )
        });
    }
    out
}
