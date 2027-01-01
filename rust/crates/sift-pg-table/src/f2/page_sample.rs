use crate::host::{pg_mcxt_delete, pg_mcxt_reset};
use crate::leaf::scan::sc_page_try;
use core::ffi::c_void;
use core::ptr;
use sift_table_am::page_sample::{
    PageRowBuffer, SAMPLE_INVALID_BLOCK, SAMPLE_INVALID_OFFSET, SAMPLE_MAX_BLOCK, SampleSpanCollector, SampleSpanMap,
    part_needs_sparse_refine,
};
#[derive(Debug)]
pub struct SiftTblF2PageRs {
    pub rows: PageRowBuffer<PageRowEntry>,
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut crate::types::CSiftF2Store,
    pub delta: *mut c_void,
    pub tid_scan: *mut c_void,
    pub owner: *mut c_void,
    pub rowcx: *mut sift_abi::HostMemCtx,
    pub patch_cx: *mut sift_abi::HostMemCtx,
    pub pdel: *mut c_void,
    pub pdel_part: u64,
    pub sample: Option<Box<SiftTblF2SampleRs>>,
}
#[derive(Copy, Clone, Debug)]
pub struct PageRowEntry {
    pub off: u16,
    pub row: u16,
    pub gb: *mut c_void,
    pub pm: *mut c_void,
    pub gm: *const c_void,
}
#[derive(Debug, Default)]
pub struct SiftTblF2SampleRs {
    pub blk: u32,
    pub max: u16,
    pub pos: u32,
    pub map: SampleSpanMap,
}
use crate::host::{sift_f2_gbuf_unhold, sift_f2_tid_scan_view};
use crate::leaf::page_smp::{
    pg_clear_slot, pg_emit_try, pg_load_visit_try, pg_open_state_try, smp_next_block_try, smp_next_tuple_try,
    smp_sparse_part_try, virtual_blocks,
};
/* =========================================================================
 * table/f2/page.c
 * ========================================================================= */
