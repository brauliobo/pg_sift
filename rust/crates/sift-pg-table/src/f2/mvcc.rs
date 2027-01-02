use crate::host::{sift_cache_scan_bytes, sift_pdel_idx_free};
use crate::types::{CSiftF2GranuleBuf, CSiftPendDelIndex, CSiftTblVis};
use core::cell::Cell;
use sift_abi::HostRel;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_table_am::gcache::PagePdelLru;
sift_pg_base::pg_backend_local! {
    static PD_EPOCHS: Cell<u64> = const { Cell::new(0) };
}
#[derive(Debug, Default)]
pub struct SiftTblPagePdelRs {
    cache: PagePdelLru<*mut CSiftPendDelIndex>,
}
use crate::leaf::mvcc::{pending_index_head_res, vis_begin_init, vis_deletes_try, vis_inserts_try};
pub fn sift_rs_tbl_f2_vis_begin(
    v: &mut crate::types::CSiftTblVis,
    rel: &HostRel,
    snap: &sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    let next_epoch = PD_EPOCHS.with(|c| {
        let e = c.get().wrapping_add(1);
        c.set(e);
        e
    });
    vis_begin_init(v, rel, snap, next_epoch)
}
pub unsafe fn sift_rs_tbl_f2_vis_granule(
    v: &mut CSiftTblVis,
    gb: &CSiftF2GranuleBuf,
    pdel: Option<&CSiftPendDelIndex>,
    sel: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<u16, sift_host::SiftError> {
    unsafe {
        if vis_inserts_try(v, gb, sel)? == 0 {
            return Ok(0);
        }
        vis_deletes_try(v, gb, pdel, sel)
    }
}
impl SiftTblPagePdelRs {
    pub(crate) fn get(
        &mut self,
        part_id: u64,
        pd_head: u32,
        vis: &CSiftTblVis,
        cx: &sift_abi::HostMemCtx,
    ) -> Result<Option<&CSiftPendDelIndex>, sift_host::SiftError> {
        let key = (part_id, pd_head);
        if let Some(index) = self.cache.touch_get(key) {
            return Ok(unsafe { index.as_ref() });
        }
        let index = {
            let _cx = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
            unsafe { pending_index_head_res(&*vis.rel, part_id, pd_head, &*vis.snap)? }
                .map_or(core::ptr::null_mut(), |p| p.as_ptr())
        };
        let entry = unsafe { index.as_ref() };
        let bytes =
            64 + entry.map_or(0, |ix| size_of::<CSiftPendDelIndex>() + (ix.mask as usize + 1) * size_of::<u64>());
        for old in self.cache.insert_within_budget(key, index, bytes, sift_cache_scan_bytes()) {
            unsafe { sift_pdel_idx_free(old.cast()) };
        }
        Ok(entry)
    }
}
