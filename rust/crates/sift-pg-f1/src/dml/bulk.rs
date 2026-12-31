//! Copies rows of a table into new segments, in the order they come in.
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::core::batch::SiftColRowC;
use crate::dml::c_prims::{dir_off, mcxt_create_default, mcxt_create_small, rd_at, rel_off};
use crate::dml::core::{load_wbuf_rs, read_wbuf_page_copy_rs, rec_version, refresh_rs, st_wbufs, wbuf_page_rs};
use crate::dml::heap_tuple::TupleRef;
use crate::dml::leaf::{
    BLCKSZ, CSiftTblLayout, CSiftTblSeg, SIFT_COL_FORMAT_KINDS, SIFT_DIR_POLICY_MAX, SIFT_SB_PAGES, tid_key,
};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::seal::{RowShredder, RowSource, SealSpec, Sealer};
use crate::dml::seg_layout::{layout_of_rs, schema_of_rs};
use crate::dml::seg_maint::dir_segs;
use crate::dml::segment::OpenSegment;
use crate::dml::stor_direct::{cbatch_reset, cbatch_row, cseg_decode_unit, cseg_kinds_exact};
use crate::host::sift_mem_budget_bytes;
use crate::store::dir_edit::update_dir;
use crate::store::pages::f1_pages;
use crate::store::types::CSiftSegEntry;
use crate::table::f2::leaf_fast::check_interrupts;
use crate::table::f2::pg as host;
use core::ptr;
use sift_abi::bytes::PageBytes;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::pages::PgPages;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_col::host::types::{SiftColBatchC, SiftColSchema};
use sift_table_f1::gcache_engine::F1BulkPlan;
use sift_table_f1::promote_gscan_engine::plan_bulk_copy_segments;
use sift_table_f1::wbuf::page_recs;
/// Writes the rows of a new table.
pub(crate) struct BulkWriter {
    out: Sealer,
    rel: *mut HostRel,
    st: *mut HostTableState,
    plan: F1BulkPlan,
    segs: Vec<CSiftSegEntry>,
}
impl BulkWriter {
    /// # Safety
    /// `rel` stays open, with `st` as its state, as long as this value.
    pub(crate) unsafe fn begin(rel: *mut HostRel, st: *mut HostTableState) -> Result<Self, SiftError> {
        refresh_rs(rel, st)?;
        let spec = SealSpec { vers: false, expect: 0, budget: sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2) };
        // SAFETY: the caller keeps the promises.
        let (next_vblock, mut out) = unsafe {
            (rd_at(rd_at::<*const u8>(st, rel_off::DIR), dir_off::META_NEXT_VB), Sealer::new(rel, st, spec)?)
        };
        let plan = F1BulkPlan::new(next_vblock);
        out.begin_superblock(plan.cur_sb)?;
        Ok(Self { out, rel, st, plan, segs: Vec::new() })
    }
    /// The address of the next row.
    fn next_tid(&mut self) -> Result<CItemPointerData, SiftError> {
        let (vblock, off, sb, switched) = self.plan.next_row();
        if switched {
            self.out.flush()?;
            if self.segs.len() < SIFT_DIR_POLICY_MAX as usize - 8 && self.out.is_full() {
                self.segs.extend(self.out.finish()?);
            }
            self.out.begin_superblock(sb)?;
        }
        Ok(CItemPointerData::new(vblock, off))
    }
    pub(crate) fn add_tuple(&mut self, tuple: TupleRef<'_>) -> Result<(), SiftError> {
        self.add(RowSource::Tuple(tuple))
    }
    fn add(&mut self, source: RowSource<'_>) -> Result<(), SiftError> {
        let tid = self.next_tid()?;
        self.out.add(tid, source, None)
    }
    /// Copies the rows of `old` that `keep` keeps, without making tuples of the stored columns; false when the
    /// columns of the tables differ.
    ///
    /// # Safety
    /// `old` is open, with `ost` as its state.
    pub(crate) unsafe fn copy_from(
        &mut self,
        old: *mut HostRel,
        ost: *mut HostTableState,
        mut keep: impl FnMut(&CSiftTblRowVer) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        refresh_rs(old, ost)?;
        // SAFETY: the caller keeps `old` open, and nothing refreshes its directory during the copy.
        let (segs, wbufs, pages) = unsafe { (dir_segs(ost).to_vec(), st_wbufs(ost).to_vec(), f1_pages(old)) };
        // SAFETY: as above.
        if !unsafe { self.same_columns(old, ost, &segs) }? {
            return Ok(false);
        }
        for seg in plan_bulk_copy_segments(&segs) {
            // SAFETY: as above.
            unsafe { self.copy_segment(old, seg, &mut keep) }?;
        }
        for mut wbuf in wbufs {
            self.copy_wbuf(&pages, &mut wbuf, &mut keep)?;
        }
        Ok(true)
    }
    /// The segments of `old` store the columns the way the new table does.
    unsafe fn same_columns(
        &self,
        old: *mut HostRel,
        ost: *mut HostTableState,
        segs: &[CSiftSegEntry],
    ) -> Result<bool, SiftError> {
        // SAFETY: the states of both tables keep their layouts and schemas; the caller keeps `old` open.
        unsafe {
            let dir = rd_at(ost, rel_off::DIR);
            let target = &*(*self.out.layout()).schema.cast::<SiftColSchema>();
            for (i, seg) in segs.iter().enumerate().filter(|(_, seg)| seg.kind == sift_abi::format::SIFT_SEG_IMMUTABLE)
            {
                if (*schema_of_rs(old, ost, dir, i)?.cast::<SiftColSchema>()).hash != target.hash {
                    return Ok(false);
                }
                if target.kinds && u32::from(seg.format) < SIFT_COL_FORMAT_KINDS as u32 {
                    let _cx = self.out.enter();
                    if cseg_kinds_exact(OpenSegment::open(old, seg, ptr::null_mut())?.as_ptr())? == 0 {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
    unsafe fn copy_segment(
        &mut self,
        old: *mut HostRel,
        seg: &CSiftSegEntry,
        keep: &mut impl FnMut(&CSiftTblRowVer) -> Result<bool, SiftError>,
    ) -> Result<(), SiftError> {
        let cx = mcxt_create_default(ptr::null_mut())?;
        // SAFETY: the context is new and outlives the segment and the batch; the caller keeps `old` open.
        let (_own, _cx, seg) =
            unsafe { (PgMemCtx::from_owned(cx), PgMcxtGuard::switch(cx), OpenSegment::open(old, seg, cx)?) };
        let batch: *mut SiftColBatchC = host::batch_create(cx, seg.get().schema.cast_mut().cast())?.cast();
        for unit in 0..seg.get().nsb {
            cseg_decode_unit(seg.as_ptr(), batch.cast(), u64::from(unit))?;
            // SAFETY: the batch holds the keys, and the versions if there are any, of its rows.
            let (keys, xmin, cmin) = unsafe {
                let b = &*batch;
                let (rows, versions) = (b.nrows as usize, if b.hasver { b.nrows as usize } else { 0 });
                (opt_slice(b.keys, rows), opt_slice(b.xmin, versions), opt_slice(b.cmin, versions))
            };
            for (r, &key) in keys.iter().enumerate() {
                let at = |versions: &[u32]| versions.get(r).copied().unwrap_or(0);
                if !keep(&CSiftTblRowVer { key, xmin: at(xmin), cmin: at(cmin), ..CSiftTblRowVer::default() })? {
                    continue;
                }
                let tid = self.next_tid()?;
                let mut row = SiftColRowC::default();
                cbatch_row(batch, &mut row, r as u64)?;
                row.tid = tid;
                self.out.add_row(&mut row)?;
            }
            check_interrupts()?;
        }
        Ok(())
    }
    fn copy_wbuf(
        &mut self,
        pages: &PgPages<'_>,
        wbuf: &mut CSiftTblSeg,
        keep: &mut impl FnMut(&CSiftTblRowVer) -> Result<bool, SiftError>,
    ) -> Result<(), SiftError> {
        load_wbuf_rs(pages, wbuf)?;
        let mut copy = [0u8; BLCKSZ];
        for p in 0..wbuf.npages {
            if !seg_page_rs(pages, wbuf, p, &mut copy)? {
                continue;
            }
            for rec in page_recs(&copy, wbuf.gen_id) {
                let rec = rec?;
                let tid = CItemPointerData::new((wbuf.vbase + u64::from(p)) as u32, rec.off);
                if keep(&rec_version(tid, &rec.head))? {
                    self.add(RowSource::Stored { pages, rec, generation: wbuf.gen_id, key: tid_key(tid) })?;
                }
            }
            check_interrupts()?;
        }
        Ok(())
    }
    /// Writes the last segment and adds all of them to the directory.
    pub(crate) fn finish(mut self) -> Result<(), SiftError> {
        self.segs.extend(self.out.finish()?);
        if !self.segs.is_empty() {
            let next_vblock = self.plan.final_next_vblock();
            update_dir(self.rel, self.segs.len(), |dir| {
                dir.publish(&self.segs);
                dir.meta.sum_dl = dir.meta.sum_dl.max(next_vblock);
            })?;
        }
        refresh_rs(self.rel, self.st)
    }
}
/// Copies data page `idx`; false when it holds the overflow of a row.
pub(crate) fn seg_page_rs(
    pages: &PgPages<'_>,
    seg: &mut CSiftTblSeg,
    idx: u32,
    copy: &mut PageBytes,
) -> Result<bool, SiftError> {
    let blk = wbuf_page_rs(pages, seg, idx)?;
    read_wbuf_page_copy_rs(pages, blk, seg.gen_id, copy)
}
/// Shows the live rows of a data page to `on_row`, as rows of a column batch.
pub(crate) fn scan_wbuf_page_rows(
    rows: &mut RowShredder,
    pages: &PgPages<'_>,
    page: &PageBytes,
    generation: u64,
    vblock: u32,
    mut on_row: impl FnMut(&mut SiftColRowC) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    for rec in page_recs(page, generation) {
        let rec = rec?;
        if !rec.is_dead() {
            let tid = CItemPointerData::new(vblock, rec.off);
            rows.with_row(tid, RowSource::Stored { pages, rec, generation, key: tid_key(tid) }, &mut on_row)?;
        }
    }
    Ok(())
}
/// The live rows that `wbufs` hold of superblock `sb`, in a batch in `cx`.
///
/// # Safety
/// `rel` is open, with `st` as its state, and `cx` lives.
pub(crate) unsafe fn wbuf_batch(
    rel: *mut HostRel,
    st: *mut HostTableState,
    wbufs: &mut [CSiftTblSeg],
    sb: u32,
    cx: *mut HostMemCtx,
) -> Result<*mut SiftColBatchC, SiftError> {
    let layout: *const CSiftTblLayout = layout_of_rs(rel, st)?;
    let row_cx = mcxt_create_small(ptr::null_mut(), c"sift_table batch")?;
    // SAFETY: the caller keeps `rel` open with its layout, and the row context is new.
    let (_own, pages, mut rows, schema) = unsafe {
        let own = PgMemCtx::from_owned(row_cx);
        (own, f1_pages(rel), RowShredder::new(rel, layout, row_cx)?, (*layout).schema)
    };
    let batch: *mut SiftColBatchC = host::batch_create(cx, schema.cast())?.cast();
    cbatch_reset(batch, u64::from(sb))?;
    let mut copy = [0u8; BLCKSZ];
    for seg in wbufs {
        for p in 0..seg.npages {
            let vblock = (seg.vbase + u64::from(p)) as u32;
            if vblock / SIFT_SB_PAGES == sb && seg_page_rs(&pages, seg, p, &mut copy)? {
                scan_wbuf_page_rows(&mut rows, &pages, &copy, seg.gen_id, vblock, |row| {
                    host::batch_add(batch.cast(), ptr::from_mut(row).cast())
                })?;
            }
        }
    }
    Ok(batch)
}