fn page_clear_rows(pg: &mut SiftTblF2PageRs) {
    unsafe {
        for r in pg.rows.drain_all() {
            sift_f2_gbuf_unhold(r.gb.cast());
        }
        pg_mcxt_reset(pg.patch_cx);
    }
}
pub(crate) unsafe fn sift_rs_tbl_f2_page_open(
    rel: &sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    delta: *mut c_void,
    parent: &sift_abi::HostMemCtx,
    rowcx: &sift_abi::HostMemCtx,
) -> Result<Box<SiftTblF2PageRs>, sift_host::SiftError> {
    let (owner, tid_scan, patch_cx) = unsafe { pg_open_state_try(rel, store, delta, parent) }?;
    Ok(Box::new(SiftTblF2PageRs {
        rows: PageRowBuffer::new(),
        rel: rel.as_ptr(),
        store,
        delta,
        tid_scan,
        owner,
        rowcx: rowcx.as_ptr(),
        patch_cx,
        pdel: ptr::null_mut(),
        pdel_part: 0,
        sample: None,
    }))
}
pub(crate) unsafe fn sift_rs_tbl_f2_page_end(mut pg: Box<SiftTblF2PageRs>) {
    page_clear_rows(&mut pg);
    let owner = pg.owner;
    drop(pg);
    unsafe { pg_mcxt_delete(owner.cast()) };
}
pub(crate) unsafe fn page_load_impl(
    pg: &mut SiftTblF2PageRs,
    vis: &core::cell::RefCell<crate::types::CSiftTblVis>,
    vblock: u32,
    offsets: Option<&[u16]>,
) -> Result<(), sift_host::SiftError> {
    page_clear_rows(pg);
    unsafe { pg_load_visit_try(pg, vis, vblock, offsets) }?;
    pg.rows.sort_by_offset(|r| r.off);
    Ok(())
}
pub(crate) unsafe fn page_emit_impl(
    pg: Option<&mut SiftTblF2PageRs>,
    slot: &sift_abi::HostSlot,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        pg_clear_slot(slot);
        let Some(pg) = pg else {
            return Ok(false);
        };
        let Some(&ent) = pg.rows.peek() else {
            return Ok(false);
        };
        pg_emit_try(
            crate::f2::slot_fetch::SlotStoreTarget { slot, rel: &*pg.rel, store: pg.store, rowcx: &*pg.rowcx },
            crate::f2::slot_fetch::SlotDeltaCtx { gb: ent.gb, map: ent.pm, gm: ent.gm },
            ent.row,
        )?;
        pg.rows.advance();
        Ok(true)
    }
}
unsafe fn sample_span_push_cb(ctx: *mut c_void, lo: u32, hi: u32) -> bool {
    let col = unsafe { &mut *ctx.cast::<SampleSpanCollector>() };
    col.push(lo, hi);
    col.at_cap()
}
unsafe fn sample_init_rs(pg: &SiftTblF2PageRs, sm: &mut SiftTblF2SampleRs) -> Result<(), sift_host::SiftError> {
    unsafe {
        sm.blk = SAMPLE_INVALID_BLOCK;
        let rel = &*pg.rel;
        let view: &crate::types::CSiftPlanSnapshot = &*sift_f2_tid_scan_view(pg.tid_scan.cast()).cast();
        let mut col = SampleSpanCollector::with_capacity(view.total_nparts().max(1));
        let mut loose = false;
        'partitions: for i in 0..view.npartitions() {
            let pid = (*view.partitions.add(i)).part_id as u32;
            for d in &view.parts_vec(rel, i)? {
                if d.nrows == 0 {
                    continue;
                }
                if d.tid_max == 0 {
                    loose = true;
                    break 'partitions;
                }
                let lo = d.tid_min >> 16;
                let hi = (d.tid_max >> 16).min(u64::from(SAMPLE_MAX_BLOCK - 1));
                if lo >= u64::from(SAMPLE_MAX_BLOCK) {
                    continue;
                }
                if part_needs_sparse_refine(lo, hi, d.nrows, col.items.len()) {
                    smp_sparse_part_try(
                        rel,
                        pg.store,
                        pid,
                        ptr::from_ref(d).cast(),
                        (lo as u32, hi as u32),
                        (&raw mut col).cast(),
                        sample_span_push_cb,
                    )?;
                } else {
                    col.push(lo as u32, hi as u32);
                }
            }
        }
        if loose {
            let nb = virtual_blocks(rel)?;
            let clamped = nb.min(u64::from(SAMPLE_MAX_BLOCK)) as u32;
            col.items.clear();
            if clamped > 0 {
                col.push(0, clamped - 1);
            }
        }
        sm.map = col.finish();
        Ok(())
    }
}
pub unsafe fn sift_rs_tbl_f2_scan_sample_next_block(
    scan: &mut sift_abi::HostScan,
    scanstate: &mut sift_pg_sys::pg::SampleScanState,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (pg, vis) = sc_page_try(scan)?;
        let sm = match pg.sample.as_mut() {
            Some(sm) => sm,
            None => {
                let mut sm = Box::new(SiftTblF2SampleRs::default());
                sample_init_rs(pg, &mut sm)?;
                pg.sample.insert(sm)
            }
        };
        if sm.map.nblocks == 0 {
            sm.blk = SAMPLE_INVALID_BLOCK;
            return Ok(false);
        }
        let pos = smp_next_block_try(scanstate, sm.map.nblocks)?.unwrap_or_else(|| {
            let pos = sm.pos;
            if pos < sm.map.nblocks {
                sm.pos += 1;
            }
            pos
        });
        if pos == SAMPLE_INVALID_BLOCK || pos >= sm.map.nblocks {
            sm.blk = SAMPLE_INVALID_BLOCK;
            return Ok(false);
        }
        let blk = sm.map.vblock_at(pos);
        sm.blk = blk;
        page_load_impl(pg, vis, blk, None)?;
        let max_off = pg.rows.max_offset(|r| r.off);
        if let Some(sm) = pg.sample.as_mut() {
            sm.max = max_off;
        }
        Ok(true)
    }
}
pub unsafe fn sift_rs_tbl_f2_scan_sample_next_tuple(
    scan: &mut sift_abi::HostScan,
    scanstate: &mut sift_pg_sys::pg::SampleScanState,
    slot: &sift_abi::HostSlot,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (pg, _) = sc_page_try(scan)?;
        let Some(sm) = pg.sample.as_ref() else {
            return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::InvalidParam {
                msg: "sample state not initialized".to_owned(),
            }));
        };
        let (blk, max_off) = (sm.blk, sm.max);
        loop {
            let off = smp_next_tuple_try(scanstate, blk, max_off)?;
            if off == SAMPLE_INVALID_OFFSET {
                return Ok(false);
            }
            sift_pg_base::pg::check_interrupts()?;
            if pg.rows.seek_offset(off, |r| r.off) {
                return page_emit_impl(Some(pg), slot);
            }
        }
    }
}
