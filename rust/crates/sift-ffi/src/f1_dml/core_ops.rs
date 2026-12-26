//! Pure Rust Format 1 core write-buffer management, directory refresh, overflow
//! row I/O, row append, and row fetch (replacing `table_f1_core_pg.c`).

use crate::abi::consts::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, EXCLUSIVE_LOCK};
use crate::f1_dml::common::{OVF_PAYLOAD, REL_TGT_BLK, active_lock_reload_dir, active_unlock};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::f1_dml::c_prims::{
    UnlockReleaseBuffer, dir_off, f1_buf, f1_stor_a, f1_stor_b, f1_xact, ptr_at, rd_at, rel_off,
    sift_dir_version, sift_key_from_tid, sift_key_to_tid, wr_at,
};
use crate::f1_dml::core_orch::{sift_tbl_page_rec, tbl_rel_impl};
#[cfg(feature = "testing")]
use crate::f1_dml::leaf::{BLCKSZ, SIFT_TBL_WBUF_MIN_KB};
use crate::f1_dml::leaf::{
    CSiftTblRec, CSiftTblSeg, Q_F1_DIR_FIELDS, Q_F1_GUC_VAL, SIFT_COL_FORMAT_WIDE_ROWS,
    SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER, SIFT_SEG_IMMUTABLE, SIFT_SEG_WBUF_OPEN, SIFT_TBL_MAX_OFF,
    SIFT_TBL_MAX_WBUF_PAGES, SIFT_TBL_META_FLAG, SIFT_TBL_OPT_BACKPRESSURE,
    SIFT_TBL_OPT_INLINE_PROMOTE, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT, SIFT_TBL_PAGE_OVFDATA,
    SIFT_TBL_PAGE_SEALED, SIFT_TBL_PAGE_TAIL, SIFT_TBL_REC_OVF, SIFT_TBL_ROOM_STEPS,
    SIFT_TBL_SEG_WBUF, SIFT_TBL_SETTLE_STEPS, SIFT_TBL_VBLOCKS_SB, SIFT_TBL_WBUF_MAGIC, key_tid,
};
use crate::f1_dml::load_ring::{CDirChange, SIFT_ACTIVE_LOCK_BLKNO};
use crate::f1_dml::maint_orch::settle_rs;
use crate::f1_dml::table::{sift_rs_f1_match_wbuf_gens, sift_rs_f1_plan_append_rec};
use crate::f1_dml::vac_exec::{auto_defrag_tick_rs, settle_async_rs};
use crate::flip7_core_root::col_dictcache_api::sift_cdict_retire;
use crate::r3_core_ffi::errctx_extlock::sift_extension_unlock;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::core_lane::{
    sift_lane_init_header, sift_lane_init_page, sift_lane_swap_active,
};
use crate::r3_f1_ct_ffi::core_tomb_runtime::sift_tomb_find_seg;
use crate::r3_f1_ct_ffi::f1_store_entry_ffi::{
    sift_alloc_page, sift_dir_reload, sift_store_check_page, sift_store_new_gen,
};
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_lane_flag_sealed_pages;
use crate::r3_f1_ct_ffi::tbl_wbuf::sift_rs_f1_tbl_wbuf_vcap;
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_NAME, pfree, tbl_q, tbl_q_cstr};
use crate::r3_tbl2_ffi::tbl_opts_leaf::{f1_opt_bool_rs, f1_opt_int_rs};
use crate::r3_tbl2_ffi::{
    R3_ERR_DATA_CORRUPTED, R3_ERR_PROGRAM_LIMIT_EXCEEDED, cstr_str, pg_alloc_in, raise_pg_err,
};

const TBL_WBUF_HDR_USED: u32 = 4224;
const SIFT_DIRECTORY_BLKNO: u64 = 1;
const REL_TGT_GEN: usize = 440;
const REL_TGT_ROOM: usize = 456;
const REL_TOMB_WRITTEN: usize = 144;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_tbl_init_gate: c_int;
    static sift_tbl_seal_gate: c_int;
}

#[repr(C)]
struct WbSwapArg {
    sealed: u64,
    fresh: CSiftSegEntry,
    next_vblock: u64,
}

#[repr(C)]
struct WbLink {
    flags: u16,
    _pad: u16,
    vblock: u32,
}

unsafe extern "C" fn tbl_init_dir_cb(
    m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let fl: u32 = rd_at(m, 20);
        wr_at(m, 20, fl | SIFT_TBL_META_FLAG);
        let n: c_int = rd_at(d, 4);
        let segs = ptr_at(d, 8).cast::<CSiftSegEntry>();
        *segs.add(n as usize) = *arg.cast::<CSiftSegEntry>();
        wr_at(d, 4, n + 1);
    }
}

unsafe fn init_data_page_rs(p: *mut c_void, vb: u32, fl: u16) {
    unsafe {
        sift_lane_init_page(p.cast(), TBL_PAGE_INIT as usize);
        wr_at::<u32>(p, SIFT_PAGE_DATA_OFFSET + 12, INVALID_BLOCK_NUMBER);
        wr_at::<u32>(p, SIFT_PAGE_DATA_OFFSET + 8, vb);
        wr_at::<u16>(p, SIFT_PAGE_DATA_OFFSET + 6, fl);
    }
}

