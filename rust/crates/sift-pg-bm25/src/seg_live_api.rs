use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::host::{alloc_cur_pair, unwrap_or_raise};
use crate::liveness::seg_live_rows_rs;
use crate::seg_abi::{CSiftDocChunk, CSiftSegment};
use crate::segment::seg_docs_next_rs;
use crate::{SiftCur, swar_pc64};

use core::ptr;

use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
#[repr(C)]
struct LiveCur {
    c: SiftCur,
    seg: *mut CSiftSegment,
}
unsafe extern "C" fn live_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    sift_pg_base::ffi_catch_keep!(core::ptr::null(), {
        unsafe {
            let lc = &mut *c.cast::<LiveCur>();
            if lc.c.state == 2 {
                return ptr::null();
            }
            if lc.c.state == 1 && lc.c.g.gid >= target {
                return &raw const lc.c.g;
            }
            let seg = lc.seg;
            let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
            let mut sb = target.max((*seg).header().sb_lo);
            while crate::host::unwrap_or_raise(seg_docs_next_rs(&mut *seg, sb, &mut dc)) {
                if let Some(g) = unwrap_or_raise(seg_live_rows_rs(&mut *seg, dc.sb)) {
                    let len = g.pages.iter().map(|&word| swar_pc64(word) as usize).sum::<usize>();
                    lc.c.g = g;
                    let nbytes = len * (g.w as usize);
                    let dst = &mut lc.c.buf.bytes()[..nbytes];
                    lc.c.g.off = dst.write_copy_of_slice(crate::guard::opt_slice(g.off, nbytes)).as_ptr();
                    lc.c.state = 1;
                    return &raw const lc.c.g;
                }
                sb = dc.sb.wrapping_add(1);
            }
            lc.c.state = 2;
            ptr::null()
        }
    })
}
pub(crate) unsafe fn seg_live_cursor_new_rs(
    seg: &mut CSiftSegment,
    cx: Option<&sift_abi::HostMemCtx>,
) -> Result<*mut SiftCur, sift_host::SiftError> {
    unsafe {
        let (lc, buf) = alloc_cur_pair::<LiveCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN)?;
        let lc = &mut *lc;
        lc.c.seek = Some(live_seek);
        lc.c.buf = crate::cursor_ops::CursorScratch::bind(crate::guard::opt_slice_mut(buf.cast(), SIFT_CUR_BUF));
        lc.c.ub1 = 255;
        lc.c.u.op.est = seg.header().ndocs;
        lc.seg = seg;
        Ok(&raw mut lc.c)
    }
}
