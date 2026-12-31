use crate::abi::consts::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, EXCLUSIVE_LOCK, SIFT_PAGE_DATA_OFFSET, TBL_PAGE_INIT,
};
use crate::dml::c_prims::sift_dir_version;
use crate::dml::common::{OVF_PAYLOAD, active_lock_reload, active_unlock};
use crate::dml::core_orch::{F1TblRel, is_wbuf_seg, tbl_rel};
#[cfg(feature = "testing")]
use crate::dml::leaf::{BLCKSZ, SIFT_TBL_WBUF_MIN_KB};
use crate::dml::leaf::{
    CSiftTblRec, CSiftTblSeg, Q_F1_GUC_VAL, SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER, SIFT_SEG_WBUF_OPEN, SIFT_TBL_MAX_OFF,
    SIFT_TBL_META_FLAG, SIFT_TBL_OPT_BACKPRESSURE, SIFT_TBL_OPT_INLINE_PROMOTE, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT,
    SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_PAGE_SEALED, SIFT_TBL_PAGE_TAIL, SIFT_TBL_REC_OVF, SIFT_TBL_ROOM_STEPS,
    SIFT_TBL_SEG_WBUF, SIFT_TBL_SETTLE_STEPS, SIFT_TBL_VBLOCKS_SB, key_tid, tid_key, wbuf_page_id,
};
use crate::dml::load_ring::SIFT_ACTIVE_LOCK_BLKNO;
use crate::dml::maint_orch::settle_rs;
use crate::dml::vac_exec::{auto_defrag_tick, settle_async};
use crate::host::{sift_cdict_retire, sift_extension_unlock};
use crate::lane::lane::{sift_lane_init_header, sift_lane_init_page};
use crate::store::dir_edit::update_dir;
use crate::store::entry::{sift_alloc_page, sift_store_new_gen};
use crate::store::host::SIFT_DIRECTORY_BLKNO;
use crate::store::pages::{change_page, f1_pages, read_page};
use crate::store::types::CSiftSegEntry;
use crate::table::am::opts::{f1_opt_bool_rs, f1_opt_int_rs};
use crate::table::common::{
    TABLE_ERR_DATA_CORRUPTED, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, cstr_str, pg_alloc_in, raise_pg_err,
};
use crate::table::f2::leaf::{Q_REL_NAME, tbl_q, tbl_q_cstr};
use crate::tomb::entry::sift_lane_flag_sealed_pages;
use crate::tomb::runtime::sift_tomb_find_seg;
use crate::tomb::tomb::CSiftTomb;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::bytes::{PageBytes, u32_at};
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::pages::PgPages;
use sift_pg_sys::pg::UnlockReleaseBuffer;
use sift_table_f1::relcache::{match_wbuf_gens, plan_append_rec};
use sift_table_f1::wbuf::{RecEdit, WbufHeader, edit_page_rec, init_data_page};
/// C-ABI `SiftTblPageHdr` (`postgres/include/table/f1/ffi.h`).
#[repr(C)]
pub(super) struct SiftTblPageHdr {
    pub(super) next: u32,
    pub(super) nrows: u16,
    pub(super) flags: u16,
    pub(super) vblock: u32,
    pub(super) ovf_next: u32,
    pub(super) slot: [u16; SIFT_TBL_MAX_OFF as usize],
}
const _: () = {
    assert!(offset_of!(SiftTblPageHdr, nrows) == 4);
    assert!(offset_of!(SiftTblPageHdr, flags) == 6);
    assert!(offset_of!(SiftTblPageHdr, vblock) == 8);
    assert!(offset_of!(SiftTblPageHdr, ovf_next) == 12);
    assert!(offset_of!(SiftTblPageHdr, slot) == 16);
};
/// Page offset of the tail of lane 0, the only lane of a table write buffer.
const WBUF_TAIL_OFF: usize = SIFT_PAGE_DATA_OFFSET + 12;
#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_tbl_init_gate: c_int;
    static sift_tbl_seal_gate: c_int;
}
struct WbLink {
    flags: u16,
    vblock: u32,
    header: WbufHeader,
}
unsafe fn init_data_page_rs(p: *mut c_void, vb: u32, fl: u16) {
    // SAFETY: caller passes a pinned writable 8 kB page buffer.
    unsafe {
        sift_lane_init_page(p.cast(), TBL_PAGE_INIT as usize);
        init_data_page(&mut *p.cast(), vb, fl);
    }
}
unsafe extern "C" fn link_wb_cb(c: *mut c_void, n: *mut c_void, h: *mut c_void, arg: *mut c_void) {
    // SAFETY: `lane_grow` passes pinned current, new, and header pages plus our `WbLink`.
    unsafe {
        let l = &mut *arg.cast::<WbLink>();
        let next = u32_at(&*c.cast::<PageBytes>(), SIFT_PAGE_DATA_OFFSET);
        l.vblock = l.header.push(&mut *h.cast(), next);
        init_data_page_rs(n, l.vblock, l.flags);
    }
}
unsafe extern "C" fn link_tail_cb(_c: *mut c_void, n: *mut c_void, _h: *mut c_void, _arg: *mut c_void) {
    // SAFETY: `lane_grow` passes a pinned writable new page.
    unsafe { init_data_page_rs(n, 0, SIFT_TBL_PAGE_OVFDATA | SIFT_TBL_PAGE_TAIL) };
}
#[inline]
pub(crate) fn st_opts(st: *const HostTableState) -> *const crate::table::am::opts::SiftTblOptsRs {
    // SAFETY: caller passes a live `F1TblRel`.
    unsafe { F1TblRel::from_host(st) }.opts.get()
}
#[inline]
pub(crate) fn dir_backpressure_rs(st: *const HostTableState) -> bool {
    // SAFETY: caller passes a live `F1TblRel`.
    unsafe { F1TblRel::from_host(st) }.dir_backpressure()
}
#[inline]
pub(crate) fn dir_pressure_rs(st: *const HostTableState) -> bool {
    // SAFETY: caller passes a live `F1TblRel`.
    unsafe { F1TblRel::from_host(st) }.dir_pressure()
}
pub(crate) fn ensure_init_rs(rel: *mut HostRel) -> Result<(), SiftError> {
    // SAFETY: `rel` is an open relation.
    let st = tbl_rel(unsafe { &*rel })?;
    // SAFETY: `st.dir` points to a live directory snapshot.
    if st.initialized.get() && !unsafe { sift_tomb_find_seg(st.dir.get().cast()) }.is_null() {
        return Ok(());
    }
    if (crate::table::f2::pg::blocks(rel)? as u64) <= u64::from(SIFT_DIRECTORY_BLKNO) {
        crate::dml::stor_direct::extension_lock(rel.cast())?;
        let init_res = (|| -> Result<(), SiftError> {
            if (crate::table::f2::pg::blocks(rel)? as u64) == 0 {
                let wt = crate::table::f2::pg::write_begin(rel, 3)?;
                let none = [0u8; 256];
                crate::table::f2::pg::init_meta(
                    wt,
                    none.as_ptr().cast::<sift_abi::handles::SiftOptions>().cast_mut(),
                    c"".as_ptr().cast_mut(),
                    0,
                )?;
                crate::table::f2::pg::write_finish(wt)?;
            }
            Ok(())
        })();
        // SAFETY: matches `extension_lock` above.
        unsafe { sift_extension_unlock(rel) };
        init_res?;
    }
    refresh(rel, st)?;
    // SAFETY: `st.dir` is live after `refresh`.
    if unsafe { sift_tomb_find_seg(st.dir.get().cast()) }.is_null() {
        #[cfg(feature = "testing")]
        // SAFETY: `sift_tbl_init_gate` is a plain `c_int` GUC.
        crate::table::f2::pg::test_gate(unsafe { sift_tbl_init_gate })?;
        crate::table::f2::pg::lock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
        let res = (|| -> Result<(), SiftError> {
            st.reload_dir(rel);
            // SAFETY: `st.dir` is live after `reload_dir`.
            if unsafe { sift_tomb_find_seg(st.dir.get().cast()) }.is_null() {
                let mut tb = CSiftSegEntry::default();
                crate::table::f2::pg::tomb_segment(rel, (&raw mut tb).cast(), 0, SIFT_SEG_WBUF_OPEN as i32)?;
                update_dir(rel, 1, |dir| {
                    dir.meta.flags |= SIFT_TBL_META_FLAG;
                    dir.push(tb);
                })?;
            }
            Ok(())
        })();
        let _ = crate::table::f2::pg::unlock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK);
        res?;
        refresh(rel, st)?;
    }
    Ok(())
}
pub(crate) fn refresh_full(rel: *mut HostRel, st: &F1TblRel) -> Result<(), SiftError> {
    if (crate::table::f2::pg::blocks(rel)? as u64) <= u64::from(SIFT_DIRECTORY_BLKNO) {
        st.initialized.set(false);
        st.clear_dir_nsegs();
        st.nwbuf.set(0);
        return Ok(());
    }
    let old_wbufs = st.wbufs_copy();
    st.reload_dir(rel);
    let nsegs = st.dir_nsegs().max(0) as usize;
    let mflags = st.dir_meta_flags();
    if nsegs > 0 && (mflags & SIFT_TBL_META_FLAG) == 0 {
        return Err(raise_pg_err(
            TABLE_ERR_DATA_CORRUPTED,
            &format!("The metapage does not carry the sift_table flag (0x{mflags:x})."),
            None,
            None,
        ));
    }
    // SAFETY: `rel` is open and `st.dir` is live.
    unsafe { sift_cdict_retire(rel.cast(), st.dir.get().cast()) };
    st.initialized.set(true);
    let segs_sl = st.dir_segs_copy();
    let mut new_indices = Vec::new();
    let mut new_gens = Vec::new();
    for (i, s) in segs_sl.iter().enumerate() {
        if is_wbuf_seg(u32::from(s.kind), u32::from(s.flags)) {
            new_indices.push(i);
            new_gens.push(s.generation);
        }
    }
    let n = new_indices.len();
    let wbuf = pg_alloc_in(st.cxt.get(), n.max(1) * size_of::<CSiftTblSeg>(), true)?.cast::<CSiftTblSeg>();
    if n > 0 {
        let old_gens: Vec<u64> = old_wbufs.iter().map(|s| s.gen_id).collect();
        let matched = match_wbuf_gens(&old_gens, &new_gens);
        // SAFETY: `wbuf` was just allocated for `n` `CSiftTblSeg` entries.
        let dst = unsafe { opt_slice_mut(wbuf, n) };
        for (s, (&seg_idx, &m_idx)) in dst.iter_mut().zip(new_indices.iter().zip(&matched)) {
            if m_idx >= 0 {
                *s = old_wbufs[m_idx as usize];
            }
            let e = &segs_sl[seg_idx];
            s.gen_id = e.generation;
            s.hdr = e.header_blk;
            s.vbase = u64::from(e.sb_lo) * u64::from(SIFT_TBL_VBLOCKS_SB);
            s.vcap = (e.sb_hi - e.sb_lo + 1) * SIFT_TBL_VBLOCKS_SB;
        }
    }
    st.replace_wbuf(wbuf, n as c_int, st.dir_version());
    Ok(())
}
pub(crate) fn refresh_full_rs(rel: *mut HostRel, st: *mut HostTableState) -> Result<(), SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    refresh_full(rel, unsafe { F1TblRel::from_host(st) })
}
pub(crate) fn refresh(rel: *mut HostRel, st: &F1TblRel) -> Result<(), SiftError> {
    // SAFETY: `rel` is open.
    if st.initialized.get() && !st.wbuf.get().is_null() && unsafe { sift_dir_version(rel) } == st.wbuf_version.get() {
        return Ok(());
    }
    refresh_full(rel, st)
}
pub(crate) fn refresh_rs(rel: *mut HostRel, st: *mut HostTableState) -> Result<(), SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    refresh(rel, unsafe { F1TblRel::from_host(st) })
}
pub(crate) fn maint_lock(rel: *mut HostRel, st: &F1TblRel, wait: bool, oldest: u32) -> Result<bool, SiftError> {
    let a = crate::table::f2::pg::maintenance_lock(rel, wait, oldest)?;
    if !a.ok {
        return Ok(false);
    }
    refresh(rel, st)?;
    crate::table::f2::pg::snapshot_conflict(rel, a.horizon)?;
    Ok(true)
}
pub(crate) fn maint_lock_rs(
    rel: *mut HostRel,
    st: *mut HostTableState,
    wait: bool,
    oldest: u32,
) -> Result<bool, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    maint_lock(rel, unsafe { F1TblRel::from_host(st) }, wait, oldest)
}
pub(crate) fn nvblocks_rs(rel: *mut HostRel) -> Result<u64, SiftError> {
    // SAFETY: `rel` is an open relation.
    let st = tbl_rel(unsafe { &*rel })?;
    refresh(rel, st)?;
    Ok(if st.initialized.get() { st.dir_next_vb() } else { 0 })
}
/// Reads the list of the data pages again.
pub(crate) fn load_wbuf_rs(pages: &PgPages<'_>, seg: &mut CSiftTblSeg) -> Result<(), SiftError> {
    seg.npages = read_page(pages, seg.hdr, seg.header_id(), |page| {
        let header = WbufHeader::read(page)?;
        seg.page.iter_mut().zip(header.blocks(page)).for_each(|(slot, blk)| *slot = blk);
        Ok(header.npages)
    })?;
    Ok(())
}
/// The block of data page `idx`, or no block when the write buffer has fewer pages.
pub(crate) fn wbuf_page_rs(pages: &PgPages<'_>, seg: &mut CSiftTblSeg, idx: u32) -> Result<u32, SiftError> {
    if idx >= seg.npages {
        load_wbuf_rs(pages, seg)?;
    }
    Ok(if idx < seg.npages { seg.page[idx as usize] } else { INVALID_BLOCK_NUMBER })
}
/// # Safety
/// `st` is the live state of a table, and nobody else uses its write buffers during the lifetime.
pub(crate) unsafe fn st_wbufs<'a>(st: *mut HostTableState) -> &'a mut [CSiftTblSeg] {
    // SAFETY: caller upholds liveness and exclusivity.
    unsafe { F1TblRel::from_host(st).wbufs_mut() }
}
pub(crate) fn rec_flag(
    rel: *mut HostRel,
    st: &F1TblRel,
    tid: CItemPointerData,
    set: u16,
    clear: u16,
) -> Result<(), SiftError> {
    let vb = u64::from(tid.block());
    // SAFETY: `rel` is open and no other code borrows `st`'s write buffers here.
    let (pages, segs) = unsafe { (f1_pages(rel), st.wbufs_mut()) };
    let Some(seg) = segs.iter_mut().find(|seg| seg.holds(vb)) else {
        return Ok(());
    };
    let blk = wbuf_page_rs(&pages, seg, (vb - seg.vbase) as u32)?;
    if blk == INVALID_BLOCK_NUMBER {
        return Ok(());
    }
    change_page(&pages, blk, wbuf_page_id(seg.gen_id), |page| {
        edit_page_rec(page, seg.gen_id, tid.ip_posid, |rec| Ok(Some(RecEdit::Flags((rec.flags | set) & !clear))))
    })
}
fn create_wbuf(rel: *mut HostRel, st: &F1TblRel, seen: u64, flags: u16) -> Result<(u32, u32, u64), SiftError> {
    let mut waited = false;
    let (mut first, mut vblock, mut newgen) = (INVALID_BLOCK_NUMBER, 0u32, 0u64);
    let mut old_seg = None;
    loop {
        active_lock_reload(rel, st)?;
        let nsegs = st.dir_nsegs();
        let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as i32;
        let act = st.find_open_wbuf();
        let act_gen = act.map_or(0, |(_, e)| e.generation);
        if act_gen == seen {
            if (nsegs >= max_segs - 2 || st.dir_backpressure()) && !waited {
                active_unlock(rel)?;
                waited = true;
                let oldest = crate::table::f2::pg::oldest_xid(rel)?;
                let steps = if f1_opt_int_rs(st.opts.get(), SIFT_TBL_OPT_BACKPRESSURE) != 0 {
                    SIFT_TBL_ROOM_STEPS
                } else {
                    SIFT_TBL_SETTLE_STEPS
                };
                let _ = settle_rs(rel, st.as_host(), oldest, true, steps)?;
                continue;
            }
            if nsegs >= max_segs - 2 {
                crate::table::f2::pg::unlock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
                // SAFETY: `rel` is open.
                let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
                let lkb = f1_opt_int_rs(st.opts.get(), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
                let mb = ((max_segs - 2) as u64 * (lkb as u64) / 1024) as i32;
                return Err(raise_pg_err(
                    TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                    &format!("sift_table \"{rname}\" has {nsegs} segments"),
                    Some(&format!(
                        "Too many write buffers waiting for promotion: a write buffer that holds a deleted row VACUUM has not seen, or a speculative insertion, is promoted only after that is settled, and about {mb} MB of rows are in write buffers like that."
                    )),
                    Some("Run VACUUM on the table, or end the transaction that wrote them."),
                ));
            }
            let step = (|| -> Result<(u32, u32, u64), SiftError> {
                let vcap = st.wbuf_vcap();
                #[cfg(feature = "testing")]
                let lkb = f1_opt_int_rs(st.opts.get(), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
                old_seg = act.map(|(_, e)| e);
                let next_vb = st.dir_next_vb();
                #[cfg(feature = "testing")]
                // SAFETY: `sift_tbl_vblock_floor` is a plain `c_int` GUC.
                let floor = unsafe { crate::dml::load_ring::sift_tbl_vblock_floor as u64 };
                #[cfg(not(feature = "testing"))]
                let floor = 0u64;
                let align = u64::from(SIFT_TBL_VBLOCKS_SB);
                let vbase = (next_vb.max(floor) + align - 1) & !(align - 1);
                // SAFETY: C string literal.
                let max_vb =
                    unsafe { crate::c::sift_host_limit_get(c"table_vblocks".as_ptr(), i64::from(u32::MAX - 1)) } as u64;
                if vbase + u64::from(vcap) > max_vb {
                    return Err(tid_exhausted(rel));
                }
                // SAFETY: `rel` is open.
                let gen_id = unsafe { sift_store_new_gen(rel) };
                // SAFETY: `rel` is open.
                let hb = unsafe { sift_alloc_page(rel, u32::from(SIFT_PT_WBUFHEADER), gen_id) };
                // SAFETY: `rel` is open.
                let db = unsafe { sift_alloc_page(rel, u32::from(SIFT_PT_WBUFDATA), gen_id) };
                let hb_blk = crate::table::f2::pg::buffer_page(hb)?.block;
                let db_blk = crate::table::f2::pg::buffer_page(db)?.block;
                let mut xs = [0u8; 80];
                crate::table::f2::pg::xlog_start(rel, xs.as_mut_ptr().cast())?;
                let hp = crate::table::f2::pg::xlog_register(xs.as_mut_ptr().cast(), 0, hb)?;
                let dp = crate::table::f2::pg::xlog_register(xs.as_mut_ptr().cast(), 0, db)?;
                #[cfg(not(feature = "testing"))]
                let hdr_vcap = vcap;
                #[cfg(feature = "testing")]
                let hdr_vcap = if lkb < SIFT_TBL_WBUF_MIN_KB {
                    vcap.min(((lkb * 1024 / BLCKSZ as i32).max(1)) as u32)
                } else {
                    vcap
                };
                // SAFETY: `hp` and `dp` are pinned exclusive buffers registered for generic WAL.
                unsafe {
                    sift_lane_init_header(hp.cast(), gen_id, db_blk, 1);
                    WbufHeader::init(&mut *hp.cast(), vbase, hdr_vcap, db_blk);
                    init_data_page_rs(dp.cast(), vbase as u32, flags);
                }
                crate::table::f2::pg::xlog_finish(xs.as_mut_ptr().cast())?;
                // SAFETY: `hb` and `db` were pinned and locked by `sift_alloc_page`.
                unsafe {
                    UnlockReleaseBuffer(hb);
                    UnlockReleaseBuffer(db);
                }
                let mut fresh = CSiftSegEntry::default();
                fresh.generation = gen_id;
                fresh.kind = SIFT_SEG_WBUF_OPEN;
                fresh.flags = SIFT_TBL_SEG_WBUF;
                fresh.header_blk = hb_blk;
                fresh.sb_lo = (vbase / align) as u32;
                fresh.sb_hi = ((vbase + u64::from(vcap)) / align - 1) as u32;
                update_dir(rel, 1, |dir| {
                    dir.swap_active(act_gen, fresh);
                    dir.meta.sum_dl = vbase + u64::from(vcap);
                })?;
                Ok((db_blk, vbase as u32, gen_id))
            })();
            let _ = crate::table::f2::pg::unlock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK);
            let (f, vb, ng) = step?;
            first = f;
            vblock = vb;
            newgen = ng;
            break;
        }
        crate::table::f2::pg::unlock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
        break;
    }
    if let Some(old) = old_seg {
        #[cfg(feature = "testing")]
        // SAFETY: `sift_tbl_seal_gate` is a plain `c_int` GUC.
        crate::table::f2::pg::test_gate(unsafe { sift_tbl_seal_gate })?;
        // SAFETY: `rel` is open and `old` is a valid directory segment entry.
        unsafe { sift_lane_flag_sealed_pages(rel, &raw const old) };
    }
    refresh(rel, st)?;
    if old_seg.is_some() && f1_opt_bool_rs(st.opts.get(), SIFT_TBL_OPT_INLINE_PROMOTE) && !settle_async(rel, st)? {
        let oldest = crate::table::f2::pg::oldest_xid(rel)?;
        let _ = settle_rs(rel, st.as_host(), oldest, false, SIFT_TBL_SETTLE_STEPS)?;
    }
    if old_seg.is_some() {
        auto_defrag_tick(rel, st)?;
    }
    Ok((first, vblock, newgen))
}
pub(crate) fn close_wbuf(rel: *mut HostRel, st: &F1TblRel, minpages: u32) -> Result<(), SiftError> {
    refresh(rel, st)?;
    if !st.initialized.get() {
        return Ok(());
    }
    let Some((_, act)) = st.find_open_wbuf() else {
        return Ok(());
    };
    let act_gen = act.generation;
    // SAFETY: `rel` is open and no other code borrows `st`'s write buffers here.
    let (pages, segs) = unsafe { (f1_pages(rel), st.wbufs_mut()) };
    for seg in segs.iter_mut().filter(|seg| seg.gen_id == act_gen) {
        load_wbuf_rs(&pages, seg)?;
        if seg.npages < minpages {
            return Ok(());
        }
    }
    let _ = create_wbuf(rel, st, act_gen, 0)?;
    Ok(())
}
#[cfg(feature = "testing")]
pub(crate) fn close_wbuf_rs(rel: *mut HostRel, st: *mut HostTableState, minpages: u32) -> Result<(), SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    close_wbuf(rel, unsafe { F1TblRel::from_host(st) }, minpages)
}
fn lock_buf_page_meta(
    rel: *mut HostRel,
    blk: u32,
    lock_mode: c_int,
) -> Result<(c_int, Result<(*mut c_void, crate::table::f2::leaf_fast::PageMeta), SiftError>), SiftError> {
    let buf = crate::table::f2::pg::read_locked(rel, blk, lock_mode)?;
    let res = (|| -> Result<(*mut c_void, crate::table::f2::leaf_fast::PageMeta), SiftError> {
        let page = crate::table::f2::pg::buffer_page(buf)?.page;
        let meta = crate::table::f2::leaf_fast::page_meta(page.cast())?;
        Ok((page, meta))
    })();
    Ok((buf, res))
}
fn open_wbuf_tail(
    rel: *mut HostRel,
    act_gen: u64,
    hdr_blk: u32,
    want_vblock: bool,
) -> Result<Option<(u32, WbufHeader)>, SiftError> {
    let (hb, page_res) = lock_buf_page_meta(rel, hdr_blk, BUFFER_LOCK_SHARE)?;
    let open_res = (|| -> Result<Option<(u32, WbufHeader)>, SiftError> {
        let (hp, meta) = page_res?;
        if meta.is_new != 0 || meta.kind != u64::from(SIFT_PT_WBUFHEADER) || meta.generation != act_gen {
            return Ok(None);
        }
        // SAFETY: the buffer is pinned and share-locked until the closure returns.
        let page: &PageBytes = unsafe { &*hp.cast() };
        let header = WbufHeader::read(page)?;
        if want_vblock && header.is_full() {
            return Ok(None);
        }
        Ok(Some((u32_at(page, WBUF_TAIL_OFF), header)))
    })();
    // SAFETY: `hb` was pinned and share-locked by `lock_buf_page_meta`.
    unsafe { UnlockReleaseBuffer(hb) };
    open_res
}
pub(super) fn extend_wbuf_rs(
    rel: *mut HostRel,
    act_gen: u64,
    hdr_blk: u32,
    flags: u16,
    want_vblock: bool,
) -> Result<(u32, u32), SiftError> {
    let Some((tail, _)) = open_wbuf_tail(rel, act_gen, hdr_blk, want_vblock)? else {
        return Ok((INVALID_BLOCK_NUMBER, 0));
    };
    let lock_res = crate::table::f2::pg::lane_tail(rel, tail, act_gen)?;
    let cur = lock_res.buffer;
    if cur == 0 {
        return Ok((INVALID_BLOCK_NUMBER, 0));
    }
    let header = match open_wbuf_tail(rel, act_gen, hdr_blk, want_vblock) {
        Ok(Some((_, header))) => header,
        closed => {
            // SAFETY: `cur` was pinned and locked by `lane_tail`.
            unsafe { UnlockReleaseBuffer(cur) };
            return closed.map(|_| (INVALID_BLOCK_NUMBER, 0));
        }
    };
    let lane = lock_res.lane as i64;
    let mut lk = WbLink { flags, vblock: 0, header };
    let cb = if want_vblock { link_wb_cb as *mut u8 } else { link_tail_cb as *mut u8 };
    let cb_arg = if want_vblock { (&raw mut lk).cast() } else { ptr::null_mut() };
    let next_buf = crate::table::f2::pg::lane_grow(rel, cb.cast(), cb_arg, hdr_blk, act_gen, lane as i32, cur)?.buffer;
    let blk = crate::table::f2::pg::buffer_page(next_buf)?.block;
    // SAFETY: `next_buf` was pinned and locked by `lane_grow`.
    unsafe { UnlockReleaseBuffer(next_buf) };
    Ok((blk, lk.vblock))
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn append(
    rel: *mut HostRel,
    st: &F1TblRel,
    mtup: *mut c_void,
    xmin: u32,
    cmin: u32,
    token: u32,
    tid_out: &mut CItemPointerData,
    mut update: Option<&mut CSiftTomb>,
) -> Result<(), SiftError> {
    let t_len = tbl_q(crate::table::f2::leaf::Q_WAL_NEWLEN, mtup, ptr::null(), 0) as u32;
    let plan = plan_append_rec(t_len, token);
    let mut rec = CSiftTblRec { len: t_len, xmin, cmin, flags: plan.flags, inline_len: plan.inline_len, aux: 0, token };
    let need = plan.need;
    let mut ovf_gen = 0u64;
    let mut wide = false;
    loop {
        if st.tgt_blk.get() == INVALID_BLOCK_NUMBER || st.tgt_room.get() < need {
            loop {
                refresh(rel, st)?;
                let act = st.find_open_wbuf();
                if let Some((_, e)) = act {
                    let (blk, _) = extend_wbuf_rs(rel, e.generation, e.header_blk, 0, true)?;
                    if blk != INVALID_BLOCK_NUMBER {
                        st.set_target(e.generation, blk, OVF_PAYLOAD as usize);
                        break;
                    }
                }
                let (blk, _, ng) = create_wbuf(rel, st, act.map_or(0, |(_, e)| e.generation), 0)?;
                if blk != INVALID_BLOCK_NUMBER {
                    st.set_target(ng, blk, OVF_PAYLOAD as usize);
                    break;
                }
            }
        }
        let tgt_gen = st.tgt_gen.get();
        if (rec.flags & SIFT_TBL_REC_OVF) != 0 && ovf_gen != tgt_gen {
            let aux = write_overflow_rs(rel, st, tgt_gen, mtup)?;
            if aux == INVALID_BLOCK_NUMBER {
                st.tgt_blk.set(INVALID_BLOCK_NUMBER);
                continue;
            }
            rec.aux = aux;
            ovf_gen = tgt_gen;
            wide = (t_len + OVF_PAYLOAD - 1) / OVF_PAYLOAD >= st.wbuf_vcap();
        }
        let cur_blk = st.tgt_blk.get();
        let mut tomb = [0u8; 12];
        if let Some(upd) = update.as_deref_mut() {
            crate::table::f2::pg::tomb_prepare(
                rel,
                st.tomb_ptr().cast(),
                tomb.as_mut_ptr().cast(),
                ptr::from_mut(upd).cast(),
            )?;
        }
        let (buf, page_res) = lock_buf_page_meta(rel, cur_blk, BUFFER_LOCK_EXCLUSIVE)?;
        let put_res = (|| -> Result<Option<u64>, SiftError> {
            let (page, pm) = page_res?;
            let (is_new, ptype, pgen, pused) = (pm.is_new != 0, pm.kind as u16, pm.generation, pm.used as u32);
            // SAFETY: `page` is an exclusive-locked 8 kB buffer; `SiftTblPageHdr` begins at `SIFT_PAGE_DATA_OFFSET`.
            let hdr = unsafe { &mut *page.cast::<u8>().add(SIFT_PAGE_DATA_OFFSET).cast::<SiftTblPageHdr>() };
            let (pflags, nrows) = if !is_new { (hdr.flags, hdr.nrows) } else { (0, 0) };
            if !is_new
                && ptype == SIFT_PT_WBUFDATA
                && (pflags & (SIFT_TBL_PAGE_SEALED | SIFT_TBL_PAGE_OVFDATA)) == 0
                && u32::from(nrows) < SIFT_TBL_MAX_OFF
                && pused + (need as u32) <= (SIFT_PAGE_PAYLOAD as u32)
                && pgen == tgt_gen
            {
                let mut ed = [0u8; 232 * 3];
                crate::table::f2::pg::edit_begin(ed.as_mut_ptr().cast(), SIFT_PAGE_DATA_OFFSET + 16, buf)?;
                crate::table::f2::pg::edit_extra(
                    ed.as_mut_ptr().cast(),
                    SIFT_PAGE_DATA_OFFSET + 16 + usize::from(nrows) * 2,
                    2,
                )?;
                // SAFETY: `pused + need <= SIFT_PAGE_PAYLOAD`, so `[pused..pused + need]` fits in the pinned page.
                unsafe {
                    let at = page.cast::<u8>().add(SIFT_PAGE_DATA_OFFSET + pused as usize);
                    sift_pg_base::zero::zero_slice(at, need);
                    ptr::write_unaligned(at.cast::<CSiftTblRec>(), rec);
                    if rec.inline_len > 0 {
                        sift_pg_base::guard::copy_opt(
                            mtup.cast::<u8>(),
                            at.add(size_of::<CSiftTblRec>()),
                            usize::from(rec.inline_len),
                        );
                    }
                }
                hdr.slot[usize::from(nrows)] = pused as u16;
                hdr.nrows = nrows + 1;
                let off = u32::from(nrows) + 1;
                crate::table::f2::leaf_fast::set_page_used(page.cast(), u64::from(pused + need as u32))?;
                let room = if off == SIFT_TBL_MAX_OFF {
                    0
                } else {
                    crate::table::f2::leaf_fast::page_space(page.cast())? as usize
                };
                st.tgt_room.set(room);
                let tid = CItemPointerData::new(hdr.vblock, off as u16);
                let key = tid_key(tid);
                let has_upd = update.is_some();
                if let Some(upd) = update.as_deref_mut() {
                    upd.succ = key;
                    crate::table::f2::pg::tomb_edit(
                        tomb.as_mut_ptr().cast(),
                        ptr::from_mut(upd).cast(),
                        ed[232..].as_mut_ptr().cast(),
                    )?;
                }
                crate::table::f2::pg::edit_end(rel, ed.as_mut_ptr().cast(), if has_upd { 3 } else { 1 })?;
                return Ok(Some(key));
            }
            Ok(None)
        })();
        // SAFETY: `buf` was pinned and exclusive-locked by `lock_buf_page_meta`.
        unsafe { UnlockReleaseBuffer(buf) };
        if update.is_some() {
            if put_res.as_ref().is_ok_and(Option::is_some) {
                st.tomb_inc_written();
            }
            let _ = crate::table::f2::pg::tomb_release(rel, tomb.as_mut_ptr().cast());
        }
        if let Some(key) = put_res? {
            *tid_out = key_tid(key);
            if wide {
                close_wbuf(rel, st, 0)?;
            }
            return Ok(());
        }
        st.tgt_blk.set(INVALID_BLOCK_NUMBER);
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_rs(
    rel: *mut HostRel,
    st: *mut HostTableState,
    mtup: *mut c_void,
    xmin: u32,
    cmin: u32,
    token: u32,
    tid_out: &mut CItemPointerData,
    update: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller passes live state `st` and either null or a live `CSiftTomb` in `update`.
    let (st, upd) = unsafe { (F1TblRel::from_host(st), update.cast::<CSiftTomb>().as_mut()) };
    append(rel, st, mtup, xmin, cmin, token, tid_out, upd)
}
pub(crate) use crate::dml::core_fetch::{
    fetch_lazy_rs, fetch_row_rs, free_row_rs, read_wbuf_page_copy_rs, rec_row, rec_version, slot_locate_rs,
    store_tuple_free_rs, write_overflow_rs,
};
pub(super) fn tid_exhausted(rel: *mut HostRel) -> SiftError {
    // SAFETY: `rel` is open.
    let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
    raise_pg_err(
        TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
        &format!("sift_table \"{rname}\" exhausted its TIDs"),
        None,
        Some("Run VACUUM FULL on the table."),
    )
}
