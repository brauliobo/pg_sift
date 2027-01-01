use crate::cd::scan::{sift_col_delta_scan_part_map, sift_col_delta_scan_set_view, sift_rs_col_delta_scan_granule};
use crate::common::INVALID_BLOCK_NUMBER;
use crate::f2::api_cache::sift_f2_gcache_get;
use crate::f2::blob::sift_rs_tbl_blob_release_ref;
use crate::f2::page_sample::{PageRowEntry, SiftTblF2PageRs, page_emit_impl, page_load_impl};
use crate::f2::slot_fetch::{SlotDeltaCtx, SlotStoreTarget, sift_rs_f2_slot_store};
use crate::host::{
    sift_col_delta_part_map_hold_in, sift_f2_pin_unhold, sift_f2_tid_scan_view, sift_f2s3_chk_mcxt_create_try,
    sift_pdel_idx_free, sift_r3_gbuf_tids, sift_r3_pin_granule_tids, sift_r3_pin_open, sift_r3_pin_tidx,
    tid_scan_open_res, tid_scan_visit_res,
};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::mvcc::{RowDeletes, pending_index_head_res, row_vis_res};
use crate::leaf::scan::{sc_page_try, scan_page};
use crate::leaf::{c_op, hold_pin_try, sift_f2_pg_gate};
use crate::types::{CSiftF2GranuleBuf, CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry, CSiftTblVis};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_table_am::ddl_vac_engine::filter_vblock_granule_rows;

use sift_host::SiftError;
use sift_table_f2::leaf_page_smp_records::SIFT_F2_GATE_BITMAP_VIEW;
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
pub unsafe fn pg_open_state_try(
    rel: &HostRel,
    st: *mut crate::types::CSiftF2Store,
    d: *mut c_void,
    par: &sift_abi::HostMemCtx,
) -> Result<(*mut c_void, *mut c_void, *mut sift_abi::HostMemCtx), SiftError> {
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(par.as_ptr()) };
    let mut ow = ptr::null_mut();
    let res = (|| -> Result<(*mut c_void, *mut c_void), SiftError> {
        unsafe { sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift f2 tid scan".as_ptr(), &mut ow)) }?;
        let ts = unsafe { tid_scan_open_res(rel, st, ow)? };
        let cx = crate::leaf::alloc_mcxt(unsafe { &*ow }, c"sift f2 page patches")?;
        unsafe {
            sift_col_delta_scan_set_view(d.cast(), sift_f2_tid_scan_view(ts.cast()).cast());
            sift_f2_pg_gate(SIFT_F2_GATE_BITMAP_VIEW);
        }
        Ok((ts.cast(), cx))
    })();
    drop(_old_mcxt);
    let (ts, cx) = res?;
    Ok((ow.cast(), ts, cx.cast()))
}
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
                let g = &*gb;
                let mut gm = ptr::null();
                sift_rs_col_delta_scan_granule(pg.delta.cast(), e.cast(), g.pin.cast(), g.granule_id, &mut gm)?;
                let pm = sift_col_delta_scan_part_map(pg.delta.cast());
                let mut vis = pl.vis.borrow_mut();
                let pid = (*e).part_id;
                if pg.pdel_part != pid {
                    let _o_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pg.owner.cast());
                    let r = (|| -> Result<(), SiftError> {
                        sift_pdel_idx_free(pg.pdel);
                        let nx = pending_index_head_res(&*pg.rel, pid, (*t).pd_head, &*vis.snap)?;
                        pg.pdel = nx;
                        pg.pdel_part = pid;
                        Ok(())
                    })();
                    drop(_o_mcxt);
                    r?;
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
                        let held = crate::leaf::hold_gbuf_ref(gb.cast())?;
                        pg.rows.push(PageRowEntry { off, row, gb: held, pm, gm });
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
pub unsafe fn smp_sparse_part_try(
    rel: &HostRel,
    store: *mut crate::types::CSiftF2Store,
    pid: u32,
    d: *const c_void,
    bounds: (u32, u32),
    ctx: *mut c_void,
    push_fn: unsafe fn(*mut c_void, u32, u32) -> bool,
) -> Result<(), SiftError> {
    let (flo, fhi) = bounds;
    let mut pin_raw = ptr::null_mut();
    unsafe { sift_r3_pin_open(rel.as_ptr(), store, d.cast(), pid, true, &mut pin_raw) }?;
    let pin_held = hold_pin_try(pin_raw)?;
    let res = (|| -> Result<(), SiftError> {
        let mut tidx_raw = ptr::null();
        unsafe { sift_r3_pin_tidx(rel.as_ptr(), pin_held, &mut tidx_raw) }?;
        if tidx_raw.is_null() {
            let _ = unsafe { push_fn(ctx, flo, fhi) };
            return Ok(());
        }
        let tidx = tidx_raw.cast::<CSiftTidIndexEntry>();
        let pin = unsafe { &*pin_held.cast::<CSiftF2PartPin>() };
        let ng = unsafe { (*pin.part).hdr().ngranules };
        let gdir = pin.gdir;
        let mut tids = Vec::new();
        for g in 0..ng {
            crate::leaf::check_interrupts()?;
            let nr = u32::from(unsafe { (*gdir.add(g as usize)).nrows });
            if nr == 0 {
                continue;
            }
            let ti = unsafe { &*tidx.add(g as usize) };
            let glo = ti.tid_min >> 16;
            let ghi = (ti.tid_max >> 16).min(u64::from(INVALID_BLOCK_NUMBER - 2));
            if glo >= u64::from(INVALID_BLOCK_NUMBER - 1) {
                continue;
            }
            if sift_table_am::ddl_vac_engine::sample_granule_is_dense(glo, ghi, nr) {
                if unsafe { push_fn(ctx, glo as u32, ghi as u32) } {
                    let _ = unsafe { push_fn(ctx, flo, fhi) };
                    break;
                }
                continue;
            }
            if tids.is_empty() {
                tids.resize(SIFT_GRANULE_ROWS, 0u64);
            }
            unsafe { sift_r3_pin_granule_tids(rel.as_ptr(), pin_held, g, tids.as_mut_ptr()) }?;
            let mut full = false;
            for &t in tids.iter().take(nr as usize) {
                let blk = t >> 16;
                if blk >= u64::from(INVALID_BLOCK_NUMBER - 1) {
                    continue;
                }
                if unsafe { push_fn(ctx, blk as u32, blk as u32) } {
                    let _ = unsafe { push_fn(ctx, glo as u32, ghi as u32) };
                    full = true;
                    break;
                }
            }
            if full {
                break;
            }
        }
        Ok(())
    })();
    unsafe { sift_f2_pin_unhold(pin_held.cast()) };
    res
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