unsafe extern "C" fn swap_wbuf_cb(
    m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let w = &*arg.cast::<WbSwapArg>();
        sift_lane_swap_active(d.cast(), w.sealed, (&raw const w.fresh).cast());
        wr_at::<u64>(m, 40, w.next_vblock);
    }
}

pub(super) unsafe extern "C" fn set_wide_fmt_cb(
    _m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let g = *arg.cast::<u64>();
        let n: c_int = rd_at(d, 4);
        let segs = ptr_at(d, 8).cast::<CSiftSegEntry>();
        for i in 0..(n.max(0) as usize) {
            let s = &mut *segs.add(i);
            if s.generation == g {
                s.format = SIFT_COL_FORMAT_WIDE_ROWS as u8;
            }
        }
    }
}

unsafe extern "C" fn link_wb_cb(c: *mut c_void, n: *mut c_void, h: *mut c_void, arg: *mut c_void) {
    unsafe {
        let l = &mut *arg.cast::<WbLink>();
        let vbase: u64 = rd_at(h, TBL_WBUF_HDR_PAGE_OFF + 8);
        let npages: u32 = rd_at(h, TBL_WBUF_HDR_PAGE_OFF + 20);
        l.vblock = (vbase as u32) + npages;
        init_data_page_rs(n, l.vblock, l.flags);
        let next_blk: u32 = rd_at(c, 24);
        let pages = ptr_at(h, TBL_WBUF_HDR_PAGE_OFF + 24).cast::<u32>();
        *pages.add(npages as usize) = next_blk;
        wr_at::<u32>(h, TBL_WBUF_HDR_PAGE_OFF + 20, npages + 1);
    }
}

unsafe extern "C" fn link_tail_cb(
    _c: *mut c_void,
    n: *mut c_void,
    _h: *mut c_void,
    _arg: *mut c_void,
) {
    unsafe { init_data_page_rs(n, 0, SIFT_TBL_PAGE_OVFDATA | SIFT_TBL_PAGE_TAIL) };
}

#[inline]
pub(crate) fn st_opts(
    st: *const c_void,
) -> *const crate::r3_tbl2_ffi::tbl_opts_leaf::SiftTblOptsRs {
    unsafe { rd_at(st, rel_off::OPTS) }
}

#[inline]
pub(super) fn wbuf_vcap_rs(st: *const c_void) -> u32 {
    sift_rs_f1_tbl_wbuf_vcap(
        f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT),
        SIFT_TBL_VBLOCKS_SB,
    )
}

#[inline]
pub(crate) fn dir_backpressure_rs(st: *const c_void) -> bool {
    let bp = f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_BACKPRESSURE);
    if bp <= 0 {
        return false;
    }
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let nsegs: c_int = unsafe { rd_at(dir, dir_off::NSEGS) };
    let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
    nsegs * 100 >= (max_segs - 2) * bp
}

#[inline]
pub(crate) fn dir_pressure_rs(st: *const c_void) -> bool {
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let nsegs: c_int = unsafe { rd_at(dir, dir_off::NSEGS) };
    let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
    nsegs * 2 >= max_segs
}

#[inline]
fn is_wbuf_seg(kind: u32, flags: u32) -> bool {
    kind != u32::from(SIFT_SEG_IMMUTABLE) && (flags & SIFT_TBL_SEG_WBUF) != 0
}

pub(super) fn find_open_wbuf(dir: *const c_void) -> Option<(usize, u64, u32, u32)> {
    let nsegs = unsafe { rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize };
    let segs: *const CSiftSegEntry = unsafe { ptr_at(dir.cast_mut(), dir_off::SEGS).cast() };
    for i in 0..nsegs {
        let s = unsafe { &*segs.add(i) };
        if u32::from(s.kind) == SIFT_SEG_WBUF_OPEN
            && is_wbuf_seg(u32::from(s.kind), u32::from(s.flags))
        {
            return Some((i, s.generation, s.header_blk, u32::from(s.format)));
        }
    }
    None
}

