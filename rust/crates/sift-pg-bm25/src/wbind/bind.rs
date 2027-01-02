use crate::eval_abi::{CSharedBind, CSharedHit, CSiftPlan, CWbufHit, CWbufTermEnt};
use crate::host::alloc_typed;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
#[inline]
pub(super) fn bind_stats(p: &mut CSiftPlan, wbuf_ndocs: u64, wbuf_sum_dl: u64) {
    let sum = (p.seg_sum_dl + wbuf_sum_dl) as f64;
    p.stats.ndocs = (p.seg_ndocs + wbuf_ndocs) as f64;
    p.stats.avgdl = if p.stats.ndocs > 0.0 { sum / p.stats.ndocs } else { 0.0 };
}
/// A host without write buffers has only the totals of its segments.
#[cfg(not(feature = "host-pg"))]
pub(crate) fn bind_wbuf_rs(p: &mut CSiftPlan) -> Result<(), SiftError> {
    (p.wbuf_ndocs, p.wbuf_sum_dl) = (0, 0);
    bind_stats(p, 0, 0);
    Ok(())
}
pub(crate) fn import_wbuf_rs(p: &mut CSiftPlan, h: &CSharedBind) -> Result<(), SiftError> {
    if h.nleaves != p.nleaves {
        return Err(SiftError::invariant("sift: parallel participants bound different queries"));
    }
    let mut at = unsafe { (h as *const CSharedBind).add(1).cast::<u8>().add(h.dir_len) };
    p.wbuf_ndocs = h.wbuf_ndocs;
    p.wbuf_sum_dl = h.wbuf_sum_dl;
    p.wbuf_fdocs = h.wbuf_fdocs;
    p.wbuf_fsum = h.wbuf_fsum;
    p.nmhit = h.nmhit;
    let mcxt = unsafe { p.mcxt.as_ref() };
    p.mhit = alloc_typed::<CWbufHit>(mcxt, h.nmhit.max(1) as usize, false, true)?.as_mut_ptr().cast::<CWbufHit>();
    for slot in unsafe { opt_slice_mut(p.mhit, h.nmhit.max(0) as usize) } {
        let sh = unsafe {
            let v = ptr::read_unaligned(at.cast::<CSharedHit>());
            at = at.add(size_of::<CSharedHit>());
            v
        };
        *slot = CWbufHit { key: sh.key, score: sh.score, needs_heap: sh.needs_heap, tfs: ptr::null_mut() };
        p.wbuf_heap |= sh.needs_heap;
    }
    for lf in unsafe { opt_slice_mut(p.leaves, p.nleaves.max(0) as usize) } {
        let n = unsafe {
            let v = ptr::read_unaligned(at.cast::<i32>());
            at = at.add(size_of::<i32>());
            v
        };
        for _ in 0..n {
            let ent = unsafe {
                let v = ptr::read_unaligned(at.cast::<CWbufTermEnt>());
                at = at.add(size_of::<CWbufTermEnt>());
                v
            };
            lf.wbuf_term(mcxt, ent.term)?.df = ent.df;
        }
    }
    bind_stats(p, h.wbuf_ndocs, h.wbuf_sum_dl);
    Ok(())
}
