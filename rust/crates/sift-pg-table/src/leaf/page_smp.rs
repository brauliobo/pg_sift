use crate::cd::scan::{sift_col_delta_scan_part_map, sift_col_delta_scan_set_view, sift_rs_col_delta_scan_granule};
use crate::common::INVALID_BLOCK_NUMBER;
use crate::f2::api_cache::sift_f2_gcache_get;
use crate::f2::blob::sift_rs_tbl_blob_release_ref;
use crate::f2::engines::sift_rs_f2_page_filter_rows;
use crate::f2::page_sample::{
    CSamplePartInfo, sift_rs_pg_push_row, sift_rs_tbl_f2_scan_page_emit, sift_rs_tbl_f2_scan_page_load,
    sift_rs_tbl_f2_scan_page_store, sift_rs_tbl_f2_scan_page_view,
};
use crate::f2::slot_fetch::{SlotDeltaCtx, SlotStoreTarget, sift_rs_f2_slot_store};
use crate::host::{
    sift_col_delta_part_map_hold_in, sift_f2_pin_unhold, sift_f2_tid_scan_view, sift_f2s3_chk_mcxt_create_try,
    sift_pdel_idx_free, sift_r3_gbuf_tids, sift_r3_mcxt_current, sift_r3_pin_granule_tids, sift_r3_pin_open,
    sift_r3_pin_tidx, tid_scan_open_res, tid_scan_visit_res,
};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::aux::scan_rel;
use crate::leaf::mvcc::{pending_index_head_res, vis_row_try};
use crate::leaf::{c_op, hold_pin_try, sift_f2_pg_gate};
use crate::types::{
    CSiftF2GranuleBuf, CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry, CSiftPlanSnapshot, CSiftTblVis,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use sift_host::SiftError;
use sift_pg_base::c::sift_host_alloc;
use sift_table_f2::leaf_page_smp_records::{GranuleHdrPrefix, SIFT_F2_GATE_BITMAP_VIEW};
struct ReclaimCtx {
    rel: *mut HostRel,
    mask: *const u64,
    relv: *mut crate::leaf::CExtVec,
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
        let x = &mut *a.cast::<ReclaimCtx>();
        let r = usize::from(row);
        if (*x.mask.add(r / 64) & (1u64 << (r % 64))) != 0 {
            if let Err(e) = sift_rs_tbl_blob_release_ref(x.rel, b, l, x.relv) {
                x.err = Some(e);
                return true;
            }
        }
        false
    }
}
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct GranuleViewPrefix {
    hdr: *const GranuleHdrPrefix,
}
pub unsafe fn blob_reclaim_visit_try(
    rel: *mut HostRel,
    v: *const GranuleViewPrefix,
    dm: *const u64,
    relv: *mut crate::leaf::CExtVec,
) -> Result<(), SiftError> {
    let hdr = unsafe { &*(*v.cast::<GranuleViewPrefix>()).hdr };
    let mut x = ReclaimCtx { rel, mask: dm, relv, err: None };
    c_op(
        43,
        &mut CSiftF2PgIo {
            cp0: v.cast(),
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
    scan: *mut sift_abi::HostScan,
    st: *mut crate::types::CSiftF2Store,
    d: *mut c_void,
    par: *mut c_void,
) -> Result<(*mut HostRel, *mut c_void, *mut c_void, *mut sift_abi::HostMemCtx), SiftError> {
    let rel = unsafe { scan_rel(scan) };
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(par.cast()) };
    let mut ow = ptr::null_mut();
    let res = (|| -> Result<(*mut c_void, *mut c_void), SiftError> {
        unsafe { sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift f2 tid scan".as_ptr(), &mut ow)) }?;
        let ts = unsafe { tid_scan_open_res(rel.cast(), st, ow)? };
        let cx = crate::leaf::alloc_mcxt(ow, c"sift f2 page patches")?;
        unsafe {
            sift_col_delta_scan_set_view(d.cast(), sift_f2_tid_scan_view(ts.cast()).cast());
            sift_f2_pg_gate(SIFT_F2_GATE_BITMAP_VIEW);
        }
        Ok((ts.cast(), cx))
    })();
    drop(_old_mcxt);
    let (ts, cx) = res?;
    Ok((rel.cast(), ow.cast(), ts, cx.cast()))
}
struct PageLoadCtx {
    pg: *mut crate::f2::page_sample::SiftTblF2PageRs,
    rel: *mut HostRel,
    vis: *mut CSiftTblVis,
    delta: *mut c_void,
    owner: *mut c_void,
    patch_cx: *mut sift_abi::HostMemCtx,
    pdel: *mut *mut c_void,
    pdel_part: *mut u64,
    vb: u32,
    offs: *const u16,
    no: c_int,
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
            let pl = &mut *arg.cast::<PageLoadCtx>();
            let res = (|| -> Result<(), SiftError> {
                let mut tids = ptr::null();
                sift_r3_gbuf_tids(gb.cast(), &mut tids)?;
                let g = &*gb;
                let mut gm = ptr::null();
                sift_rs_col_delta_scan_granule(pl.delta.cast(), e.cast(), g.pin.cast(), g.granule_id, &mut gm)?;
                let pm = sift_col_delta_scan_part_map(pl.delta.cast());
                let pid = (*e).part_id;
                if *pl.pdel_part != pid {
                    let _o_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pl.owner.cast());
                    let r = (|| -> Result<(), SiftError> {
                        sift_pdel_idx_free(*pl.pdel);
                        let nx = pending_index_head_res(pl.rel, pid, (*t).pd_head, (*pl.vis).snap)?;
                        *pl.pdel = nx;
                        *pl.pdel_part = pid;
                        Ok(())
                    })();
                    drop(_o_mcxt);
                    r?;
                }
                if !gm.is_null() {
                    sift_col_delta_part_map_hold_in(pl.patch_cx, pm.cast());
                }
                let tids_sorted = g.tids_sorted.get();
                let mut rows = vec![0u16; SIFT_GRANULE_ROWS];
                let mut offs = vec![0u16; SIFT_GRANULE_ROWS];
                let nh = sift_rs_f2_page_filter_rows(
                    tids,
                    g.nrows,
                    tids_sorted,
                    pl.vb,
                    (pl.offs, pl.no),
                    rows.as_mut_ptr(),
                    offs.as_mut_ptr(),
                );
                for i in 0..nh.max(0) as usize {
                    let mut ok = false;
                    vis_row_try(pl.vis.cast(), gb.cast(), rows[i], *pl.pdel, ptr::null(), &mut ok)?;
                    if ok {
                        let held = crate::leaf::hold_gbuf_ref(gb.cast())?;
                        sift_rs_pg_push_row(pl.pg, offs[i], rows[i], held, pm, gm);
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
#[derive(Debug)]
pub struct PgLoadVisitReq<'a0, 'a1> {
    pub pg: *mut c_void,
    pub rel: *mut HostRel,
    pub vis: *mut CSiftTblVis,
    pub delta: *mut c_void,
    pub ts: *mut c_void,
    pub ow: *mut c_void,
    pub pcx: *mut sift_abi::HostMemCtx,
    pub pdel: &'a0 mut *mut c_void,
    pub pp: &'a1 mut u64,
    pub vb: u32,
    pub offs: *const u16,
    pub no: c_int,
}
pub unsafe fn pg_load_visit_try(
    PgLoadVisitReq { pg, rel, vis, delta, ts, ow, pcx, pdel, pp, vb, offs, no }: PgLoadVisitReq<'_, '_>,
) -> Result<(), SiftError> {
    let vr = unsafe { &mut *vis.cast::<CSiftTblVis>() };
    let mut pl = PageLoadCtx {
        pg: pg.cast(),
        rel,
        vis: vr,
        delta,
        owner: ow,
        patch_cx: pcx,
        pdel,
        pdel_part: pp,
        vb,
        offs,
        no,
        err: None,
    };
    let lo = u64::from(vb) << 16;
    unsafe { crate::leaf::serializable_check(rel, vr.snap.cast(), lo, 3) }?;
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
pub unsafe fn pg_emit_try(target: SlotStoreTarget, delta: SlotDeltaCtx, row: u16) -> Result<(), SiftError> {
    unsafe {
        crate::host::pg_mcxt_reset(target.rowcx);
        sift_rs_f2_slot_store(target, delta, row, ptr::null_mut())?;
        Ok(())
    }
}
pub unsafe fn pg_clear_slot(slot: *mut sift_abi::HostSlot) {
    let _ = c_op(28, &mut CSiftF2PgIo { p1: slot.cast(), ..Default::default() });
}
pub(crate) fn virtual_blocks(rel: *mut HostRel) -> Result<u64, SiftError> {
    Ok(crate::leaf::read_col_meta(rel)?.next_vblock)
}
pub unsafe fn smp_collect_parts_try(
    scan: *mut sift_abi::HostScan,
    ro: &mut *mut HostRel,
    so: &mut *mut crate::types::CSiftF2Store,
    po: &mut *mut CSamplePartInfo,
    np: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let (mut ow, mut v_ptr) = (ptr::null_mut(), ptr::null());
        sift_rs_tbl_f2_scan_page_view(scan, &mut ow, &mut v_ptr)?;
        let v = &*v_ptr.cast::<CSiftPlanSnapshot>();
        let mut tot = 0usize;
        for i in 0..v.npartitions.max(0) as usize {
            tot += (*v.partlists.add(i)).nparts.max(0) as usize;
        }
        let arr = if tot > 0 {
            let cur = sift_r3_mcxt_current();
            let mut eb = SiftErrBuf::default();
            let p = sift_host_alloc(cur, ptr::null_mut(), tot * size_of::<CSamplePartInfo>(), 8, false, &mut eb);
            if p.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            let mut at = 0usize;
            for (i, pl) in sift_pg_base::guard::opt_slice(v.partlists, v.npartitions.max(0) as usize).iter().enumerate()
            {
                let pid = (*v.partitions.add(i)).part_id as u32;
                for d in sift_pg_base::guard::opt_slice(pl.parts, pl.nparts.max(0) as usize) {
                    *p.cast::<CSamplePartInfo>().add(at) = CSamplePartInfo {
                        part_id: pid,
                        part_ptr: ptr::from_ref(d).cast(),
                        nrows: d.nrows,
                        tid_min: d.tid_min,
                        tid_max: d.tid_max,
                    };
                    at += 1;
                }
            }
            p.cast()
        } else {
            ptr::null_mut()
        };
        let mut st_ptr = ptr::null_mut();
        sift_rs_tbl_f2_scan_page_store(scan, &mut st_ptr)?;
        *ro = scan_rel(scan).cast();
        *so = st_ptr;
        *po = arr;
        *np = tot as c_int;
        Ok(())
    }
}
pub unsafe fn smp_sparse_part_try(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    pid: u32,
    d: *const c_void,
    bounds: (u32, u32),
    ctx: *mut c_void,
    push_fn: unsafe fn(*mut c_void, u32, u32) -> bool,
) -> Result<(), SiftError> {
    let (flo, fhi) = bounds;
    let mut pin_raw = ptr::null_mut();
    unsafe { sift_r3_pin_open(rel, store, d.cast(), pid, true, &mut pin_raw) }?;
    let pin_held = hold_pin_try(pin_raw)?;
    let res = (|| -> Result<(), SiftError> {
        let mut tidx_raw = ptr::null();
        unsafe { sift_r3_pin_tidx(rel, pin_held, &mut tidx_raw) }?;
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
            unsafe { sift_r3_pin_granule_tids(rel, pin_held, g, tids.as_mut_ptr()) }?;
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
pub unsafe fn smp_next_block_try(ss: *mut c_void, nb: u32, hcb: &mut bool, po: &mut u32) -> Result<(), SiftError> {
    let mut io = CSiftF2PgIo { p1: ss, a: nb, b0: true, ..Default::default() };
    c_op(29, &mut io)?;
    *hcb = io.b1;
    *po = io.a;
    Ok(())
}
pub unsafe fn smp_next_tuple_try(ss: *mut c_void, blk: u32, mx: u16, oo: &mut u16) -> Result<(), SiftError> {
    let mut io = CSiftF2PgIo { p1: ss, a: blk, b: u32::from(mx), b0: false, ..Default::default() };
    c_op(29, &mut io)?;
    *oo = io.a as u16;
    Ok(())
}
pub unsafe fn smp_bitmap_next_try(
    scan: *mut sift_abi::HostScan,
    slot: *mut sift_abi::HostSlot,
    rc: *mut bool,
    lp: *mut u64,
    ep: *mut u64,
    found: *mut bool,
) -> Result<(), SiftError> {
    unsafe { *found = false };
    let mut offs = [0u16; 291];
    loop {
        let mut emitted = false;
        sift_rs_tbl_f2_scan_page_emit(scan, slot, &mut emitted)?;
        if emitted {
            unsafe { *found = true };
            break;
        }
        let mut io = CSiftF2PgIo { p1: scan.cast(), p2: offs.as_mut_ptr().cast(), ..Default::default() };
        c_op(30, &mut io)?;
        if !io.b0 {
            break;
        }
        crate::leaf::check_interrupts()?;
        if io.b1 {
            sift_rs_tbl_f2_scan_page_load(scan, io.a, ptr::null(), -1)?;
            unsafe { *lp += 1 };
        } else {
            sift_rs_tbl_f2_scan_page_load(scan, io.a, offs.as_ptr(), io.b as c_int)?;
            unsafe { *ep += 1 };
        }
        unsafe { *rc = io.b2 };
    }
    Ok(())
}