pub(crate) fn ensure_init_rs(rel: *mut c_void) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let init: bool = unsafe { rd_at(st, rel_off::INITIALIZED) };
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    if init && !unsafe { sift_tomb_find_seg(dir) }.is_null() {
        return Ok(());
    }
    if f1_buf(5, &[rel], &[], 0)?.u[0] <= SIFT_DIRECTORY_BLKNO {
        let _ = f1_stor_a(31, &[rel], &[], 0)?;
        let init_res = (|| -> Result<(), SiftError> {
            if f1_buf(5, &[rel], &[], 0)?.u[0] == 0 {
                let wt = f1_stor_b(7, &[rel], &[], 3)?.u[0] as usize as *mut c_void;
                let none = [0u8; 256];
                let _ = f1_stor_a(
                    18,
                    &[
                        wt,
                        none.as_ptr().cast_mut().cast(),
                        c"".as_ptr().cast_mut().cast(),
                    ],
                    &[0],
                    0,
                )?;
                let _ = f1_stor_b(9, &[wt], &[], 0)?;
            }
            Ok(())
        })();
        unsafe { sift_extension_unlock(rel) };
        init_res?;
    }
    refresh_rs(rel, st)?;
    let dir2: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    if unsafe { sift_tomb_find_seg(dir2) }.is_null() {
        #[cfg(feature = "testing")]
        let _ = f1_xact(31, &[], &[], i64::from(unsafe { sift_tbl_init_gate }))?;
        let _ = f1_xact(
            0,
            &[rel],
            &[SIFT_ACTIVE_LOCK_BLKNO],
            i64::from(EXCLUSIVE_LOCK),
        )?;
        let res = (|| -> Result<(), SiftError> {
            let st_cxt: *mut c_void = unsafe { rd_at(st, rel_off::CXT) };
            let dir_slot = unsafe { ptr_at(st, rel_off::DIR) };
            unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt.cast()) };
            let dnow: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
            if unsafe { sift_tomb_find_seg(dnow) }.is_null() {
                let mut tb = CSiftSegEntry::default();
                let _ = f1_stor_a(
                    9,
                    &[rel, (&raw mut tb).cast()],
                    &[0],
                    i64::from(SIFT_SEG_WBUF_OPEN),
                )?;
                let ch = CDirChange::new(tbl_init_dir_cb, (&raw mut tb).cast(), 1);
                let _ = f1_stor_a(2, &[rel, (&raw const ch).cast_mut().cast()], &[], 0)?;
            }
            Ok(())
        })();
        let _ = f1_xact(
            1,
            &[rel],
            &[SIFT_ACTIVE_LOCK_BLKNO],
            i64::from(EXCLUSIVE_LOCK),
        );
        res?;
        refresh_rs(rel, st)?;
    }
    Ok(())
}

pub(crate) fn refresh_full_rs(rel: *mut c_void, st: *mut c_void) -> Result<(), SiftError> {
    if f1_buf(5, &[rel], &[], 0)?.u[0] <= SIFT_DIRECTORY_BLKNO {
        unsafe {
            wr_at::<bool>(st, rel_off::INITIALIZED, false);
            let dir: *mut c_void = rd_at(st, rel_off::DIR);
            wr_at::<c_int>(dir, dir_off::NSEGS, 0);
            wr_at::<c_int>(st, rel_off::NWBUF, 0);
        }
        return Ok(());
    }
    let old_wbuf: *mut CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
    let nold = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
    let cxt: *mut c_void = unsafe { rd_at(st, rel_off::CXT) };
    let dir_slot = unsafe { ptr_at(st, rel_off::DIR) };
    unsafe { sift_dir_reload(rel, dir_slot.cast(), cxt.cast()) };
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let nsegs = unsafe { rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize };
    let mflags: u32 = unsafe { rd_at(dir, 20) };
    if nsegs > 0 && (mflags & SIFT_TBL_META_FLAG) == 0 {
        return Err(raise_pg_err(
            R3_ERR_DATA_CORRUPTED,
            &format!("The metapage does not carry the sift_table flag (0x{mflags:x})."),
            None,
            None,
        ));
    }
    unsafe {
        sift_cdict_retire(rel, dir.cast());
        wr_at::<bool>(st, rel_off::INITIALIZED, true);
    }
    let segs_p: *const CSiftSegEntry = unsafe { ptr_at(dir.cast_mut(), dir_off::SEGS).cast() };
    let mut new_indices = Vec::new();
    let mut new_gens = Vec::new();
    for i in 0..nsegs {
        let s = unsafe { &*segs_p.add(i) };
        if is_wbuf_seg(u32::from(s.kind), u32::from(s.flags)) {
            new_indices.push(i);
            new_gens.push(s.generation);
        }
    }
    let n = new_indices.len();
    let wbuf =
        pg_alloc_in(cxt.cast(), n.max(1) * size_of::<CSiftTblSeg>(), true)?.cast::<CSiftTblSeg>();
    if n > 0 {
        let mut old_gens = Vec::with_capacity(nold);
        for j in 0..nold {
            old_gens.push(unsafe { (*old_wbuf.add(j)).gen_id });
        }
        let mut matched = vec![-1i32; n];
        unsafe {
            sift_rs_f1_match_wbuf_gens(
                if nold > 0 {
                    old_gens.as_ptr()
                } else {
                    ptr::null()
                },
                nold,
                new_gens.as_ptr(),
                n,
                matched.as_mut_ptr(),
            );
        }
        for (k, &seg_idx) in new_indices.iter().enumerate() {
            let s = unsafe { &mut *wbuf.add(k) };
            if matched[k] >= 0 {
                *s = unsafe { *old_wbuf.add(matched[k] as usize) };
            }
            let e = unsafe { &*segs_p.add(seg_idx) };
            s.gen_id = e.generation;
            s.hdr = e.header_blk;
            s.vbase = u64::from(e.sb_lo) * u64::from(SIFT_TBL_VBLOCKS_SB);
            s.vcap = (e.sb_hi - e.sb_lo + 1) * SIFT_TBL_VBLOCKS_SB;
        }
    }
    let dir_ver = tbl_q(Q_F1_DIR_FIELDS, dir, ptr::null(), 2) as u32;
    unsafe {
        wr_at(st, rel_off::WBUF, wbuf);
        wr_at(st, rel_off::NWBUF, n as c_int);
        wr_at(st, rel_off::WBUF_VER, dir_ver);
        if !old_wbuf.is_null() {
            pfree(old_wbuf.cast());
        }
    }
    Ok(())
}

