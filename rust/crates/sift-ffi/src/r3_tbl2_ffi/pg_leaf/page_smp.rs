//! Direct Rust replacement for blob spill/reclaim and page/sample/bitmap
//! sections of `src/host_pg/table_f2_ddl_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2_fsm_manifest_ffi::f2_rt_bulk::{
    sift_bulk_abort, sift_bulk_begin, sift_bulk_end, sift_bulk_extend, sift_bulk_page,
    sift_bulk_run_abort, sift_bulk_run_begin, sift_bulk_run_end, sift_bulk_run_fresh,
    sift_bulk_run_page, sift_bulk_run_write,
};
use crate::f2_fsm_manifest_ffi::f2_rt_io_meta::sift_page_init_part;
use crate::f2_fsm_manifest_ffi::fsm_rt_core::sift_fsm_alloc_stream;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::new_gen_inner;
use crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try;
use crate::f2_storage::store::types_scan::{CSiftF2GranuleBuf, CSiftTblVis};
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2d_storage_ffi::f2_cache_ffi::CSiftPlanSnapshot;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::sift_f2_tid_scan_view;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::{tid_scan_open_res, tid_scan_visit_res};
use crate::f2d_storage_ffi::f2_tail_ffi::prims::sift_f2s3_chk_mcxt_create_try;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_col_ffi::compress::{sift_colz_available, sift_colz_bound, sift_colz_compress};
use crate::r3_f2_fm_ffi::fm_entry_ffi::sift_col_delta_part_map_hold_in;
use crate::r3_f2_fm_ffi::fsm_release_guard::sift_fsm_release_quiet;
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_free;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::{
    sift_r3_gbuf_tids, sift_r3_pin_granule_tids, sift_r3_pin_tidx,
};
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_r3_pin_open;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_tbl2_ffi::INVALID_BLOCK_NUMBER;
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftExtent;
use crate::r3_tbl2_ffi::cd_scan::{
    sift_col_delta_scan_part_map, sift_col_delta_scan_set_view, sift_rs_col_delta_scan_granule,
};
use crate::r3_tbl2_ffi::pg_leaf::aux::scan_rel;
use crate::r3_tbl2_ffi::pg_leaf::mvcc::{pending_index_head_res, vis_row_try};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, c_op, hold_pin_try, sift_f2_pg_gate, sift_f2_pg_gc_op_try,
    sift_f2_pg_hold_res_try, sift_f2_pg_point, sift_f2_pg_ser_op_try,
};
use crate::r3_tbl2_ffi::tbl_blob::sift_rs_tbl_blob_release_ref;
use crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_f2_gcache_get;
use crate::r3_tbl2_ffi::tbl_f2_engines::{
    sift_rs_f2_blob_slice_extents, sift_rs_f2_page_filter_rows, sift_rs_f2_sample_granule_dense,
};
use crate::r3_tbl2_ffi::tbl_page_sample::{
    CSamplePartInfo, sift_rs_pg_push_row, sift_rs_tbl_f2_scan_page_emit,
    sift_rs_tbl_f2_scan_page_load, sift_rs_tbl_f2_scan_page_store, sift_rs_tbl_f2_scan_page_view,
};
use crate::r3_tbl2_ffi::tbl_slot_fetch::sift_rs_f2_slot_store;

const SIFT_F2_GATE_BITMAP_VIEW: c_int = 32;
const SIFT_COLTAG_WIDE_RAW: u8 = 253;
const SIFT_TBL_WIDE_THRESHOLD: u32 = 4096;
const SIFT_TBL_BLOB_MAGIC: u32 = 0x424C_4F42;
const SIFT_BLOB_FLAG_LZ4: u16 = 1 << 0;
const SIFT_BLOB_FLAG_INLINE: u16 = 1 << 1;
const SIFT_PT_DATA: c_int = 4;
const SIFT_PAGE_HDR_SIZE: usize = 24;
const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;

