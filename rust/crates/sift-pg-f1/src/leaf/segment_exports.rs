use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::leaf::segment_callbacks::{seg_gen_rs_call, seg_result_out, seg_rs_call};
use crate::seg::SiftColSegmentC;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftCZone, SiftColDict, SiftDirSnapshot};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::{pg_result, pg_rs_call_out};
pub unsafe fn sift_cseg_ver_range(seg: *mut SiftColSegmentC, xmin_lo: *mut u32, xmin_hi: *mut u32) {
    unsafe {
        crate::leaf::segment_callbacks::seg_result(seg, || {
            let (lo, hi) = crate::seg::vers_live::version_range(crate::seg::segment::Segment::from_raw(seg))?;
            *xmin_lo = lo;
            *xmin_hi = hi;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_cseg_zone(seg: *mut SiftColSegmentC, col: c_int, u: u32, out: *mut SiftCZone) {
    unsafe {
        crate::leaf::segment_callbacks::seg_result(seg, || {
            *out.cast::<crate::core::SiftCZoneC>() =
                crate::seg::zone_prune::leaf_zone(crate::seg::segment::Segment::from_raw(seg), col, u)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_cseg_live_dead(seg: *mut SiftColSegmentC, u: u32, live: *mut u64) -> u32 {
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, 0u32, |o| {
            let s = crate::seg::segment::Segment::from_raw(seg);
            let nw = crate::seg::net::col_nwords(s.units()[u as usize].nrows);
            *o = crate::seg::net::live_dead(s, u, sift_pg_base::guard::opt_slice_mut(live, nw))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cseg_net_has(seg: *mut SiftColSegmentC, u: u32, ndead: u32) -> bool {
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, false, |o| {
            *o = crate::seg::net::net_has(crate::seg::segment::Segment::from_raw(seg), u, ndead)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cseg_net_due(seg: *mut SiftColSegmentC) -> bool {
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, false, |o| {
            *o = crate::seg::net_exports::net_due(crate::seg::segment::Segment::from_raw(seg))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cseg_net_build(seg: *mut SiftColSegmentC) -> *mut StringInfoDataC {
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, ptr::null_mut(), |o| {
            *o = crate::seg::net_exports::net_build(crate::seg::segment::Segment::from_raw(seg))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cseg_verify_super(seg: *mut SiftColSegmentC) {
    unsafe {
        crate::leaf::segment_callbacks::seg_result(seg, || {
            crate::seg::verify_super::verify_super(crate::seg::segment::Segment::from_raw(seg))
        });
    }
}
pub unsafe fn sift_cseg_preagg_bytes(seg: *mut SiftColSegmentC) -> u64 {
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, 0u64, |o| {
            *o = crate::seg::pagg::pagg_bytes(crate::seg::segment::Segment::from_raw(seg))?.rest;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cseg_open(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
) -> *mut SiftColSegmentC {
    let mut out = ptr::null_mut();
    let seg_gen = unsafe { (*entry).seg_gen };
    unsafe {
        seg_gen_rs_call(index, seg_gen, |eb| {
            crate::seg::core_exports::sift_rs_cseg_open(index, entry, mcxt, &mut out, eb)
        });
    }
    out
}
pub unsafe extern "C" fn sift_cseg_close(seg: *mut SiftColSegmentC) {
    unsafe {
        seg_rs_call(seg, |eb| crate::seg::core_exports::sift_rs_cseg_close(seg, eb));
    }
}
unsafe fn col_dir_read_mode(index: *mut HostRel, mode: c_int, scope: bool) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            crate::seg::core_exports::sift_rs_col_dir_read(index, mode, scope, ptr::null(), out, eb)
        })
    }
}
pub unsafe fn sift_col_dir_read(index: *mut HostRel, scope: bool) -> *mut SiftDirSnapshot {
    unsafe { col_dir_read_mode(index, 0, scope).cast() }
}
pub unsafe fn sift_col_dir_read_segs(index: *mut HostRel, scope: bool) -> *mut SiftDirSnapshot {
    unsafe { col_dir_read_mode(index, 1, scope).cast() }
}
pub unsafe fn sift_col_dir_read_families(
    index: *mut HostRel,
    entity: *mut *mut SiftDirSnapshot,
    scope: *mut *mut SiftDirSnapshot,
) {
    unsafe {
        pg_result(index, || {
            crate::seg::core_exports::sift_rs_col_dir_read_families(index, entity.cast(), scope.cast())
        });
    }
}
pub unsafe extern "C" fn sift_cseg_dirty(seg: *mut SiftColSegmentC, u: u32) -> bool {
    unsafe {
        seg_result_out(seg, false, |o| {
            *o = crate::seg::core::unit_dirty(crate::seg::segment::Segment::from_raw(seg), u)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_cseg_live_rows(seg: *mut SiftColSegmentC) -> u64 {
    unsafe {
        seg_result_out(seg, 0u64, |o| {
            *o = crate::seg::core_exports::live_rows(crate::seg::segment::Segment::from_raw(seg))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cseg_decode_unit_leaves(
    seg: *mut SiftColSegmentC,
    u: u32,
    want: *const bool,
    dst: *mut SiftColBatchC,
) {
    unsafe {
        crate::leaf::segment_callbacks::seg_result(seg, || {
            let s = crate::seg::segment::Segment::from_raw(seg);
            let want = (!want.is_null()).then(|| sift_pg_base::guard::opt_slice(want, s.columns().len()));
            crate::seg::maint::decode_unit(s, u, dst, want, (ptr::null(), ptr::null_mut()))
        });
    }
}
pub unsafe extern "C" fn sift_cseg_verify(seg: *mut SiftColSegmentC) -> u64 {
    unsafe {
        crate::leaf::segment_callbacks::seg_result_out(seg, 0u64, |o| {
            *o = crate::seg::maint_verify::verify_segment(crate::seg::segment::Segment::from_raw(seg))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_dict_full(gctx: *const c_void, self_p: *mut SiftColDict) {
    let idx = unsafe {
        let seg = *gctx.cast::<*mut crate::seg::SiftColSegmentC>();
        if seg.is_null() { ptr::null_mut() } else { (*seg).index }
    };
    unsafe {
        pg_result(idx, || crate::seg::dict_exports::sift_rs_col_dict_full(gctx.cast(), self_p.cast()));
    }
}
