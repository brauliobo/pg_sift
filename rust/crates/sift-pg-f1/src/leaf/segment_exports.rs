use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::leaf::segment_callbacks::{seg_gen_rs_call, seg_result};
use crate::seg::SiftColSegmentC;
use crate::seg::segment::Segment;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftCZone, SiftColDict};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::pg_result;
pub(crate) fn sift_cseg_ver_range(seg: Segment<'_>, xmin_lo: &mut u32, xmin_hi: &mut u32) {
    {
        (*xmin_lo, *xmin_hi) = seg_result(seg, crate::seg::vers_live::version_range);
    }
}
pub extern "C" fn sift_cseg_zone(seg: Option<&SiftColSegmentC>, col: c_int, u: u32, out: Option<&mut SiftCZone>) {
    let (Some(seg), Some(out)) = (seg, out) else { return };
    unsafe {
        *ptr::from_mut(out).cast::<crate::core::SiftCZoneC>() =
            seg_result(Segment::from_ref(seg), |s| crate::seg::zone_prune::leaf_zone(s, col, u));
    }
}
pub extern "C" fn sift_cseg_net_due(seg: Option<&SiftColSegmentC>) -> bool {
    seg.is_some_and(|seg| unsafe { seg_result(Segment::from_ref(seg), crate::seg::net_exports::net_due) })
}
pub extern "C" fn sift_cseg_net_build(seg: Option<&SiftColSegmentC>) -> *mut StringInfoDataC {
    let Some(seg) = seg else { return ptr::null_mut() };
    unsafe {
        seg_result(Segment::from_ref(seg), crate::seg::net_exports::net_build).map_or(ptr::null_mut(), ptr::from_mut)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_verify_super(seg: Option<&SiftColSegmentC>) {
    if let Some(seg) = seg {
        unsafe { seg_result(Segment::from_ref(seg), crate::seg::verify_super::verify_super) }
    }
}
pub(crate) fn sift_cseg_preagg_bytes(seg: Segment<'_>) -> u64 {
    seg_result(seg, crate::seg::pagg::pagg_bytes).rest
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_open(
    index: Option<&HostRel>,
    entry: Option<&SiftSegEntry>,
    mcxt: Option<&HostMemCtx>,
) -> *mut SiftColSegmentC {
    let (Some(index), Some(entry), Some(mcxt)) = (index, entry, mcxt) else { return ptr::null_mut() };
    let mut out = ptr::null_mut();
    let seg_gen = entry.seg_gen;
    unsafe {
        seg_gen_rs_call(Some(index), seg_gen, |eb| {
            crate::guard::run_ffi(eb, || {
                out = core::ptr::from_ref(crate::seg::core::cseg_open_impl(index, entry, mcxt)?.record()).cast_mut();
                Ok(())
            })
        });
    }
    out
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_close(seg: Option<&SiftColSegmentC>) {
    if let Some(seg) = seg {
        unsafe { seg_result(Segment::from_ref(seg), crate::seg::core::cseg_close_impl) }
    }
}
pub extern "C" fn sift_cseg_dirty(seg: Option<&SiftColSegmentC>, u: u32) -> bool {
    seg.is_some_and(|seg| unsafe { seg_result(Segment::from_ref(seg), |s| crate::seg::core::unit_dirty(s, u)) })
}
pub(crate) fn sift_cseg_live_rows(seg: Segment<'_>) -> u64 {
    seg_result(seg, crate::seg::core_exports::live_rows)
}
pub unsafe extern "C" fn sift_cseg_decode_unit_leaves(
    seg: Option<&SiftColSegmentC>,
    u: u32,
    want: *const bool,
    dst: Option<&mut SiftColBatchC>,
) {
    let (Some(seg), Some(dst)) = (seg, dst) else { return };
    unsafe {
        seg_result(Segment::from_ref(seg), |s| {
            let want = (!want.is_null()).then(|| sift_pg_base::guard::opt_slice(want, s.columns().len()));
            crate::seg::maint::decode_unit(s, u, dst, want, None)
        });
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_verify(seg: Option<&SiftColSegmentC>) -> u64 {
    seg.map_or(0, |seg| unsafe { seg_result(Segment::from_ref(seg), crate::seg::maint_verify::verify_segment) })
}
pub unsafe extern "C" fn sift_col_dict_full(gctx: *const c_void, self_p: *mut SiftColDict) {
    if gctx.is_null() || self_p.is_null() {
        return;
    }
    let idx = unsafe { (*gctx.cast::<crate::seg::DictLookC<'_>>()).seg.index };
    unsafe {
        pg_result(idx, || crate::seg::dict_exports::dict_full(&*gctx.cast(), &mut *self_p.cast()));
    }
}
