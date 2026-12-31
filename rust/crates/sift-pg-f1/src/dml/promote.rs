//! Turns sealed write buffers into column segments.
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::dml::bulk::seg_page_rs;
use crate::dml::core::{load_wbuf_rs, refresh};
use crate::dml::core_orch::F1TblRel;
use crate::dml::leaf::{
    BLCKSZ, CSiftTblSeg, SIFT_SB_PAGES, SIFT_SEG_WBUF_SEALED, SIFT_TBL_SEG_WBUF, SIFT_TBL_VBLOCKS_SB, tid_key,
};
use crate::dml::seal::{RowSource, SealSpec, Sealer};
use crate::host::sift_mem_budget_bytes;
use crate::lane::ops::f1lt_flag_chains_rs;
use crate::store::ops::CSiftDirChange;
use crate::store::pages::f1_pages;
use crate::store::space_relocation::{SiftMaintSwitch, sift_maint_switch_segments};
use crate::store::types::CSiftSegEntry;
use crate::store::upd_run::try_dir_update;
use crate::table::f2::pg as host;
use crate::xact;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::pg::pages::PgPages;
use sift_table_f1::gcache_engine::{F1FateMemo, PromoteCheckOutcome};
use sift_table_f1::wbuf::page_recs;
/// Which versions of the rows a promotion may settle.
#[derive(Copy, Clone, Debug)]
struct Horizon {
    oldest: u32,
    vacuum: bool,
    pressure: bool,
}
struct SealedBuffer<'a> {
    rel: *mut HostRel,
    st: &'a F1TblRel,
    pages: PgPages<'a>,
    entry: &'a CSiftSegEntry,
    seg: CSiftTblSeg,
}
/// Promotes the sealed write buffers whose rows are settled; returns how many.
///
/// # Safety
/// `rel` is open, with `st` as its state.
pub(crate) unsafe fn promote_sealed(
    rel: *mut HostRel,
    st: *mut HostTableState,
    oldest: u32,
    vacuum: bool,
) -> Result<i32, SiftError> {
    // SAFETY: the caller keeps `rel` open, with `st` as its state.
    let st = unsafe { F1TblRel::from_host(st) };
    let horizon = Horizon { oldest, vacuum, pressure: st.dir_pressure() };
    let segs = st.dir_segs_copy();
    let mut promoted = 0;
    for entry in &segs {
        if entry.kind != SIFT_SEG_WBUF_SEALED || u32::from(entry.flags) & SIFT_TBL_SEG_WBUF as u32 == 0 {
            continue;
        }
        f1lt_flag_chains_rs(rel, entry, true)?;
        let seg = CSiftTblSeg {
            gen_id: entry.generation,
            hdr: entry.header_blk,
            vbase: u64::from(entry.sb_lo) * u64::from(SIFT_TBL_VBLOCKS_SB),
            ..CSiftTblSeg::default()
        };
        // SAFETY: the caller keeps `rel` open.
        let mut buffer = SealedBuffer { rel, st, pages: unsafe { f1_pages(rel) }, entry, seg };
        load_wbuf_rs(&buffer.pages, &mut buffer.seg)?;
        if let Some(unfrozen) = buffer.settled(horizon)? {
            // SAFETY: the caller keeps `rel` open, with `st` as its state.
            unsafe { buffer.promote(horizon, unfrozen) }?;
            promoted += 1;
        }
    }
    if promoted > 0 {
        refresh(rel, st)?;
    }
    Ok(promoted)
}
impl SealedBuffer<'_> {
    /// Whether some rows still need their versions, or nothing when a row has to wait for its transaction.
    fn settled(&mut self, h: Horizon) -> Result<Option<bool>, SiftError> {
        let (mut memo, mut unfrozen, mut copy) = (F1FateMemo::default(), false, [0u8; BLCKSZ]);
        for p in (0..self.seg.npages).rev() {
            if !seg_page_rs(&self.pages, &mut self.seg, p, &mut copy)? {
                continue;
            }
            for rec in page_recs(&copy, self.seg.gen_id) {
                let head = rec?.head;
                match memo.check_pass1(head.flags, head.xmin, h.oldest, h.vacuum, h.pressure, xact::aborted)? {
                    PromoteCheckOutcome::Ok => {}
                    PromoteCheckOutcome::MarkUnfrozen => unfrozen = true,
                    PromoteCheckOutcome::MustWait => return Ok(None),
                }
            }
        }
        Ok(Some(unfrozen))
    }
    /// Writes the rows into a segment that takes the place of the write buffer.
    ///
    /// # Safety
    /// The relation is open, with its state.
    unsafe fn promote(&mut self, h: Horizon, vers: bool) -> Result<(), SiftError> {
        let spec = SealSpec {
            vers,
            expect: u64::from(self.seg.npages) * BLCKSZ as u64,
            budget: sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2),
        };
        // SAFETY: the caller keeps the promises.
        let mut out = unsafe { Sealer::new(self.rel, self.st.as_host(), spec) }?;
        let (mut memo, mut cur_sb, mut copy) = (F1FateMemo::default(), None, [0u8; BLCKSZ]);
        for p in 0..self.seg.npages {
            if !seg_page_rs(&self.pages, &mut self.seg, p, &mut copy)? {
                continue;
            }
            let vblock = (self.seg.vbase + u64::from(p)) as u32;
            for rec in page_recs(&copy, self.seg.gen_id) {
                let rec = rec?;
                let head = rec.head;
                let fate = memo.eval(head.flags, head.xmin, h.oldest, h.vacuum, xact::aborted)?;
                if fate == 1 {
                    continue;
                }
                crate::table::f2::leaf_fast::check_interrupts()?;
                let sb = vblock / SIFT_SB_PAGES;
                if cur_sb.replace(sb) != Some(sb) {
                    out.begin_superblock(sb)?;
                }
                let tid = CItemPointerData::new(vblock, rec.off);
                let stored =
                    RowSource::Stored { pages: &self.pages, rec, generation: self.seg.gen_id, key: tid_key(tid) };
                out.add(tid, stored, Some((if fate == 0 { 0 } else { head.xmin }, head.cmin)))?;
            }
        }
        let written = out.finish()?;
        let _cx = out.enter();
        let old = host::lane_extents(self.rel, ptr::from_ref(self.entry).cast_mut().cast())?;
        let mut switch =
            SiftMaintSwitch::one(&self.entry.generation, written.as_ref().map_or(ptr::null(), ptr::from_ref));
        try_dir_update(
            self.rel,
            &CSiftDirChange {
                fn_cb: Some(sift_maint_switch_segments),
                arg: (&raw mut switch).cast(),
                release: old.extents.cast_const().cast(),
                nrelease: old.count,
                immediate: self.st.fresh.get(),
                nadd: 1,
                ..CSiftDirChange::default()
            },
        )
    }
}
