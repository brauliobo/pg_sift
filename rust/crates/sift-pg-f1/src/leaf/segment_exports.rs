//! Direct `pg_rs_call` / `seg_rs_call` C-ABI exports replacing C trampolines from
//! `f1_pg_order_write.c`, `f1_pg_scope.c`, and `f1_pg_seg.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_rs_call_out;

use sift_abi::{HostMemCtx, HostRel};

use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::leaf::segment_callbacks::{seg_gen_rs_call, seg_rs_call, seg_rs_call_out};
use crate::seg::{SegPrivC, SiftColSegmentC};
use crate::table::col::api::SiftColSchema;
use crate::table::col::gorder::StringInfoDataC;

// ---- order / seg_write ----

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_colw_begin(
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
        pg_result(ptr::null_mut(), || {
            crate::seg_write::begin::sift_rs_colw_begin(
                wt,
                seg_gen,
                schema,
                pol.cast(),
                format,
                parent,
                budget,
                &mut out,
            )
        });
    }
    out.cast()
}

// ---- scope ----

// ---- seg ----

pub unsafe fn sift_cseg_ver_range(seg: *mut SiftColSegmentC, xmin_lo: *mut u32, xmin_hi: *mut u32) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        crate::leaf::segment_callbacks::seg_result(seg, || {
            crate::seg::vers_live::sift_rs_cseg_ver_range(seg, xmin_lo, xmin_hi)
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
            sift_pg_base::guard::run_ffi(eb, || {
                crate::seg::zone_prune::sift_rs_cseg_zone(seg, col, u, out.cast())
            })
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
        crate::leaf::segment_callbacks::seg_result_out(seg, 0u32, |o| {
            crate::seg::net_exports::sift_rs_cseg_live_dead(seg, u, live, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_net_has(seg: *mut SiftColSegmentC, u: u32, ndead: u32) -> bool {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, false, |o| {
            crate::seg::net_exports::sift_rs_cseg_net_has(seg, u, ndead, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_net_due(seg: *mut SiftColSegmentC) -> bool {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, false, |o| {
            crate::seg::net_exports::sift_rs_cseg_net_due(seg, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_net_build(seg: *mut SiftColSegmentC) -> *mut StringInfoDataC {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, ptr::null_mut(), |o| {
            crate::seg::net_exports::sift_rs_cseg_net_build(seg, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_verify_super(seg: *mut SiftColSegmentC) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        crate::leaf::segment_callbacks::seg_result(seg, || {
            crate::seg::verify_super::sift_rs_cseg_verify_super(seg)
        });
    }
}

pub unsafe fn sift_cseg_preagg_bytes(seg: *mut SiftColSegmentC) -> u64 {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, 0u64, |o| {
            crate::seg::pagg::sift_rs_cseg_preagg_bytes(seg, o)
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
        crate::leaf::segment_callbacks::seg_result(seg, || {
            crate::seg::unitbuf::sift_rs_cseg_unit_room(seg, pv, len)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_open(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
) -> *mut SiftColSegmentC {
    let mut out = ptr::null_mut();
    // SAFETY: `entry` valid; zero live Drops across `seg_gen_rs_call`.
    let seg_gen = unsafe { (*entry).seg_gen };
    unsafe {
        seg_gen_rs_call(index, seg_gen, |eb| {
            crate::seg::seg_core_exports::sift_rs_cseg_open(index, entry, mcxt, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_close(seg: *mut SiftColSegmentC) {
    // SAFETY: zero live Drops across `seg_rs_call`.
    unsafe {
        seg_rs_call(seg, |eb| {
            crate::seg::seg_core_exports::sift_rs_cseg_close(seg, eb)
        });
    }
}

unsafe fn col_dir_read_mode(index: *mut HostRel, mode: c_int, scope: bool) -> *mut c_void {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            crate::seg::seg_core_exports::sift_rs_col_dir_read(
                index,
                mode,
                scope,
                ptr::null(),
                out,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dir_read(index: *mut HostRel, scope: bool) -> *mut c_void {
    unsafe { col_dir_read_mode(index, 0, scope) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dir_read_segs(index: *mut HostRel, scope: bool) -> *mut c_void {
    unsafe { col_dir_read_mode(index, 1, scope) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dir_read_families(
    index: *mut HostRel,
    entity: *mut *mut c_void,
    scope: *mut *mut c_void,
) {
    // SAFETY: zero live Drops across `pg_rs_call`.
    unsafe {
        pg_result(index, || {
            crate::seg::seg_core_exports::sift_rs_col_dir_read_families(index, entity, scope)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dirty(seg: *mut SiftColSegmentC, u: u32) -> bool {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, false, |o, eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                crate::seg::seg_core_exports::sift_rs_unit_dirty(seg, u, o)
            })
        })
    }
}

pub unsafe fn sift_cseg_live_rows(seg: *mut SiftColSegmentC) -> u64 {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        seg_rs_call_out(seg, 0u64, |o, eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                crate::seg::seg_core_exports::sift_rs_cseg_live_rows(seg, o)
            })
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
        crate::leaf::segment_callbacks::seg_result(seg, || {
            crate::seg::maint_exports::sift_rs_cseg_decode_unit(
                seg,
                u,
                dst,
                want,
                ptr::null(),
                ptr::null_mut(),
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_verify(seg: *mut SiftColSegmentC) -> u64 {
    // SAFETY: zero live Drops across `seg_rs_call_out`.
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, 0u64, |o| {
            crate::seg::maint_verify::sift_rs_cseg_verify(seg, o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dict_full(gctx: *const c_void, self_p: *mut c_void) {
    let idx = unsafe {
        let seg = *gctx.cast::<*mut crate::seg::SiftColSegmentC>();
        if seg.is_null() {
            ptr::null_mut()
        } else {
            (*seg).index
        }
    };
    unsafe {
        pg_result(idx, || {
            crate::seg::dict_exports::sift_rs_col_dict_full(gctx, self_p.cast())
        });
    }
}
