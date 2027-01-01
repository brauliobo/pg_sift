use crate::cd::scan::{sift_col_delta_scan_part_map, sift_rs_col_delta_scan_granule};
use crate::common::INVALID_BLOCK_NUMBER;
use crate::f2::api_cache::sift_f2_gcache_get;
use crate::f2::blob::sift_rs_tbl_blob_release_ref;
use crate::f2::page_sample::{PageRowEntry, SiftTblF2PageRs, page_emit_impl, page_load_impl};
use crate::f2::slot_fetch::{SlotDeltaCtx, SlotStoreTarget, sift_rs_f2_slot_store};
use crate::host::{
    sift_col_delta_part_map_hold_in, sift_pdel_idx_free, sift_r3_gbuf_tids, sift_r3_pin_granule_tids, sift_r3_pin_tidx,
    tid_scan_visit_res,
};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::c_op;
use crate::leaf::mvcc::{RowDeletes, pending_index_head_res, row_vis_res};
use crate::leaf::scan::{sc_page_try, scan_page};
use crate::types::{CSiftF2GranuleBuf, CSiftPartTailView, CSiftPartitionEntry, CSiftTblVis};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_table_am::ddl_vac_engine::filter_vblock_granule_rows;

use sift_host::SiftError;
struct ReclaimCtx<'a> {
    rel: &'a HostRel,
    mask: &'a [u64],
    relv: &'a mut crate::leaf::CExtVec,
    err: Option<SiftError>,
}
unsafe extern "C" fn blob_reclaim_cb(
    _v: *const c_void,
    _c: c_int,
    row: u16,
    b: *const c_char,
    l: u32,
    a: *mut c_void,
) -> bool {
    unsafe {
        let x = &mut *a.cast::<ReclaimCtx<'_>>();
        let r = usize::from(row);
        if (x.mask[r / 64] & (1u64 << (r % 64))) != 0 {
            let bytes = (!b.is_null()).then(|| sift_pg_base::guard::opt_slice(b.cast::<u8>(), l as usize));
            if let Err(e) = sift_rs_tbl_blob_release_ref(x.rel, bytes, x.relv) {
                x.err = Some(e);
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn blob_reclaim_visit_try(
    rel: &HostRel,
    v: &sift_pg_col::host::types::CGranuleView,
    mask: &[u64],
    relv: &mut crate::leaf::CExtVec,
) -> Result<(), SiftError> {
    let hdr = unsafe { &*v.hdr };
    let mut x = ReclaimCtx { rel, mask, relv, err: None };
    c_op(
        43,
        &mut CSiftF2PgIo {
            cp0: ptr::from_ref(v).cast(),
            cp1: (blob_reclaim_cb as *const u8).cast(),
            p2: ptr::from_mut(&mut x).cast(),
            a: 1,
            b: u32::from(hdr.nchunks.saturating_sub(1)),
            c: u32::from(hdr.nrows),
            ..Default::default()
        },
    )?;
    if let Some(e) = x.err {
        return Err(e);
    }
    Ok(())
}
/* ---- Page & Sample scan helpers ---- */
struct PageLoadCtx<'a> {
    pg: &'a mut SiftTblF2PageRs,
    vis: &'a core::cell::RefCell<CSiftTblVis>,
    vb: u32,
    offs: Option<&'a [u16]>,
    err: Option<SiftError>,
}
unsafe extern "C" fn pg_visit_cb(
    gb: *mut CSiftF2GranuleBuf,
    e: *const CSiftPartitionEntry,
    t: *const CSiftPartTailView,
    arg: *mut c_void,
) -> bool {
    sift_pg_base::ffi_catch_keep!(false, {
        unsafe {
            let pl = &mut *arg.cast::<PageLoadCtx<'_>>();
            let pg = &mut *pl.pg;
            let res = (|| -> Result<(), SiftError> {
                let mut tids = ptr::null();
                sift_r3_gbuf_tids(gb.cast(), &mut tids)?;
                let buffer = sift_pg_base::pg::borrow::PgRef::from_raw(gb)
                    .ok_or_else(|| SiftError::invariant("missing page granule"))?;
                let g = &*buffer.as_ptr();
                let mut gm = ptr::null();
                sift_rs_col_delta_scan_granule(pg.delta.cast(), e.cast(), g.pin.cast(), g.granule_id, &mut gm)?;
                let pm = sift_col_delta_scan_part_map(pg.delta.cast());
                let mut vis = pl.vis.borrow_mut();
                let pid = (*e).part_id;
                if pg.pdel_part != pid {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pg.owner.cast());
                    let index = pending_index_head_res(&*pg.rel, pid, (*t).pd_head, &*vis.snap)?;
                    sift_pdel_idx_free(pg.pdel);
                    pg.pdel = index.map_or(ptr::null_mut(), |p| p.as_ptr().cast());
                    pg.pdel_part = pid;
                }
                if !gm.is_null() {
                    sift_col_delta_part_map_hold_in(pg.patch_cx, pm.cast());
                }
                let tids = sift_pg_base::guard::opt_slice(tids, usize::from(g.nrows));
                for (row, off) in filter_vblock_granule_rows(tids, g.tids_sorted.get(), pl.vb, pl.offs) {
                    if row_vis_res(
                        &mut vis,
                        g,
                        row,
                        RowDeletes::Pending(pg.pdel.cast::<crate::types::CSiftPendDelIndex>().as_ref()),
                    )? {
                        crate::leaf::hold(crate::leaf::Hold::SharedGranule(buffer))?;
                        pg.rows.push(PageRowEntry { off, row, gb: gb.cast(), pm, gm });
                    }
                }
                Ok(())
            })();
            if let Err(e) = res {
                pl.err = Some(e);
                return true;
            }
            false
        }
    })
}
pub(crate) unsafe fn pg_load_visit_try(
    pg: &mut SiftTblF2PageRs,
    vis: &core::cell::RefCell<CSiftTblVis>,
    vb: u32,
    offs: Option<&[u16]>,
) -> Result<(), SiftError> {
    let lo = u64::from(vb) << 16;
    unsafe { crate::leaf::ser_op(&*pg.rel, crate::leaf::Serializable::Page(&*vis.borrow().snap, lo)) }?;
    let ts = pg.tid_scan;
    let mut pl = PageLoadCtx { pg, vis, vb, offs, err: None };
    unsafe {
        tid_scan_visit_res(
            &*ts.cast(),
            lo,
            lo | 0xFFFF,
            (sift_f2_gcache_get as *const u8).cast(),
            (pg_visit_cb as *const u8).cast(),
            ptr::from_mut(&mut pl).cast(),
        )?;
    }
    if let Some(e) = pl.err {
        return Err(e);
    }
    Ok(())
}
pub unsafe fn pg_emit_try(target: SlotStoreTarget<'_>, delta: SlotDeltaCtx, row: u16) -> Result<(), SiftError> {
    unsafe {
        crate::host::pg_mcxt_reset(target.rowcx.as_ptr());
        sift_rs_f2_slot_store(target, delta, row, None)?;
        Ok(())
    }
}
pub unsafe fn pg_clear_slot(slot: &sift_abi::HostSlot) {
    let _ = c_op(28, &mut CSiftF2PgIo { p1: slot.as_ptr().cast(), ..Default::default() });
}
pub(crate) fn virtual_blocks(rel: &HostRel) -> Result<u64, SiftError> {
    Ok(crate::leaf::read_col_meta(rel)?.next_vblock)
}
pub(crate) unsafe fn smp_sparse_part_try(
    rel: &HostRel,
    store: &crate::types::CSiftF2Store,
    pid: u32,
    d: &sift_pg_base::abi::sift_types::CSiftPartDesc,
    (flo, fhi): (u32, u32),
    col: &mut sift_table_am::page_sample::SampleSpanCollector,
) -> Result<(), SiftError> {
    let held = unsafe { crate::leaf::scan::F2ScanPin::open(rel, store, d, pid, true)? };
    let pin = held.borrow()?;
    let mut tidx_raw = ptr::null();
    unsafe { sift_r3_pin_tidx(rel.as_ptr(), pin.as_ptr().cast(), &mut tidx_raw) }?;
    if tidx_raw.is_null() {
        col.push(flo, fhi);
        return Ok(());
    }
    let gdir = unsafe {
        let ng = (*held.data().part).hdr().ngranules as usize;
        sift_pg_base::guard::opt_slice(held.data().gdir, ng)
    };
    let mut tids = Vec::new();
    'granules: for (g, gd) in gdir.iter().enumerate() {
        crate::leaf::check_interrupts()?;
        let nr = u32::from(gd.nrows);
        if nr == 0 {
            continue;
        }
        let ti = unsafe { tidx_raw.cast::<CSiftTidIndexEntry>().add(g).read_unaligned() };
        let glo = ti.tid_min >> 16;
        let ghi = (ti.tid_max >> 16).min(u64::from(INVALID_BLOCK_NUMBER - 2));
        if glo >= u64::from(INVALID_BLOCK_NUMBER - 1) {
            continue;
        }
        if sift_table_am::ddl_vac_engine::sample_granule_is_dense(glo, ghi, nr) {
            col.push(glo as u32, ghi as u32);
            if col.at_cap() {
                col.push(flo, fhi);
                break;
            }
            continue;
        }
        if tids.is_empty() {
            tids.resize(SIFT_GRANULE_ROWS, 0u64);
        }
        unsafe { sift_r3_pin_granule_tids(rel.as_ptr(), pin.as_ptr().cast(), g as u32, tids.as_mut_ptr()) }?;
        for &t in tids.iter().take(nr as usize) {
            let blk = t >> 16;
            if blk >= u64::from(INVALID_BLOCK_NUMBER - 1) {
                continue;
            }
            col.push(blk as u32, blk as u32);
            if col.at_cap() {
                col.push(glo as u32, ghi as u32);
                break 'granules;
            }
        }
    }
    Ok(())
}
pub unsafe fn smp_next_block_try(ss: &mut sift_pg_sys::pg::SampleScanState, nb: u32) -> Result<Option<u32>, SiftError> {
    let mut io = CSiftF2PgIo { p1: ptr::from_mut(ss).cast(), a: nb, b0: true, ..Default::default() };
    c_op(29, &mut io)?;
    Ok(io.b1.then_some(io.a))
}
pub unsafe fn smp_next_tuple_try(
    ss: &mut sift_pg_sys::pg::SampleScanState,
    blk: u32,
    mx: u16,
) -> Result<u16, SiftError> {
    let mut io =
        CSiftF2PgIo { p1: ptr::from_mut(ss).cast(), a: blk, b: u32::from(mx), b0: false, ..Default::default() };
    c_op(29, &mut io)?;
    Ok(io.a as u16)
}
pub unsafe fn smp_bitmap_next_try(
    scan: &mut sift_abi::HostScan,
    slot: &sift_abi::HostSlot,
    recheck: &mut core::mem::MaybeUninit<bool>,
    lossy: &mut u64,
    exact: &mut u64,
) -> Result<bool, SiftError> {
    let mut offs = [0u16; 291];
    loop {
        if unsafe { page_emit_impl(scan_page(scan), slot) }? {
            return Ok(true);
        }
        let mut io = CSiftF2PgIo { p1: scan.as_ptr().cast(), p2: offs.as_mut_ptr().cast(), ..Default::default() };
        c_op(30, &mut io)?;
        if !io.b0 {
            return Ok(false);
        }
        crate::leaf::check_interrupts()?;
        let (page, vis) = unsafe { sc_page_try(scan) }?;
        let (wanted, count) = if io.b1 { (None, &mut *lossy) } else { (Some(&offs[..io.b as usize]), &mut *exact) };
        unsafe { page_load_impl(page, vis, io.a, wanted) }?;
        *count += 1;
        recheck.write(io.b2);
    }
}