pub(crate) fn refresh_rs(rel: *mut c_void, st: *mut c_void) -> Result<(), SiftError> {
    let init: bool = unsafe { rd_at(st, rel_off::INITIALIZED) };
    let wbuf: *const c_void = unsafe { rd_at(st, rel_off::WBUF) };
    let wver: u32 = unsafe { rd_at(st, rel_off::WBUF_VER) };
    if init && !wbuf.is_null() && unsafe { sift_dir_version(rel) } == wver {
        return Ok(());
    }
    refresh_full_rs(rel, st)
}

pub(crate) fn maint_lock_rs(
    rel: *mut c_void,
    st: *mut c_void,
    wait: bool,
    oldest: u32,
) -> Result<bool, SiftError> {
    let a = f1_xact(32, &[rel], &[u64::from(wait), u64::from(oldest)], 0)?;
    if a.u[0] == 0 {
        return Ok(false);
    }
    refresh_rs(rel, st)?;
    let _ = f1_xact(33, &[rel], &[a.u[1]], 0)?;
    Ok(true)
}

pub(crate) fn nvblocks_rs(rel: *mut c_void) -> Result<u64, SiftError> {
    let st = tbl_rel_impl(rel)?;
    refresh_rs(rel, st)?;
    if !unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
        return Ok(0);
    }
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    Ok(tbl_q(Q_F1_DIR_FIELDS, dir, ptr::null(), 1))
}

pub(crate) fn wbuf_page_rs(
    rel: *mut c_void,
    seg: *mut CSiftTblSeg,
    idx: u32,
) -> Result<u32, SiftError> {
    let np = unsafe { (*seg).npages };
    if idx >= np {
        let (hdr, gen_id) = unsafe { ((*seg).hdr, (*seg).gen_id) };
        let buf =
            f1_stor_a(5, &[rel], &[u64::from(hdr)], i64::from(BUFFER_LOCK_SHARE))?.u[0] as c_int;
        let res = (|| -> Result<(), SiftError> {
            unsafe { sift_store_check_page(rel, buf, u32::from(SIFT_PT_WBUFHEADER), gen_id) };
            let pg = f1_buf(4, &[], &[], i64::from(buf))?.u[0] as usize as *mut c_void;
            let info = f1_buf(17, &[pg], &[], 0)?;
            let h_npages = info.u[2] as u32;
            if h_npages as usize > SIFT_TBL_MAX_WBUF_PAGES {
                return Err(raise_pg_err(
                    R3_ERR_DATA_CORRUPTED,
                    &format!(
                        "The write buffer header lists {h_npages} pages, at most {SIFT_TBL_MAX_WBUF_PAGES} fit."
                    ),
                    None,
                    None,
                ));
            }
            unsafe {
                (*seg).npages = h_npages;
                if h_npages > 0 {
                    ptr::copy_nonoverlapping(
                        info.p[0].cast::<u32>(),
                        (*seg).page.as_mut_ptr(),
                        h_npages as usize,
                    );
                }
            }
            Ok(())
        })();
        unsafe { UnlockReleaseBuffer(buf) };
        res?;
    }
    let seg_r = unsafe { &*seg };
    Ok(if idx < seg_r.npages {
        seg_r.page[idx as usize]
    } else {
        INVALID_BLOCK_NUMBER
    })
}

pub(crate) fn rec_flag_rs(
    rel: *mut c_void,
    st: *mut c_void,
    tid: CItemPointerData,
    set: u16,
    clear: u16,
) -> Result<(), SiftError> {
    let vb = u64::from(tid.block());
    let nwbuf = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
    let wbuf: *mut CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
    for i in 0..nwbuf {
        let seg = unsafe { wbuf.add(i) };
        let (vbase, vcap, gen_id) =
            unsafe { ((*seg).vbase, u64::from((*seg).vcap), (*seg).gen_id) };
        if vb < vbase || vb >= vbase + vcap {
            continue;
        }
        let blk = wbuf_page_rs(rel, seg, (vb - vbase) as u32)?;
        if blk == INVALID_BLOCK_NUMBER {
            break;
        }
        let buf = f1_stor_a(
            5,
            &[rel],
            &[u64::from(blk)],
            i64::from(BUFFER_LOCK_EXCLUSIVE),
        )?
        .u[0] as c_int;
        let res = (|| -> Result<(), SiftError> {
            unsafe { sift_store_check_page(rel, buf, u32::from(SIFT_PT_WBUFDATA), gen_id) };
            let pg = f1_buf(4, &[], &[], i64::from(buf))?.u[0] as usize as *const c_void;
            if !unsafe { sift_tbl_page_rec(pg.cast(), gen_id, u32::from(tid.ip_posid)) }.is_null() {
                let mut xs = [0u8; 80];
                let _ = f1_buf(12, &[rel, xs.as_mut_ptr().cast()], &[], 0)?;
                let p = f1_buf(13, &[xs.as_mut_ptr().cast()], &[0], i64::from(buf))?.u[0] as usize
                    as *mut c_void;
                let off_slot: u16 = unsafe {
                    rd_at(
                        p,
                        SIFT_PAGE_DATA_OFFSET + 16 + (usize::from(tid.ip_posid) - 1) * 2,
                    )
                };
                let rec = unsafe {
                    ptr_at(p, SIFT_PAGE_DATA_OFFSET + usize::from(off_slot)).cast::<CSiftTblRec>()
                };
                unsafe { (*rec).flags = ((*rec).flags | set) & !clear };
                let _ = f1_buf(14, &[xs.as_mut_ptr().cast()], &[], 0)?;
            }
            Ok(())
        })();
        unsafe { UnlockReleaseBuffer(buf) };
        return res;
    }
    Ok(())
}

