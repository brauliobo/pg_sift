use crate::cd::dir_cov_pg::CSiftExtent;
use crate::cd::scan::{
    sift_col_delta_scan_part_map, sift_col_delta_scan_set_view, sift_rs_col_delta_scan_granule,
};
use crate::common::{INVALID_BLOCK_NUMBER, sift_crc32c};
use crate::f2::api_cache::sift_f2_gcache_get;
use crate::f2::blob::sift_rs_tbl_blob_release_ref;
use crate::f2::engines::{
    SiftRsF2PageFilterRowsArgs, sift_rs_f2_blob_slice_extents, sift_rs_f2_page_filter_rows,
};
use crate::f2::page_sample::{
    CSamplePartInfo, sift_rs_pg_push_row, sift_rs_tbl_f2_scan_page_emit,
    sift_rs_tbl_f2_scan_page_load, sift_rs_tbl_f2_scan_page_store, sift_rs_tbl_f2_scan_page_view,
};
use crate::f2::slot_fetch::{SiftRsF2SlotStoreArgs, sift_rs_f2_slot_store};
use crate::host::{
    new_gen_inner, sift_bulk_abort, sift_bulk_begin, sift_bulk_end, sift_bulk_extend,
    sift_bulk_page, sift_bulk_run_abort, sift_bulk_run_begin, sift_bulk_run_end,
    sift_bulk_run_fresh, sift_bulk_run_page, sift_bulk_run_write, sift_col_delta_part_map_hold_in,
    sift_f2_pin_unhold, sift_f2_tid_scan_view, sift_f2s3_chk_mcxt_create_try,
    sift_fsm_alloc_stream, sift_fsm_release_quiet, sift_page_init_part, sift_pdel_idx_free,
    sift_r3_gbuf_tids, sift_r3_mcxt_current, sift_r3_mcxt_switch, sift_r3_pin_granule_tids,
    sift_r3_pin_open, sift_r3_pin_tidx, tid_scan_open_res, tid_scan_visit_res,
};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::aux::scan_rel;
use crate::leaf::mvcc::{pending_index_head_res, vis_row_try};
use crate::leaf::{c_op, hold_pin_try, sift_f2_pg_gate, sift_f2_pg_point};
use crate::types::{
    CSiftF2GranuleBuf, CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry, CSiftPlanSnapshot,
    CSiftRowBuf, CSiftTblVis,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::c::sift_host_alloc;
use sift_pg_col::compress::{sift_colz_available, sift_colz_bound, sift_colz_compress};
const SIFT_F2_GATE_BITMAP_VIEW: c_int = 32;
const SIFT_COLTAG_WIDE_RAW: u8 = 253;
use crate::common::{
    SIFT_BLOB_FLAG_INLINE, SIFT_BLOB_FLAG_LZ4, SIFT_PAGE_HDR_SIZE, SIFT_TBL_BLOB_MAGIC,
    SIFT_TBL_WIDE_THRESHOLD,
};
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
use sift_pg_base::abi::consts_shared::SIFT_PT_DATA;
#[repr(C)]
struct BlobRefHdr {
    magic: u32,
    raw_len: u32,
    stored_len: u32,
    crc32c: u32,
    flags: u16,
    nextents: u16,
    pad: u32,
    page_gen: u64,
}
const _: () = assert!(size_of::<BlobRefHdr>() == 32);
struct WideVal {
    col: c_int,
    row: c_int,
    page_gen: u64,
    stored: *const u8,
    stored_len: u32,
    owned_buf: Option<Vec<u8>>,
    flags: u16,
    blob_ref: *mut u8,
}
struct SpillCtx {
    vals: Vec<WideVal>,
    next_gen: u64,
    npages: u64,
}
fn payload_pages(len: u32) -> u64 {
    (u64::from(len) + SIFT_PAGE_PAYLOAD as u64 - 1) / (SIFT_PAGE_PAYLOAD as u64)
}
unsafe extern "C" fn blob_cnt_cb(_rb: *const c_void, _c: c_int, _r: c_int, a: *mut c_void) {
    unsafe { *a.cast::<u32>() += 1 };
}
unsafe extern "C" fn blob_col_cb(rb_p: *const c_void, c: c_int, r: c_int, a: *mut c_void) {
    unsafe {
        let (ctx, rb) = (&mut *a.cast::<SpillCtx>(), &*rb_p.cast::<CSiftRowBuf>());
        let raw = (*(*rb.xpay.add(c as usize)).add(r as usize)).cast::<u8>();
        let rl = *(*rb.xplen.add(c as usize)).add(r as usize);
        let (mut stored, mut stored_len) = (raw, rl);
        let (mut owned_buf, mut flags) = (None, 0u16);
        if sift_colz_available(c_int::from(SIFT_CC_ALG_LZ4)) {
            let bd = sift_colz_bound(c_int::from(SIFT_CC_ALG_LZ4), rl as usize);
            if bd > 0 && bd <= MAX_ALLOC_SIZE {
                let mut buf = vec![0u8; bd];
                let n = sift_colz_compress(
                    c_int::from(SIFT_CC_ALG_LZ4),
                    0,
                    raw.cast(),
                    rl as usize,
                    buf.as_mut_ptr().cast(),
                    bd,
                );
                if n > 0 && n < (rl as usize / 8) * 7 {
                    buf.truncate(n);
                    stored = buf.as_ptr();
                    stored_len = n as u32;
                    flags |= SIFT_BLOB_FLAG_LZ4;
                    owned_buf = Some(buf);
                }
            }
        }
        let pg = ctx.next_gen;
        ctx.next_gen += 1;
        if stored_len > SIFT_TBL_WIDE_THRESHOLD {
            ctx.npages += payload_pages(stored_len);
        }
        ctx.vals.push(WideVal {
            col: c,
            row: r,
            page_gen: pg,
            stored,
            stored_len,
            owned_buf,
            flags,
            blob_ref: ptr::null_mut(),
        });
    }
}
fn alloc_blob_ref(rb: &CSiftRowBuf, v: &WideVal, fl: u16, ne: u16) -> Result<*mut u8, SiftError> {
    unsafe {
        let sz = size_of::<BlobRefHdr>()
            + usize::from(ne) * size_of::<CSiftExtent>()
            + if (fl & SIFT_BLOB_FLAG_INLINE) != 0 {
                v.stored_len as usize
            } else {
                0
            };
        let mut eb = SiftErrBuf::default();
        let ptr_r = sift_host_alloc(rb.cx, ptr::null_mut(), sz, 8, true, &mut eb);
        if ptr_r.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        let raw_len = *(*rb.xplen.add(v.col as usize)).add(v.row as usize);
        let crc = sift_crc32c(v.stored.cast(), v.stored_len as usize);
        *ptr_r.cast::<BlobRefHdr>() = BlobRefHdr {
            magic: SIFT_TBL_BLOB_MAGIC,
            raw_len,
            stored_len: v.stored_len,
            crc32c: crc,
            flags: fl,
            nextents: ne,
            pad: 0,
            page_gen: v.page_gen,
        };
        Ok(ptr_r.cast())
    }
}
fn visit_wide_raw(
    rb_p: *mut CSiftRowBuf,
    n: i32,
    visit: unsafe extern "C" fn(*const c_void, c_int, c_int, *mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        if !rb_p.is_null() {
            let rb = &*rb_p;
            if !rb.tag.is_null() {
                let r1 = n.min(rb.n);
                for c in 0..rb.ncols.max(0) as usize {
                    let is_child = !rb.parent.is_null() && *rb.parent.add(c) >= 0;
                    let tags = *rb.tag.add(c);
                    if is_child || tags.is_null() {
                        continue;
                    }
                    for r in 0..r1.max(0) as usize {
                        if *tags.add(r) == SIFT_COLTAG_WIDE_RAW {
                            visit(rb_p.cast(), c as c_int, r as c_int, arg);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn blob_spill_rows_try(
    rel: *mut HostRel,
    rb_p: *mut CSiftRowBuf,
) -> Result<(), SiftError> {
    unsafe {
        let rb = &mut *rb_p.cast::<CSiftRowBuf>();
        let mut nw = 0u32;
        visit_wide_raw(
            rb_p.cast(),
            rb.n,
            blob_cnt_cb,
            ptr::from_mut(&mut nw).cast(),
        )?;
        if nw == 0 {
            return Ok(());
        }
        let gen0 = new_gen_inner(rel, nw)?;
        let mut ctx = SpillCtx {
            vals: Vec::with_capacity(nw as usize),
            next_gen: gen0,
            npages: 0,
        };
        visit_wide_raw(
            rb_p.cast(),
            rb.n,
            blob_col_cb,
            ptr::from_mut(&mut ctx).cast(),
        )?;
        if ctx.npages > 0 {
            let mx = (ctx.npages / 1024) as usize + 32;
            let mut ext = vec![
                CSiftExtent {
                    start: 0,
                    nblocks: 0
                };
                mx
            ];
            let mut cut = vec![
                CSiftExtent {
                    start: 0,
                    nblocks: 0
                };
                mx
            ];
            let ne = sift_fsm_alloc_stream(rel, ctx.npages, ext.as_mut_ptr(), mx as c_int);
            let mut w_buf = [0u8; 256];
            sift_bulk_begin(w_buf.as_mut_ptr().cast(), rel);
            let mut run = ptr::null_mut();
            let spill_res = (|| -> Result<(), SiftError> {
                run = sift_bulk_run_begin(rel, ext.as_ptr(), ne)?;
                if run.is_null() {
                    sift_bulk_extend(rel, ext.as_ptr(), ne)?;
                }
                let (mut ei, mut off) = (0i32, 0u32);
                for v in &mut ctx.vals {
                    if v.stored_len <= SIFT_TBL_WIDE_THRESHOLD {
                        continue;
                    }
                    let need = payload_pages(v.stored_len);
                    let k = sift_rs_f2_blob_slice_extents(
                        &ext[..ne.max(0) as usize],
                        &mut ei,
                        &mut off,
                        u64::from(need),
                        &mut cut[..mx],
                    );
                    let refp = alloc_blob_ref(rb, v, v.flags, k as u16)?;
                    v.blob_ref = refp;
                    ptr::copy_nonoverlapping(
                        cut.as_ptr(),
                        refp.add(size_of::<BlobRefHdr>()).cast::<CSiftExtent>(),
                        k as usize,
                    );
                    let mut done = 0u64;
                    let total = u64::from(v.stored_len);
                    for e in cut.iter().take(k as usize) {
                        for b in 0..e.nblocks {
                            if done >= total {
                                break;
                            }
                            let blk = e.start + b;
                            let fr = !run.is_null() && sift_bulk_run_fresh(run.cast(), blk);
                            let pg = if fr {
                                sift_bulk_run_page(run.cast())?
                            } else {
                                sift_bulk_page(w_buf.as_mut_ptr().cast(), blk)?
                            };
                            let nn = (total - done).min(SIFT_PAGE_PAYLOAD as u64) as u32;
                            sift_page_init_part(pg, SIFT_PT_DATA as u32, v.page_gen, 0);
                            ptr::copy_nonoverlapping(
                                v.stored.add(done as usize),
                                pg.add(SIFT_PAGE_HDR_SIZE),
                                nn as usize,
                            );
                            *pg.byte_add(12).cast::<u16>() =
                                (SIFT_PAGE_HDR_SIZE + nn as usize) as u16;
                            if fr {
                                sift_bulk_run_write(run.cast(), blk, pg)?;
                            }
                            done += u64::from(nn);
                        }
                    }
                }
                sift_f2_pg_point(c"sift-table-blob-buffered".as_ptr());
                sift_bulk_end(w_buf.as_mut_ptr().cast())?;
                if !run.is_null() {
                    sift_bulk_run_end(run.cast())?;
                }
                Ok(())
            })();
            if let Err(e) = spill_res {
                sift_bulk_abort(w_buf.as_mut_ptr().cast(), 0);
                if !run.is_null() {
                    sift_bulk_run_abort(run.cast());
                }
                sift_fsm_release_quiet(rel, ext.as_ptr(), ne, 0);
                return Err(e);
            }
        }
        for v in &mut ctx.vals {
            if v.stored_len <= SIFT_TBL_WIDE_THRESHOLD {
                let refp = alloc_blob_ref(rb, v, v.flags | SIFT_BLOB_FLAG_INLINE, 0)?;
                v.blob_ref = refp;
                ptr::copy_nonoverlapping(
                    v.stored,
                    refp.add(size_of::<BlobRefHdr>()),
                    v.stored_len as usize,
                );
            }
            let hdr = &*v.blob_ref.cast::<BlobRefHdr>();
            let rsz = size_of::<BlobRefHdr>()
                + usize::from(hdr.nextents) * size_of::<CSiftExtent>()
                + if (hdr.flags & SIFT_BLOB_FLAG_INLINE) != 0 {
                    hdr.stored_len as usize
                } else {
                    0
                };
            *(*rb.xpay.add(v.col as usize)).add(v.row as usize) = v.blob_ref.cast();
            *(*rb.xplen.add(v.col as usize)).add(v.row as usize) = rsz as u32;
            *(*rb.tag.add(v.col as usize)).add(v.row as usize) = SIFT_COLTAG_WIDE_BLOB;
            drop(v.owned_buf.take());
        }
        Ok(())
    }
}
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
struct GranuleHdrPrefix {
    _pad: [u8; 4],
    nrows: u16,
    nchunks: u16,
}
pub unsafe fn blob_reclaim_visit_try(
    rel: *mut HostRel,
    v: *const GranuleViewPrefix,
    dm: *const u64,
    relv: *mut crate::leaf::CExtVec,
) -> Result<(), SiftError> {
    let hdr = unsafe { &*(*v.cast::<GranuleViewPrefix>()).hdr };
    let mut x = ReclaimCtx {
        rel,
        mask: dm,
        relv,
        err: None,
    };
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
#[derive(Debug)]
pub struct PgOpenStateTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub scan: *mut sift_abi::HostScan,
    pub st: *mut crate::types::CSiftF2Store,
    pub d: *mut c_void,
    pub par: *mut c_void,
    pub ro: &'a0 mut *mut HostRel,
    pub oo: &'a1 mut *mut c_void,
    pub tso: &'a2 mut *mut c_void,
    pub pcx: &'a3 mut *mut sift_abi::HostMemCtx,
}
pub unsafe fn pg_open_state_try(
    PgOpenStateTryArgs {
        scan,
        st,
        d,
        par,
        ro,
        oo,
        tso,
        pcx,
    }: PgOpenStateTryArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let rel = unsafe { scan_rel(scan) };
    let old = unsafe { sift_r3_mcxt_switch(par.cast()) };
    let mut ow = ptr::null_mut();
    let res = (|| -> Result<(*mut c_void, *mut c_void), SiftError> {
        unsafe {
            sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(
                c"sift f2 tid scan".as_ptr(),
                &mut ow
            ))
        }?;
        let ts = unsafe { tid_scan_open_res(rel.cast(), st, ow)? };
        let cx = crate::leaf::alloc_mcxt(ow, c"sift f2 page patches")?;
        unsafe {
            sift_col_delta_scan_set_view(d.cast(), sift_f2_tid_scan_view(ts.cast()).cast());
            sift_f2_pg_gate(SIFT_F2_GATE_BITMAP_VIEW);
        }
        Ok((ts.cast(), cx))
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    let (ts, cx) = res?;
    *ro = rel.cast();
    *oo = ow.cast();
    *tso = ts;
    *pcx = cx.cast();
    Ok(())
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
    unsafe {
        let pl = &mut *arg.cast::<PageLoadCtx>();
        let res = (|| -> Result<(), SiftError> {
            let mut tids = ptr::null();
            sift_r3_gbuf_tids(gb.cast(), &mut tids)?;
            let g = &*gb;
            let mut gm = ptr::null();
            sift_rs_col_delta_scan_granule(
                pl.delta.cast(),
                e.cast(),
                g.pin.cast(),
                g.granule_id,
                &mut gm,
            )?;
            let pm = sift_col_delta_scan_part_map(pl.delta.cast());
            let pid = (*e).part_id;
            if *pl.pdel_part != pid {
                let o = sift_r3_mcxt_switch(pl.owner.cast());
                let r = (|| -> Result<(), SiftError> {
                    sift_pdel_idx_free(*pl.pdel);
                    let nx = pending_index_head_res(pl.rel, pid, (*t).pd_head, (*pl.vis).snap)?;
                    *pl.pdel = nx;
                    *pl.pdel_part = pid;
                    Ok(())
                })();
                sift_r3_mcxt_switch(o);
                r?;
            }
            if !gm.is_null() {
                sift_col_delta_part_map_hold_in(pl.patch_cx, pm.cast());
            }
            let tids_sorted = *gb.byte_add(344).cast::<bool>();
            let mut rows = vec![0u16; SIFT_GRANULE_ROWS];
            let mut offs = vec![0u16; SIFT_GRANULE_ROWS];
            let nh = sift_rs_f2_page_filter_rows(SiftRsF2PageFilterRowsArgs {
                tids,
                nrows: g.nrows,
                tids_sorted,
                vb: pl.vb,
                offs: pl.offs,
                no: pl.no,
                rows_out: rows.as_mut_ptr(),
                offs_out: offs.as_mut_ptr(),
            });
            for i in 0..nh.max(0) as usize {
                let mut ok = false;
                vis_row_try(
                    pl.vis.cast(),
                    gb.cast(),
                    rows[i],
                    *pl.pdel,
                    ptr::null(),
                    &mut ok,
                )?;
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
}
#[derive(Debug)]
pub struct PgLoadVisitTryArgs<'a0, 'a1> {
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
    PgLoadVisitTryArgs {
        pg,
        rel,
        vis,
        delta,
        ts,
        ow,
        pcx,
        pdel,
        pp,
        vb,
        offs,
        no,
    }: PgLoadVisitTryArgs<'_, '_>,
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
#[derive(Debug)]
pub struct PgEmitTryArgs {
    pub slot: *mut sift_abi::HostSlot,
    pub rel: *mut HostRel,
    pub st: *mut crate::types::CSiftF2Store,
    pub gb: *mut c_void,
    pub row: u16,
    pub pm: *mut c_void,
    pub gm: *const c_void,
    pub rcx: *mut sift_abi::HostMemCtx,
}
pub unsafe fn pg_emit_try(
    PgEmitTryArgs {
        slot,
        rel,
        st,
        gb,
        row,
        pm,
        gm,
        rcx,
    }: PgEmitTryArgs,
) -> Result<(), SiftError> {
    unsafe {
        crate::host::pg_mcxt_reset(rcx);
        sift_rs_f2_slot_store(SiftRsF2SlotStoreArgs {
            slot,
            rel,
            store: st,
            gb,
            row,
            map: pm,
            gm,
            rowcx: rcx,
            frames: ptr::null_mut(),
        })?;
        Ok(())
    }
}
pub unsafe fn pg_clear_slot(slot: *mut sift_abi::HostSlot) {
    let _ = c_op(
        28,
        &mut CSiftF2PgIo {
            p1: slot.cast(),
            ..Default::default()
        },
    );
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
            let p = sift_host_alloc(
                cur,
                ptr::null_mut(),
                tot * size_of::<CSamplePartInfo>(),
                8,
                false,
                &mut eb,
            );
            if p.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            let mut at = 0usize;
            for (i, pl) in
                sift_pg_base::guard::opt_slice(v.partlists, v.npartitions.max(0) as usize)
                    .iter()
                    .enumerate()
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
pub struct SmpSparsePartTryArgs {
    pub rel: *mut HostRel,
    pub store: *mut crate::types::CSiftF2Store,
    pub pid: u32,
    pub d: *const c_void,
    pub flo: u32,
    pub fhi: u32,
    pub ctx: *mut c_void,
    pub push_fn: unsafe fn(*mut c_void, u32, u32) -> bool,
}
impl core::fmt::Debug for SmpSparsePartTryArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SmpSparsePartTryArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn smp_sparse_part_try(
    SmpSparsePartTryArgs {
        rel,
        store,
        pid,
        d,
        flo,
        fhi,
        ctx,
        push_fn,
    }: SmpSparsePartTryArgs,
) -> Result<(), SiftError> {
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
        let ng = unsafe { (*pin.part).hdr.ngranules };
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
pub unsafe fn smp_next_block_try(
    ss: *mut c_void,
    nb: u32,
    hcb: &mut bool,
    po: &mut u32,
) -> Result<(), SiftError> {
    let mut io = CSiftF2PgIo {
        p1: ss,
        a: nb,
        b0: true,
        ..Default::default()
    };
    c_op(29, &mut io)?;
    *hcb = io.b1;
    *po = io.a;
    Ok(())
}
pub unsafe fn smp_next_tuple_try(
    ss: *mut c_void,
    blk: u32,
    mx: u16,
    oo: &mut u16,
) -> Result<(), SiftError> {
    let mut io = CSiftF2PgIo {
        p1: ss,
        a: blk,
        b: u32::from(mx),
        b0: false,
        ..Default::default()
    };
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
        let mut io = CSiftF2PgIo {
            p1: scan.cast(),
            p2: offs.as_mut_ptr().cast(),
            ..Default::default()
        };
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
