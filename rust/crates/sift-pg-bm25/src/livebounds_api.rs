use crate::SiftTermInfo;
use crate::bmw128::sift_rs_live2_apply_bounds;
use crate::host::unwrap_or_raise;
use crate::liveness::live2_rs;
use crate::posting_api::{CSiftPostingCursor, sift_post_open, sift_post_open_uncached};
use crate::seg_abi::SIFT_BLKS_PER_SB;
use crate::seg_abi::{CSiftSegment, SIFT_SEG_DIRTY, SIFT_SEGFMT_LIVEROWS};
use sift_pg_base::guard::opt_slice;
#[cfg(feature = "host-pg")]
mod refresh;
#[cfg(feature = "host-pg")]
pub(crate) use refresh::sift_seg_refresh_bounds;
/// C-ABI mirror of `SiftLive2BoundsHdr` in `src/core/f1/page.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLive2BoundsHdr {
    pub magic: u32,
    pub cap: u32,
    pub nentries: u32,
    pub ndead: u32,
    pub checksum: u32,
    pub pad: u32,
}
use crate::dispatch::io::pg_live2_bounds_read;
#[cfg(feature = "host-pg")]
pub(super) use crate::dispatch::io::pg_seg_index_nfields_pg;
pub(super) use crate::dispatch::io::{pg_budget_check_label, pg_live2_dead_fields};
pub(super) use crate::dispatch::io::{seg_corrupt_msg, seg_maint_budget, segcache_get};

pub(crate) use crate::seg_abi::seg_live_of;
#[inline]
pub(crate) unsafe fn seg_post_open<'a>(
    seg: &mut CSiftSegment,
    info: &SiftTermInfo,
    mcxt: Option<&'a sift_abi::HostMemCtx>,
    stream: bool,
) -> &'a mut CSiftPostingCursor<'a> {
    unsafe {
        if stream {
            crate::posting_api::sift_post_open_stream(&mut seg.sr, info, mcxt)
        } else {
            seg_post_open_local(seg, info, mcxt)
        }
    }
}
pub(crate) unsafe fn seg_post_open_local<'a>(
    seg: &mut CSiftSegment,
    info: &SiftTermInfo,
    mcxt: Option<&'a sift_abi::HostMemCtx>,
) -> &'a mut CSiftPostingCursor<'a> {
    unsafe {
        if seg.uncached {
            sift_post_open_uncached(&mut seg.sr, info, mcxt)
        } else {
            &mut *sift_post_open(&mut seg.sr, info, crate::host::context_ptr(mcxt))
        }
    }
}
/* ---- 1. bm25/livebounds.c ---- */
pub(crate) unsafe fn sift_seg_has_live_bounds(seg: &mut CSiftSegment) -> bool {
    unsafe {
        let seg_ref = &*seg;
        if seg_ref.fmt < SIFT_SEGFMT_LIVEROWS || (seg_ref.entry.flags & SIFT_SEG_DIRTY) == 0 {
            return false;
        }
        let mcxt = crate::host::context_ptr(seg_ref.context());
        let owner = core::ptr::from_mut(unwrap_or_raise(live2_rs(seg)));
        let l2 = &mut *owner;
        if !l2.bounds_loaded {
            let l = seg_live_of(&*seg);
            let (bounds, n) = unwrap_or_raise(pg_live2_bounds_read(&l, &l2.h, mcxt));
            (l2.bounds, l2.nbounds) = (bounds.cast(), n);
            l2.bounds_loaded = true;
        }
        l2.nbounds > 0
    }
}
pub(crate) unsafe fn sift_seg_apply_live_bounds(
    seg: &mut CSiftSegment,
    post_off: u64,
    sb: u32,
    bounds: &mut [u8; SIFT_BLKS_PER_SB],
) -> bool {
    unsafe {
        if !sift_seg_has_live_bounds(seg) {
            return false;
        }
        let l2 = &*unwrap_or_raise(live2_rs(&mut *seg));
        sift_rs_live2_apply_bounds(opt_slice(l2.bounds, l2.nbounds as usize), post_off, sb, bounds)
    }
}