fn create_wbuf_rs(
    rel: *mut c_void,
    st: *mut c_void,
    seen: u64,
    flags: u16,
) -> Result<(u32, u32, u64), SiftError> {
    let mut waited = false;
    let (mut first, mut vblock, mut newgen) = (INVALID_BLOCK_NUMBER, 0u32, 0u64);
    let mut had_old = false;
    let mut old_seg = CSiftSegEntry::default();
    loop {
        let dir = active_lock_reload_dir(rel, st)?;
        let nsegs: c_int = unsafe { rd_at(dir, dir_off::NSEGS) };
        let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
        let act = find_open_wbuf(dir);
        let act_gen = act.map_or(0, |x| x.1);
        if act_gen == seen {
            if (nsegs >= max_segs - 2 || dir_backpressure_rs(st)) && !waited {
                active_unlock(rel)?;
                waited = true;
                let oldest = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
                let steps = if f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_BACKPRESSURE) != 0 {
                    SIFT_TBL_ROOM_STEPS
                } else {
                    SIFT_TBL_SETTLE_STEPS
                };
                let _ = settle_rs(rel, st, oldest, true, steps)?;
                continue;
            }
            if nsegs >= max_segs - 2 {
                let _ = f1_xact(
                    1,
                    &[rel],
                    &[SIFT_ACTIVE_LOCK_BLKNO],
                    i64::from(EXCLUSIVE_LOCK),
                )?;
                let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
                let lkb = f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
                let mb = ((max_segs - 2) as u64 * (lkb as u64) / 1024) as c_int;
                return Err(raise_pg_err(
                    R3_ERR_PROGRAM_LIMIT_EXCEEDED,
                    &format!("sift_table \"{rname}\" has {nsegs} segments"),
                    Some(&format!(
                        "Too many write buffers waiting for promotion: a write buffer that holds a deleted row VACUUM has not seen, or a speculative insertion, is promoted only after that is settled, and about {mb} MB of rows are in write buffers like that."
                    )),
                    Some("Run VACUUM on the table, or end the transaction that wrote them."),
                ));
            }
            let step = (|| -> Result<(u32, u32, u64), SiftError> {
                let vcap = wbuf_vcap_rs(st);
                #[cfg(feature = "testing")]
                let lkb = f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
                if let Some((idx, _, _, _)) = act {
                    let segs: *const CSiftSegEntry =
                        unsafe { ptr_at(dir.cast_mut(), dir_off::SEGS).cast() };
                    old_seg = unsafe { *segs.add(idx) };
                    had_old = true;
                }
                let next_vb = tbl_q(Q_F1_DIR_FIELDS, dir, ptr::null(), 1);
                #[cfg(feature = "testing")]
                let floor = unsafe { crate::f1_dml::load_ring::sift_tbl_vblock_floor as u64 };
                #[cfg(not(feature = "testing"))]
                let floor = 0u64;
                let align = u64::from(SIFT_TBL_VBLOCKS_SB);
                let vbase = (next_vb.max(floor) + align - 1) & !(align - 1);
                let max_vb = unsafe {
                    crate::c_host::sift_host_limit_get(
                        c"table_vblocks".as_ptr(),
                        i64::from(u32::MAX - 1),
                    )
                } as u64;
                if vbase + u64::from(vcap) > max_vb {
                    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
                    return Err(raise_pg_err(
                        R3_ERR_PROGRAM_LIMIT_EXCEEDED,
                        &format!("sift_table \"{rname}\" exhausted its TIDs"),
                        None,
                        Some("Run VACUUM FULL on the table."),
                    ));
                }
                let gen_id = unsafe { sift_store_new_gen(rel) };
                let hb = unsafe { sift_alloc_page(rel, u32::from(SIFT_PT_WBUFHEADER), gen_id) };
                let db = unsafe { sift_alloc_page(rel, u32::from(SIFT_PT_WBUFDATA), gen_id) };
                let hb_blk = f1_buf(4, &[], &[], i64::from(hb))?.u[1] as u32;
                let db_blk = f1_buf(4, &[], &[], i64::from(db))?.u[1] as u32;
                let mut xs = [0u8; 80];
                let _ = f1_buf(12, &[rel, xs.as_mut_ptr().cast()], &[], 0)?;
                let hp = f1_buf(13, &[xs.as_mut_ptr().cast()], &[0], i64::from(hb))?.u[0] as usize
                    as *mut c_void;
                let dp = f1_buf(13, &[xs.as_mut_ptr().cast()], &[0], i64::from(db))?.u[0] as usize
                    as *mut c_void;
                #[allow(unused_mut)]
                let mut hdr_vcap = vcap;
                #[cfg(feature = "testing")]
                if lkb < SIFT_TBL_WBUF_MIN_KB {
                    hdr_vcap = vcap.min(((lkb * 1024 / BLCKSZ as c_int).max(1)) as u32);
                }
                unsafe {
                    sift_lane_init_header(hp.cast(), gen_id, db_blk, 1);
                    wr_at::<u32>(hp, TBL_WBUF_HDR_PAGE_OFF, SIFT_TBL_WBUF_MAGIC);
                    wr_at::<u64>(hp, TBL_WBUF_HDR_PAGE_OFF + 8, vbase);
                    wr_at::<u32>(hp, TBL_WBUF_HDR_PAGE_OFF + 16, hdr_vcap);
                    wr_at::<u32>(hp, TBL_WBUF_HDR_PAGE_OFF + 20, 1);
                    wr_at::<u32>(hp, TBL_WBUF_HDR_PAGE_OFF + 24, db_blk);
                }
                let _ = f1_buf(7, &[hp], &[u64::from(TBL_WBUF_HDR_USED)], 0)?;
                unsafe { init_data_page_rs(dp, vbase as u32, flags) };
                let _ = f1_buf(14, &[xs.as_mut_ptr().cast()], &[], 0)?;
                unsafe {
                    UnlockReleaseBuffer(hb);
                    UnlockReleaseBuffer(db);
                }
                let mut fresh = CSiftSegEntry::default();
                fresh.generation = gen_id;
                fresh.kind = SIFT_SEG_WBUF_OPEN as u8;
                fresh.flags = SIFT_TBL_SEG_WBUF as u16;
                fresh.header_blk = hb_blk;
                fresh.sb_lo = (vbase / align) as u32;
                fresh.sb_hi = ((vbase + u64::from(vcap)) / align - 1) as u32;
                let mut arg = WbSwapArg {
                    sealed: act_gen,
                    fresh,
                    next_vblock: vbase + u64::from(vcap),
                };
                let ch = CDirChange::new(swap_wbuf_cb, (&raw mut arg).cast(), 1);
                let _ = f1_stor_a(2, &[rel, (&raw const ch).cast_mut().cast()], &[], 0)?;
                Ok((db_blk, vbase as u32, gen_id))
            })();
            let _ = f1_xact(
                1,
                &[rel],
                &[SIFT_ACTIVE_LOCK_BLKNO],
                i64::from(EXCLUSIVE_LOCK),
            );
            let (f, vb, ng) = step?;
            first = f;
            vblock = vb;
            newgen = ng;
            break;
        }
        let _ = f1_xact(
            1,
            &[rel],
            &[SIFT_ACTIVE_LOCK_BLKNO],
            i64::from(EXCLUSIVE_LOCK),
        )?;
        break;
    }
    if had_old {
        #[cfg(feature = "testing")]
        let _ = f1_xact(31, &[], &[], i64::from(unsafe { sift_tbl_seal_gate }))?;
        unsafe { sift_lane_flag_sealed_pages(rel, (&raw const old_seg).cast()) };
    }
    refresh_rs(rel, st)?;
    if had_old
        && f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_INLINE_PROMOTE)
        && !settle_async_rs(rel, st)?
    {
        let oldest = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
        let _ = settle_rs(rel, st, oldest, false, SIFT_TBL_SETTLE_STEPS)?;
    }
    if had_old {
        auto_defrag_tick_rs(rel, st)?;
    }
    Ok((first, vblock, newgen))
}

