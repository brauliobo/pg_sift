use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::leaf::segment_callbacks::{seg_gen_rs_call, seg_result};
use crate::seg::SiftColSegmentC;
use crate::seg::segment::Segment;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftCZone, SiftColDict, SiftDirSnapshot};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::{pg_result, pg_rs_call_out};
pub(crate) unsafe fn sift_cseg_ver_range(seg: Segment<'_>, xmin_lo: &mut u32, xmin_hi: &mut u32) {
    unsafe {
        (*xmin_lo, *xmin_hi) = seg_result(seg, crate::seg::vers_live::version_range);
    }
}
pub unsafe extern "C" fn sift_cseg_zone(seg: *mut SiftColSegmentC, col: c_int, u: u32, out: *mut SiftCZone) {
    unsafe {
        *out.cast::<crate::core::SiftCZoneC>() =
            seg_result(Segment::from_raw(seg), |s| crate::seg::zone_prune::leaf_zone(s, col, u));
    }
}
pub unsafe extern "C" fn sift_cseg_net_due(seg: *mut SiftColSegmentC) -> bool {
    unsafe { seg_result(Segment::from_raw(seg), crate::seg::net_exports::net_due) }
}
pub unsafe extern "C" fn sift_cseg_net_build(seg: *mut SiftColSegmentC) -> *mut StringInfoDataC {
    unsafe { seg_result(Segment::from_raw(seg), crate::seg::net_exports::net_build) }
}
pub unsafe extern "C" fn sift_cseg_verify_super(seg: *mut SiftColSegmentC) {
    unsafe { seg_result(Segment::from_raw(seg), crate::seg::verify_super::verify_super) }
}
pub(crate) unsafe fn sift_cseg_preagg_bytes(seg: Segment<'_>) -> u64 {
    unsafe { seg_result(seg, crate::seg::pagg::pagg_bytes).rest }
}
pub unsafe extern "C" fn sift_cseg_open(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
) -> *mut SiftColSegmentC {
    let mut out = ptr::null_mut();
    let seg_gen = unsafe { (*entry).seg_gen };
    unsafe {
        seg_gen_rs_call(index.as_ref(), seg_gen, |eb| {
            crate::seg::core_exports::sift_rs_cseg_open(index, entry, mcxt, &mut out, eb)
        });
    }
    out
}
pub unsafe extern "C" fn sift_cseg_close(seg: *mut SiftColSegmentC) {
    unsafe {
        seg_gen_rs_call((*seg).index.as_ref(), (*seg).entry.seg_gen, |eb| {
            crate::seg::core_exports::sift_rs_cseg_close(seg, eb)
        });
    }
}
unsafe fn col_dir_read_mode(index: &HostRel, mode: c_int, scope: bool) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index.as_ptr(), ptr::null_mut(), |out, eb| {
            crate::seg::core_exports::sift_rs_col_dir_read(&*index.as_ptr(), mode, scope, ptr::null(), out, eb)
        })
    }
}
pub unsafe fn sift_col_dir_read(index: &HostRel, scope: bool) -> *mut SiftDirSnapshot {
    unsafe { col_dir_read_mode(index, 0, scope).cast() }
}
pub unsafe fn sift_col_dir_read_segs(index: &HostRel, scope: bool) -> *mut SiftDirSnapshot {
    unsafe { col_dir_read_mode(index, 1, scope).cast() }
}
pub unsafe fn sift_col_dir_read_families(
    index: &HostRel,
    entity: *mut *mut SiftDirSnapshot,
    scope: *mut *mut SiftDirSnapshot,
) {
    unsafe {
        pg_result(index.as_ptr(), || {
            crate::seg::core_exports::sift_rs_col_dir_read_families(&*index.as_ptr(), entity.cast(), scope.cast())
        });
    }
}
pub unsafe extern "C" fn sift_cseg_dirty(seg: *mut SiftColSegmentC, u: u32) -> bool {
    unsafe { seg_result(Segment::from_raw(seg), |s| crate::seg::core::unit_dirty(s, u)) }
}
pub(crate) unsafe fn sift_cseg_live_rows(seg: Segment<'_>) -> u64 {
    unsafe { seg_result(seg, crate::seg::core_exports::live_rows) }
}
pub unsafe extern "C" fn sift_cseg_decode_unit_leaves(
    seg: *mut SiftColSegmentC,
    u: u32,
    want: *const bool,
    dst: *mut SiftColBatchC,
) {
    unsafe {
        seg_result(Segment::from_raw(seg), |s| {
            let want = (!want.is_null()).then(|| sift_pg_base::guard::opt_slice(want, s.columns().len()));
            crate::seg::maint::decode_unit(s, u, dst, want, (ptr::null(), ptr::null_mut()))
        });
    }
}
pub unsafe extern "C" fn sift_cseg_verify(seg: *mut SiftColSegmentC) -> u64 {
    unsafe { seg_result(Segment::from_raw(seg), crate::seg::maint_verify::verify_segment) }
}
pub unsafe extern "C" fn sift_col_dict_full(gctx: *const c_void, self_p: *mut SiftColDict) {
    let idx = unsafe { (*gctx.cast::<crate::seg::DictLookC<'_>>()).seg.index };
    unsafe {
        pg_result(idx, || crate::seg::dict_exports::sift_rs_col_dict_full(gctx.cast(), self_p.cast()));
    }
}