unsafe extern "C" {
    fn sift_crc32c(data: *const c_void, len: usize) -> u32;
    fn sift_f2_pin_unhold(pin: *mut c_void);
}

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
    let ctx = unsafe { &mut *a.cast::<SpillCtx>() };
    let rb = unsafe { &*rb_p.cast::<CSiftRowBuf>() };
    let raw = unsafe { *(*rb.xpay.add(c as usize)).add(r as usize) }.cast::<u8>();
    let rl = unsafe { *(*rb.xplen.add(c as usize)).add(r as usize) };
    let mut stored = raw;
    let mut stored_len = rl;
    let mut owned_buf = None;
    let mut flags = 0u16;
    if sift_colz_available(c_int::from(SIFT_CC_ALG_LZ4)) {
        let bd = sift_colz_bound(c_int::from(SIFT_CC_ALG_LZ4), rl as usize);
        if bd > 0 && bd <= MAX_ALLOC_SIZE {
            let mut buf = vec![0u8; bd];
            let n = unsafe {
                sift_colz_compress(
                    c_int::from(SIFT_CC_ALG_LZ4),
                    0,
                    raw.cast(),
                    rl as usize,
                    buf.as_mut_ptr().cast(),
                    bd,
                )
            };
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

fn alloc_blob_ref(rb: &CSiftRowBuf, v: &WideVal, fl: u16, ne: u16) -> Result<*mut u8, SiftError> {
    let sz = size_of::<BlobRefHdr>()
        + usize::from(ne) * size_of::<CSiftExtent>()
        + if (fl & SIFT_BLOB_FLAG_INLINE) != 0 {
            v.stored_len as usize
        } else {
            0
        };
    let mut eb = SiftErrBuf::zeroed();
    let ptr_r = unsafe { sift_host_alloc(rb.cx.cast(), ptr::null_mut(), sz, 8, true, &mut eb) };
    if ptr_r.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    let raw_len = unsafe { *(*rb.xplen.add(v.col as usize)).add(v.row as usize) };
    let crc = unsafe { sift_crc32c(v.stored.cast(), v.stored_len as usize) };
    unsafe {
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
    }
    Ok(ptr_r.cast())
}

fn visit_wide_raw(
    rb_p: *mut c_void,
    n: i32,
    visit: unsafe extern "C" fn(*const c_void, c_int, c_int, *mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    if !rb_p.is_null() {
        let rb = unsafe { &*rb_p.cast::<CSiftRowBuf>() };
        if !rb.tag.is_null() {
            let r1 = n.min(rb.n);
            for c in 0..rb.ncols.max(0) as usize {
                let is_child = !rb.parent.is_null() && unsafe { *rb.parent.add(c) } >= 0;
                let tags = unsafe { *rb.tag.add(c) };
                if is_child || tags.is_null() {
                    continue;
                }
                for r in 0..r1.max(0) as usize {
                    if unsafe { *tags.add(r) } == SIFT_COLTAG_WIDE_RAW {
                        unsafe { visit(rb_p.cast(), c as c_int, r as c_int, arg) };
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) unsafe fn blob_spill_rows_try(
    rel: *mut c_void,
    rb_p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rb = unsafe { &mut *rb_p.cast::<CSiftRowBuf>() };
        let mut nw = 0u32;
        visit_wide_raw(rb_p, rb.n, blob_cnt_cb, ptr::from_mut(&mut nw).cast())?;
        if nw == 0 {
            return Ok(());
        }
        let gen0 = new_gen_inner(rel, nw)?;
        let mut ctx = SpillCtx {
            vals: Vec::with_capacity(nw as usize),
            next_gen: gen0,
            npages: 0,
        };
        visit_wide_raw(rb_p, rb.n, blob_col_cb, ptr::from_mut(&mut ctx).cast())?;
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
            let ne = unsafe {
                sift_fsm_alloc_stream(rel, ctx.npages, ext.as_mut_ptr().cast(), mx as c_int)
            };
            let mut w_buf = [0u8; 256];
            unsafe { sift_bulk_begin(w_buf.as_mut_ptr().cast(), rel) };
            let run = unsafe { sift_bulk_run_begin(rel, ext.as_ptr().cast(), ne) };
            let spill_res = (|| -> Result<(), SiftError> {
                if run.is_null() {
                    unsafe { sift_bulk_extend(rel, ext.as_ptr().cast(), ne) };
                }
                let (mut ei, mut off) = (0i32, 0u32);
                for v in &mut ctx.vals {
                    if v.stored_len <= SIFT_TBL_WIDE_THRESHOLD {
                        continue;
                    }
                    let need = payload_pages(v.stored_len);
                    let k = unsafe {
                        sift_rs_f2_blob_slice_extents(
                            ext.as_ptr().cast(),
                            ne,
                            &mut ei,
                            &mut off,
                            u64::from(need),
                            cut.as_mut_ptr().cast(),
                            mx as c_int,
                        )
                    };
                    let refp = alloc_blob_ref(rb, v, v.flags, k as u16)?;
                    v.blob_ref = refp;
                    unsafe {
                        ptr::copy_nonoverlapping(
                            cut.as_ptr(),
                            refp.add(size_of::<BlobRefHdr>()).cast::<CSiftExtent>(),
                            k as usize,
                        );
                    }
                    let mut done = 0u64;
                    let total = u64::from(v.stored_len);
                    for e in cut.iter().take(k as usize) {
                        for b in 0..e.nblocks {
                            if done >= total {
                                break;
                            }
                            let blk = e.start + b;
                            let fr = !run.is_null() && unsafe { sift_bulk_run_fresh(run, blk) };
                            let pg = if fr {
                                unsafe { sift_bulk_run_page(run) }
                            } else {
                                unsafe { sift_bulk_page(w_buf.as_mut_ptr().cast(), blk) }
                            };
                            let nn = (total - done).min(SIFT_PAGE_PAYLOAD as u64) as u32;
                            unsafe {
                                sift_page_init_part(pg.cast(), SIFT_PT_DATA as u32, v.page_gen, 0);
                                ptr::copy_nonoverlapping(
                                    v.stored.add(done as usize),
                                    pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE),
                                    nn as usize,
                                );
                                *pg.cast::<u8>().add(12).cast::<u16>() =
                                    (SIFT_PAGE_HDR_SIZE + nn as usize) as u16;
                                if fr {
                                    sift_bulk_run_write(run, blk, pg);
                                }
                            }
                            done += u64::from(nn);
                        }
                    }
                }
                unsafe {
                    sift_f2_pg_point(c"sift-table-blob-buffered".as_ptr());
                    sift_bulk_end(w_buf.as_mut_ptr().cast());
                    if !run.is_null() {
                        sift_bulk_run_end(run);
                    }
                }
                Ok(())
            })();
            if let Err(e) = spill_res {
                unsafe {
                    sift_bulk_abort(w_buf.as_mut_ptr().cast(), 0);
                    if !run.is_null() {
                        sift_bulk_run_abort(run);
                    }
                    sift_fsm_release_quiet(rel, ext.as_ptr().cast(), ne, 0);
                }
                return Err(e);
            }
        }
        for v in &mut ctx.vals {
            if v.stored_len <= SIFT_TBL_WIDE_THRESHOLD {
                let refp = alloc_blob_ref(rb, v, v.flags | SIFT_BLOB_FLAG_INLINE, 0)?;
                v.blob_ref = refp;
                unsafe {
                    ptr::copy_nonoverlapping(
                        v.stored,
                        refp.add(size_of::<BlobRefHdr>()),
                        v.stored_len as usize,
                    );
                }
            }
            let hdr = unsafe { &*v.blob_ref.cast::<BlobRefHdr>() };
            let rsz = size_of::<BlobRefHdr>()
                + usize::from(hdr.nextents) * size_of::<CSiftExtent>()
                + if (hdr.flags & SIFT_BLOB_FLAG_INLINE) != 0 {
                    hdr.stored_len as usize
                } else {
                    0
                };
            unsafe {
                *(*rb.xpay.add(v.col as usize)).add(v.row as usize) = v.blob_ref.cast();
                *(*rb.xplen.add(v.col as usize)).add(v.row as usize) = rsz as u32;
                *(*rb.tag.add(v.col as usize)).add(v.row as usize) = SIFT_COLTAG_WIDE_BLOB;
            }
            drop(v.owned_buf.take());
        }
        Ok(())
    })
}

struct ReclaimCtx {
    rel: *mut c_void,
    mask: *const u64,
    relv: *mut c_void,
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
    let x = unsafe { &mut *a.cast::<ReclaimCtx>() };
    let r = usize::from(row);
    if (unsafe { *x.mask.add(r / 64) } & (1u64 << (r % 64))) != 0 {
        if let Err(e) =
            host_try(|eb| unsafe { sift_rs_tbl_blob_release_ref(x.rel, b, l, x.relv, eb) })
        {
            x.err = Some(e);
            return true;
        }
    }
    false
}

#[repr(C)]
struct GranuleViewPrefix {
    hdr: *const GranuleHdrPrefix,
}
#[repr(C)]
struct GranuleHdrPrefix {
    _pad: [u8; 4],
    nrows: u16,
    nchunks: u16,
}

pub(crate) unsafe fn blob_reclaim_visit_try(
    rel: *mut c_void,
    v: *const c_void,
    dm: *const u64,
    relv: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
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
                cp0: v,
                cp1: blob_reclaim_cb as *const c_void,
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
    })
}

/* ---- Page & Sample scan helpers ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_open_state_try(
    scan: *mut c_void,
    st: *mut c_void,
    d: *mut c_void,
    par: *mut c_void,
    ro: *mut *mut c_void,
    oo: *mut *mut c_void,
    tso: *mut *mut c_void,
    pcx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = unsafe { scan_rel(scan) };
        let old = unsafe { sift_r3_mcxt_switch(par) };
        let mut ow = ptr::null_mut();
        let res = (|| -> Result<(*mut c_void, *mut c_void), SiftError> {
            host_try(|eb| unsafe {
                sift_f2s3_chk_mcxt_create_try(c"sift f2 tid scan".as_ptr(), &mut ow, eb)
            })?;
            let ts = unsafe { tid_scan_open_res(rel, st, ow)? };
            let cx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(ow, c"sift f2 page patches")?;
            unsafe {
                sift_col_delta_scan_set_view(d.cast(), sift_f2_tid_scan_view(ts.cast()));
                sift_f2_pg_gate(SIFT_F2_GATE_BITMAP_VIEW);
            }
            Ok((ts.cast(), cx))
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        let (ts, cx) = res?;
        unsafe {
            *ro = rel;
            *oo = ow;
            *tso = ts;
            *pcx = cx;
        }
        Ok(())
    })
}

struct PageLoadCtx {
    pg: *mut c_void,
    rel: *mut c_void,
    vis: *mut CSiftTblVis,
    delta: *mut c_void,
    owner: *mut c_void,
    patch_cx: *mut c_void,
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
    let pl = unsafe { &mut *arg.cast::<PageLoadCtx>() };
    let res = (|| -> Result<(), SiftError> {
        let mut tids: *const u64 = ptr::null();
        host_try(|eb| unsafe { sift_r3_gbuf_tids(gb.cast(), &mut tids, eb) })?;
        let g = unsafe { &*gb };
        let mut gm: *const c_void = ptr::null();
        host_try(|eb| unsafe {
            sift_rs_col_delta_scan_granule(
                pl.delta.cast(),
                e.cast(),
                g.pin.cast(),
                g.granule_id,
                &mut gm,
                eb,
            )
        })?;
        let pm = unsafe { sift_col_delta_scan_part_map(pl.delta.cast()) };
        let pid = unsafe { (*e).part_id };
        if unsafe { *pl.pdel_part } != pid {
            let o = unsafe { sift_r3_mcxt_switch(pl.owner) };
            let r = (|| -> Result<(), SiftError> {
                unsafe { sift_pdel_idx_free((*pl.pdel).cast()) };
                let nx =
                    unsafe { pending_index_head_res(pl.rel, pid, (*t).pd_head, (*pl.vis).snap)? };
                unsafe {
                    *pl.pdel = nx;
                    *pl.pdel_part = pid;
                }
                Ok(())
            })();
            unsafe { sift_r3_mcxt_switch(o) };
            r?;
        }
        if !gm.is_null() {
            unsafe { sift_col_delta_part_map_hold_in(pl.patch_cx.cast(), pm.cast()) };
        }
        let tids_sorted = unsafe { *gb.cast::<u8>().add(344).cast::<bool>() };
        let mut rows = vec![0u16; SIFT_GRANULE_ROWS];
        let mut offs = vec![0u16; SIFT_GRANULE_ROWS];
        let nh = unsafe {
            sift_rs_f2_page_filter_rows(
                tids,
                g.nrows,
                tids_sorted,
                pl.vb,
                pl.offs,
                pl.no,
                rows.as_mut_ptr(),
                offs.as_mut_ptr(),
            )
        };
        for i in 0..nh.max(0) as usize {
            let mut ok = false;
            host_try(|eb| unsafe {
                vis_row_try(
                    pl.vis.cast(),
                    gb.cast(),
                    rows[i],
                    *pl.pdel,
                    ptr::null(),
                    &mut ok,
                    eb,
                )
            })?;
            if ok {
                let mut held = ptr::null_mut();
                host_try(|eb| unsafe { sift_f2_pg_hold_res_try(2, gb.cast(), &mut held, eb) })?;
                unsafe { sift_rs_pg_push_row(pl.pg, offs[i], rows[i], held, pm, gm) };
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_load_visit_try(
    pg: *mut c_void,
    rel: *mut c_void,
    vis: *mut c_void,
    delta: *mut c_void,
    ts: *mut c_void,
    ow: *mut c_void,
    pcx: *mut c_void,
    pdel: *mut *mut c_void,
    pp: *mut u64,
    vb: u32,
    offs: *const u16,
    no: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &mut *vis.cast::<CSiftTblVis>() };
        let mut pl = PageLoadCtx {
            pg,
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
        host_try(|eb| unsafe { sift_f2_pg_ser_op_try(rel, vr.snap, lo, 3, ptr::null_mut(), eb) })?;
        unsafe {
            tid_scan_visit_res(
                &*ts.cast(),
                lo,
                lo | 0xFFFF,
                sift_f2_gcache_get as *const c_void,
                pg_visit_cb as *const c_void,
                ptr::from_mut(&mut pl).cast(),
            )?;
        }
        if let Some(e) = pl.err {
            return Err(e);
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_emit_try(
    slot: *mut c_void,
    rel: *mut c_void,
    st: *mut c_void,
    gb: *mut c_void,
    row: u16,
    pm: *mut c_void,
    gm: *const c_void,
    rcx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { crate::r3_f2_pc_ffi::pg_mcxt_reset(rcx) };
        host_try(|eb| unsafe {
            sift_rs_f2_slot_store(slot, rel, st, gb, row, pm, gm, rcx, ptr::null_mut(), eb)
        })?;
        Ok(())
    })
}

pub(crate) unsafe fn pg_clear_slot(slot: *mut c_void) {
    let _ = c_op(
        28,
        &mut CSiftF2PgIo {
            p1: slot,
            ..Default::default()
        },
    );
}

pub(crate) unsafe fn pg_nvblocks_try(
    rel: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut m = SiftColMetaPageData::default();
        host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut m, eb) })?;
        unsafe { *out = m.next_vblock };
        Ok(())
    })
}

pub(crate) unsafe fn smp_collect_parts_try(
    scan: *mut c_void,
    ro: *mut *mut c_void,
    so: *mut *mut c_void,
    po: *mut *mut CSamplePartInfo,
    np: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ow = ptr::null_mut();
        let mut v_ptr: *const c_void = ptr::null();
        host_try(|eb| unsafe { sift_rs_tbl_f2_scan_page_view(scan, &mut ow, &mut v_ptr, eb) })?;
        let v = unsafe { &*v_ptr.cast::<CSiftPlanSnapshot>() };
        let mut tot = 0usize;
        for i in 0..v.npartitions.max(0) as usize {
            tot += unsafe { (*v.partlists.add(i)).nparts }.max(0) as usize;
        }
        let arr = if tot > 0 {
            let cur = unsafe { sift_r3_mcxt_current() };
            let mut eb = SiftErrBuf::zeroed();
            let p = unsafe {
                sift_host_alloc(
                    cur.cast(),
                    ptr::null_mut(),
                    tot * size_of::<CSamplePartInfo>(),
                    8,
                    false,
                    &mut eb,
                )
            };
            if p.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            let mut at = 0usize;
            for i in 0..v.npartitions.max(0) as usize {
                let pl = unsafe { &*v.partlists.add(i) };
                let pid = unsafe { (*v.partitions.add(i)).part_id as u32 };
                for j in 0..pl.nparts.max(0) as usize {
                    let d = unsafe { &*pl.parts.add(j) };
                    unsafe {
                        *p.cast::<CSamplePartInfo>().add(at) = CSamplePartInfo {
                            part_id: pid,
                            part_ptr: ptr::from_ref(d).cast(),
                            nrows: d.nrows,
                            tid_min: d.tid_min,
                            tid_max: d.tid_max,
                        };
                    }
                    at += 1;
                }
            }
            p.cast()
        } else {
            ptr::null_mut()
        };
        let mut st_ptr = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_tbl_f2_scan_page_store(scan, &mut st_ptr, eb) })?;
        unsafe {
            *ro = scan_rel(scan);
            *so = st_ptr;
            *po = arr;
            *np = tot as c_int;
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn smp_sparse_part_try(
    rel: *mut c_void,
    store: *mut c_void,
    pid: u32,
    d: *const c_void,
    flo: u32,
    fhi: u32,
    ctx: *mut c_void,
    push_fn: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut pin_raw = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_pin_open(rel, store, d.cast(), pid, true, &mut pin_raw, eb)
        })?;
        let pin_held = hold_pin_try(pin_raw)?;
        let res = (|| -> Result<(), SiftError> {
            let mut tidx_raw: *const c_void = ptr::null();
            host_try(|eb| unsafe { sift_r3_pin_tidx(rel, pin_held, &mut tidx_raw, eb) })?;
            if tidx_raw.is_null() {
                let _ = unsafe { push_fn(ctx, flo, fhi) };
                return Ok(());
            }
            let tidx = tidx_raw.cast::<CSiftTidIndexEntry>();
            let pin = unsafe { &*pin_held.cast::<CSiftF2PartPin>() };
            let ng = unsafe { (*pin.part).hdr.ngranules };
            let gdir = pin.gdir.cast::<CGranuleDesc>();
            let mut tids = Vec::new();
            for g in 0..ng {
                host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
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
                if sift_rs_f2_sample_granule_dense(glo, ghi, nr) {
                    if unsafe { push_fn(ctx, glo as u32, ghi as u32) } {
                        let _ = unsafe { push_fn(ctx, flo, fhi) };
                        break;
                    }
                    continue;
                }
                if tids.is_empty() {
                    tids.resize(SIFT_GRANULE_ROWS, 0u64);
                }
                host_try(|eb| unsafe {
                    sift_r3_pin_granule_tids(rel, pin_held, g, tids.as_mut_ptr(), eb)
                })?;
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
        unsafe { sift_f2_pin_unhold(pin_held) };
        let _ = sift_host_free;
        res
    })
}

pub(crate) unsafe fn smp_next_block_try(
    ss: *mut c_void,
    nb: u32,
    hcb: *mut bool,
    po: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut io = CSiftF2PgIo {
            p1: ss,
            a: nb,
            b0: true,
            ..Default::default()
        };
        c_op(29, &mut io)?;
        unsafe {
            *hcb = io.b1;
            *po = io.a;
        }
        Ok(())
    })
}

pub(crate) unsafe fn smp_next_tuple_try(
    ss: *mut c_void,
    blk: u32,
    mx: u16,
    oo: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut io = CSiftF2PgIo {
            p1: ss,
            a: blk,
            b: u32::from(mx),
            b0: false,
            ..Default::default()
        };
        c_op(29, &mut io)?;
        unsafe { *oo = io.a as u16 };
        Ok(())
    })
}

pub(crate) unsafe fn smp_bitmap_next_try(
    scan: *mut c_void,
    slot: *mut c_void,
    rc: *mut bool,
    lp: *mut u64,
    ep: *mut u64,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { *found = false };
        let mut offs = [0u16; 291];
        loop {
            let mut emitted = false;
            host_try(|eb| unsafe { sift_rs_tbl_f2_scan_page_emit(scan, slot, &mut emitted, eb) })?;
            if emitted {
                unsafe { *found = true };
                break;
            }
            let mut io = CSiftF2PgIo {
                p1: scan,
                p2: offs.as_mut_ptr().cast(),
                ..Default::default()
            };
            c_op(30, &mut io)?;
            if !io.b0 {
                break;
            }
            host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
            if io.b1 {
                host_try(|eb| unsafe {
                    sift_rs_tbl_f2_scan_page_load(scan, io.a, ptr::null(), -1, eb)
                })?;
                unsafe { *lp += 1 };
            } else {
                host_try(|eb| unsafe {
                    sift_rs_tbl_f2_scan_page_load(scan, io.a, offs.as_ptr(), io.b as c_int, eb)
                })?;
                unsafe { *ep += 1 };
            }
            unsafe { *rc = io.b2 };
        }
        Ok(())
    })
}