pub(crate) fn close_wbuf_rs(
    rel: *mut c_void,
    st: *mut c_void,
    minpages: u32,
) -> Result<(), SiftError> {
    refresh_rs(rel, st)?;
    if !unsafe { rd_at::<bool>(st, rel_off::INITIALIZED) } {
        return Ok(());
    }
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let Some((_, act_gen, _, _)) = find_open_wbuf(dir) else {
        return Ok(());
    };
    let nwbuf = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
    let wbuf: *mut CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
    for i in 0..nwbuf {
        let seg = unsafe { wbuf.add(i) };
        if unsafe { (*seg).gen_id } == act_gen {
            unsafe { (*seg).npages = 0 };
            let _ = wbuf_page_rs(rel, seg, 0)?;
            if unsafe { (*seg).npages } < minpages {
                return Ok(());
            }
        }
    }
    let _ = create_wbuf_rs(rel, st, act_gen, 0)?;
    Ok(())
}

fn lock_buf_page_meta(
    rel: *mut c_void,
    blk: u32,
    lock_mode: c_int,
) -> Result<
    (
        c_int,
        Result<(*mut c_void, crate::r3_tbl2_ffi::tbl_leaf::SiftTblLeafArgs), SiftError>,
    ),
    SiftError,
> {
    let buf = f1_stor_a(5, &[rel], &[u64::from(blk)], i64::from(lock_mode))?.u[0] as c_int;
    let res =
        (|| -> Result<(*mut c_void, crate::r3_tbl2_ffi::tbl_leaf::SiftTblLeafArgs), SiftError> {
            let page = f1_buf(4, &[], &[], i64::from(buf))?.u[0] as usize as *mut c_void;
            let meta = f1_buf(6, &[page], &[], 0)?;
            Ok((page, meta))
        })();
    Ok((buf, res))
}

pub(super) fn extend_wbuf_rs(
    rel: *mut c_void,
    act_gen: u64,
    hdr_blk: u32,
    flags: u16,
    want_vblock: bool,
) -> Result<(u32, u32), SiftError> {
    let (hb, page_res) = lock_buf_page_meta(rel, hdr_blk, BUFFER_LOCK_SHARE)?;
    let open_res = (|| -> Result<Option<u32>, SiftError> {
        let (hp, meta) = page_res?;
        if meta.u[0] != 0 || meta.u[1] != u64::from(SIFT_PT_WBUFHEADER) || meta.u[2] != act_gen {
            return Ok(None);
        }
        let wh = f1_buf(17, &[hp], &[], 0)?;
        if want_vblock && wh.u[2] >= wh.u[1] {
            return Ok(None);
        }
        Ok(Some(wh.u[3] as u32))
    })();
    unsafe { UnlockReleaseBuffer(hb) };
    let Some(tail) = open_res? else {
        return Ok((INVALID_BLOCK_NUMBER, 0));
    };
    let lock_res = f1_stor_a(4, &[rel], &[u64::from(tail), act_gen], 0)?;
    let cur = lock_res.u[0] as c_int;
    if cur == 0 {
        return Ok((INVALID_BLOCK_NUMBER, 0));
    }
    let lane = lock_res.i[1];
    let mut lk = WbLink {
        flags,
        _pad: 0,
        vblock: 0,
    };
    let cb: *mut c_void = if want_vblock {
        link_wb_cb as *mut c_void
    } else {
        link_tail_cb as *mut c_void
    };
    let cb_arg: *mut c_void = if want_vblock {
        (&raw mut lk).cast()
    } else {
        ptr::null_mut()
    };
    let next_buf = crate::r3_tbl2_ffi::tbl_leaf::tbl_call(
        crate::f1_dml::c_prims::OP_F1_STOR_A,
        &[rel, cb, cb_arg],
        &[u64::from(hdr_blk), act_gen],
        &[3, lane, i64::from(cur)],
    )?
    .u[0] as c_int;
    let blk = f1_buf(4, &[], &[], i64::from(next_buf))?.u[1] as u32;
    unsafe { UnlockReleaseBuffer(next_buf) };
    Ok((blk, lk.vblock))
}

pub(crate) fn append_rs(
    rel: *mut c_void,
    st: *mut c_void,
    mtup: *mut c_void,
    xmin: u32,
    cmin: u32,
    token: u32,
    tid_out: &mut CItemPointerData,
    update: *mut c_void,
) -> Result<(), SiftError> {
    let t_len = tbl_q(
        crate::r3_tbl2_ffi::tbl_leaf::Q_WAL_NEWLEN,
        mtup,
        ptr::null(),
        0,
    ) as u32;
    let mut rec = CSiftTblRec {
        len: t_len,
        xmin,
        cmin,
        flags: 0,
        inline_len: 0,
        aux: 0,
        token,
    };
    let mut need: usize = 0;
    unsafe {
        sift_rs_f1_plan_append_rec(t_len, token, &mut rec.flags, &mut rec.inline_len, &mut need)
    };
    let mut ovf_gen = 0u64;
    let mut wide = false;
    loop {
        let tgt_blk: u32 = unsafe { rd_at(st, REL_TGT_BLK) };
        let tgt_room: usize = unsafe { rd_at(st, REL_TGT_ROOM) };
        if tgt_blk == INVALID_BLOCK_NUMBER || tgt_room < need {
            loop {
                refresh_rs(rel, st)?;
                let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
                let act = find_open_wbuf(dir);
                if let Some((_, ag, hdr_blk, _)) = act {
                    let (blk, _) = extend_wbuf_rs(rel, ag, hdr_blk, 0, true)?;
                    if blk != INVALID_BLOCK_NUMBER {
                        unsafe {
                            wr_at::<u64>(st, REL_TGT_GEN, ag);
                            wr_at::<u32>(st, REL_TGT_BLK, blk);
                            wr_at::<usize>(st, REL_TGT_ROOM, OVF_PAYLOAD as usize);
                        }
                        break;
                    }
                }
                let (blk, _, ng) = create_wbuf_rs(rel, st, act.map_or(0, |x| x.1), 0)?;
                if blk != INVALID_BLOCK_NUMBER {
                    unsafe {
                        wr_at::<u64>(st, REL_TGT_GEN, ng);
                        wr_at::<u32>(st, REL_TGT_BLK, blk);
                        wr_at::<usize>(st, REL_TGT_ROOM, OVF_PAYLOAD as usize);
                    }
                    break;
                }
            }
        }
        let tgt_gen: u64 = unsafe { rd_at(st, REL_TGT_GEN) };
        if (rec.flags & SIFT_TBL_REC_OVF) != 0 && ovf_gen != tgt_gen {
            let aux = write_overflow_rs(rel, st, tgt_gen, mtup)?;
            if aux == INVALID_BLOCK_NUMBER {
                unsafe { wr_at::<u32>(st, REL_TGT_BLK, INVALID_BLOCK_NUMBER) };
                continue;
            }
            rec.aux = aux;
            ovf_gen = tgt_gen;
            wide = (t_len + OVF_PAYLOAD - 1) / OVF_PAYLOAD >= wbuf_vcap_rs(st);
        }
        let cur_blk: u32 = unsafe { rd_at(st, REL_TGT_BLK) };
        let mut tomb = [0u8; 12];
        if !update.is_null() {
            let tomb_log = unsafe { ptr_at(st, rel_off::TOMB) };
            let _ = f1_stor_a(
                10,
                &[rel, tomb_log, tomb.as_mut_ptr().cast(), update],
                &[],
                0,
            )?;
        }
        let (buf, page_res) = lock_buf_page_meta(rel, cur_blk, BUFFER_LOCK_EXCLUSIVE)?;
        let put_res = (|| -> Result<Option<u64>, SiftError> {
            let (page, pm) = page_res?;
            let is_new = pm.u[0] != 0;
            let ptype = pm.u[1] as u16;
            let pgen = pm.u[2];
            let pused = pm.u[3] as u32;
            let pflags: u16 = if !is_new {
                unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 6) }
            } else {
                0
            };
            let nrows: u16 = if !is_new {
                unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 4) }
            } else {
                0
            };
            if !is_new
                && ptype == SIFT_PT_WBUFDATA
                && (pflags & (SIFT_TBL_PAGE_SEALED | SIFT_TBL_PAGE_OVFDATA)) == 0
                && u32::from(nrows) < SIFT_TBL_MAX_OFF
                && pused + (need as u32) <= (SIFT_PAGE_PAYLOAD as u32)
                && pgen == tgt_gen
            {
                let mut ed = [0u8; 232 * 3];
                let _ = f1_buf(
                    9,
                    &[ed.as_mut_ptr().cast()],
                    &[(SIFT_PAGE_DATA_OFFSET + 16) as u64],
                    i64::from(buf),
                )?;
                let _ = f1_buf(
                    11,
                    &[ed.as_mut_ptr().cast()],
                    &[
                        (SIFT_PAGE_DATA_OFFSET + 16 + usize::from(nrows) * 2) as u64,
                        2,
                    ],
                    0,
                )?;
                let at = unsafe {
                    page.cast::<u8>()
                        .add(SIFT_PAGE_DATA_OFFSET + pused as usize)
                };
                unsafe {
                    ptr::write_bytes(at, 0, need);
                    ptr::write(at.cast::<CSiftTblRec>(), rec);
                    if rec.inline_len > 0 {
                        ptr::copy_nonoverlapping(
                            mtup.cast::<u8>(),
                            at.add(size_of::<CSiftTblRec>()),
                            usize::from(rec.inline_len),
                        );
                    }
                    wr_at::<u16>(
                        page,
                        SIFT_PAGE_DATA_OFFSET + 16 + usize::from(nrows) * 2,
                        pused as u16,
                    );
                    wr_at::<u16>(page, SIFT_PAGE_DATA_OFFSET + 4, nrows + 1);
                }
                let off = u32::from(nrows) + 1;
                let _ = f1_buf(7, &[page], &[u64::from(pused + need as u32)], 0)?;
                let room = if off == SIFT_TBL_MAX_OFF {
                    0
                } else {
                    f1_buf(16, &[page], &[], 0)?.u[0] as usize
                };
                unsafe { wr_at::<usize>(st, REL_TGT_ROOM, room) };
                let vb: u32 = unsafe { rd_at(page, SIFT_PAGE_DATA_OFFSET + 8) };
                let tid = CItemPointerData::new(vb, off as u16);
                let key = unsafe { sift_key_from_tid(&tid) };
                if !update.is_null() {
                    unsafe { wr_at::<u64>(update, 16, key) };
                    let _ = f1_stor_a(
                        7,
                        &[tomb.as_mut_ptr().cast(), update, unsafe {
                            ed.as_mut_ptr().add(232).cast()
                        }],
                        &[],
                        0,
                    )?;
                }
                let _ = f1_buf(
                    10,
                    &[rel, ed.as_mut_ptr().cast()],
                    &[],
                    if update.is_null() { 1 } else { 3 },
                )?;
                return Ok(Some(key));
            }
            Ok(None)
        })();
        unsafe { UnlockReleaseBuffer(buf) };
        if !update.is_null() {
            if put_res.as_ref().is_ok_and(Option::is_some) {
                unsafe {
                    let w: u64 = rd_at(st, REL_TOMB_WRITTEN);
                    wr_at(st, REL_TOMB_WRITTEN, w + 1);
                }
            }
            let _ = f1_stor_a(11, &[rel, tomb.as_mut_ptr().cast()], &[], 0);
        }
        if let Some(key) = put_res? {
            *tid_out = key_tid(key);
            if wide {
                close_wbuf_rs(rel, st, 0)?;
            }
            return Ok(());
        }
        unsafe { wr_at::<u32>(st, REL_TGT_BLK, INVALID_BLOCK_NUMBER) };
    }
}

use crate::abi::consts::{SIFT_PAGE_DATA_OFFSET, TBL_PAGE_INIT, TBL_WBUF_HDR_PAGE_OFF};
pub(crate) use crate::f1_dml::core_fetch::{
    fetch_lazy_rs, fetch_row_impl, fetch_row_rs, fetch_tuple_rs, free_row_rs,
    read_wbuf_page_copy_rs, rec_tuple_rs, rowver_init, rowver_tuple_rs, slot_locate_rs,
    store_tuple_free_rs, write_overflow_rs,
};

#[allow(dead_code)]
fn _keep_core_refs() {
    let _ = sift_key_to_tid as unsafe extern "C" fn(u64, *mut CItemPointerData);
}
