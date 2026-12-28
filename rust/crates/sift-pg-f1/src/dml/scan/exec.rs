use crate::abi::consts::SIFT_TBL_VER_NONE;
use crate::dml::am_slot::{slot_is_lazy_rs, slot_store_group_rs};
use crate::dml::c_prims::{
    CSiftTblScanState, MemoryContextSwitchTo, dir_off, emit_pg_msg, isolation_is_serializable,
    mcxt_create_default, mcxt_create_small, mcxt_delete, mcxt_reg_cb, mcxt_reset, ptr_at, rd_at,
    rel_off, scan_off, wr_at,
};
use crate::dml::core::{
    fetch_lazy_rs, fetch_tuple_rs, free_row_rs, refresh_rs, rowver_init, rowver_tuple_rs,
    slot_locate_rs, store_tuple_free_rs,
};
use crate::dml::core_orch::{
    sift_tbl_page_rec, sift_tbl_vers_build, sift_tbl_vers_page, sift_tbl_vers_sb, tbl_rel_impl,
    zero_row_ver,
};
use crate::dml::fetch::sift_rs_f1_fetch_visible;
use crate::dml::gscan_exec::{
    GscanState, gscan_begin_rs, gscan_cursor_rs, gscan_end_rs, gscan_tuple_rs, gscan_want_rs,
};
use crate::dml::leaf::{
    BLCKSZ, CSiftTblRec, CSiftTblScanSeg, CSiftTblSeg, SIFT_OFFMASK_WORDS, SIFT_SB_PAGES, key_tid,
    tid_key,
};
use crate::dml::mvcc::{
    CSiftTblDel, CSiftTblRowVer, sift_tbl_chain_skip, sift_tbl_del_state, sift_tbl_deleted_by_self,
    sift_tbl_hot_next, sift_tbl_inserted_visible, sift_tbl_visible, sift_tbl_xid_removable,
};
use crate::dml::scan::reader::{sift_rs_f1_offmask_andnot_count, sift_rs_f1_offmask_popcount};
use crate::dml::scan::{
    sift_rs_f1_scan_close_state, sift_rs_f1_scan_free, sift_rs_f1_scan_in_groups,
    sift_rs_f1_scan_new, sift_rs_f1_scan_next_ver, sift_rs_f1_scan_open_state,
};
use crate::dml::table::CSiftTblVerPage;
use crate::dml::vac_exec::{auto_defrag_tick_rs, scan_note_rs};
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::store::types::CSiftSegEntry;
use crate::table::common::{
    TABLE_ERR_INTERNAL, pg_alloc_in, raise_pg_err, tbl_pg_cptr, tbl_pg_ptr, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{Q_REL_OID, pfree, tbl_q};
use crate::tomb::entry::{sift_tomb_deleted_offsets, sift_tomb_sync, sift_tomb_sync_at};
use crate::tomb::runtime::sift_tomb_has_hot;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_maint::tomb::SNAPSHOT_MVCC;
use std::cell::RefCell;
const SIFT_TBL_VER_ROWS: c_int = 2;
const SIFT_TBL_DEL_DELETED: c_int = 3;
const SIFT_TBL_DEL_UPDATED: c_int = 4;
const SO_TEMP_SNAPSHOT: u32 = 1 << 9;
use crate::abi::engine::PG_ELEVEL_DEBUG1 as PG_DEBUG1;
use crate::leaf::ops_vtables::sift_tbl_f1_ops;
static PAR_HOOKED: AtomicBool = AtomicBool::new(false);
sift_pg_base::pg_backend_local! {
    static PAR_IMAGES: RefCell<Vec<(u32, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
}
#[repr(C)]
pub(crate) struct F1FetchCtxRs {
    pub rel: *mut sift_abi::HostRel,
    pub st: *mut sift_abi::HostTableState,
    pub snap: *mut sift_abi::HostSnap,
    pub slot: *mut sift_abi::HostSlot,
    pub sync: bool,
}
#[repr(C)]
pub(crate) struct F1BuildCtxRs {
    pub rel: *mut sift_abi::HostRel,
    pub st: *mut sift_abi::HostTableState,
    pub rv: *const CSiftTblRowVer,
    pub oldest: u32,
    pub anyvisible: bool,
    pub mvcc: bool,
    pub snap: *mut sift_abi::HostSnap,
}
#[repr(C)]
struct F1FetchRs {
    rel: *mut sift_abi::HostRel,
    header_room: [usize; 2], // the rest of C's `SiftTblFetchHeader`, filled by the table dispatch
    parent: *mut sift_abi::HostMemCtx,
    cxt: *mut sift_abi::HostMemCtx,
    st: *mut sift_abi::HostTableState,
    ss: CSiftTblScanState,
    vend: u32,
    fresh: bool,
}
#[repr(C)]
struct F1ScanRsBox {
    rs: *mut c_void,
}
#[inline]
fn maxalign(x: usize) -> usize {
    (x + 7) & !7
}
#[inline]
fn dir_bytes_rs(dir: *const c_void) -> usize {
    let nsegs = unsafe { rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize };
    dir_off::SEGS + nsegs * size_of::<CSiftSegEntry>()
}
#[inline]
fn par_segs_at(dir_len: usize) -> usize {
    maxalign(scan_off::par(scan_off::PAR_DATA) + dir_len)
}
#[inline]
pub(crate) fn seg_map_rs<'a>(
    map: &'a mut CSiftTblSeg,
    seg: &CSiftTblScanSeg,
) -> &'a mut CSiftTblSeg {
    if map.gen_id != seg.generation {
        map.gen_id = seg.generation;
        map.hdr = seg.hdr;
        map.vbase = seg.vbase;
        map.vcap = u32::from(seg.vcap);
        map.npages = 0;
    }
    map
}
fn snap_segs_rs(
    rel: *mut sift_abi::HostRel,
    st: *const sift_abi::HostTableState,
    segs: *mut CSiftTblScanSeg,
    map: &mut CSiftTblSeg,
) -> Result<u32, SiftError> {
    let nwbuf = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize };
    let wbuf: *const CSiftTblSeg = unsafe { rd_at(st, rel_off::WBUF) };
    let mut pages = 0u32;
    for i in (0..nwbuf).rev() {
        let w = unsafe { &*wbuf.add(i) };
        let s = CSiftTblScanSeg {
            generation: w.gen_id,
            hdr: w.hdr,
            vbase: w.vbase,
            vcap: w.vcap as u16,
            npages: 0,
        };
        unsafe { *segs.add(i) = s };
        let m = seg_map_rs(map, &s);
        crate::dml::stor_direct::reset_segment(rel.cast(), (m as *mut CSiftTblSeg).cast())?;
        unsafe { (*segs.add(i)).npages = m.npages as u16 };
        pages += m.npages;
    }
    Ok(pages)
}
unsafe extern "C" fn par_xact_end_cb(_ev: c_int, _arg: *mut c_void) {
    PAR_IMAGES.with(|q| q.borrow_mut().clear());
}
unsafe extern "C" fn par_subxact_end_cb(ev: c_int, _m: u32, _p: u32, _arg: *mut c_void) {
    if ev == 2 {
        PAR_IMAGES.with(|q| q.borrow_mut().clear());
    }
}
unsafe extern "C" fn scan_rs_drop_cb(box_ptr: *mut c_void) {
    if !box_ptr.is_null() {
        let bx = unsafe { &mut *box_ptr.cast::<F1ScanRsBox>() };
        if !bx.rs.is_null() {
            unsafe { sift_rs_f1_scan_free(bx.rs.cast()) };
            bx.rs = ptr::null_mut();
        }
    }
}
/* ---- Parallel scan ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_parallelscan_estimate(rel: *mut sift_abi::HostRel) -> usize {
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st.cast())?;
            let hook = !PAR_HOOKED.swap(true, Ordering::Relaxed);
            crate::table::f2::leaf_fast::register_callbacks(
                i64::from(hook),
                (par_xact_end_cb as *mut u8).cast(),
                (par_subxact_end_cb as *mut u8).cast(),
            )?;
            let dir: *const c_void = rd_at(st, rel_off::DIR);
            let dir_len = dir_bytes_rs(dir);
            let nwbuf = rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize;
            let total = par_segs_at(dir_len) + nwbuf * size_of::<CSiftTblScanSeg>();
            let mut img = vec![0u8; total];
            wr_at::<c_int>(
                img.as_mut_ptr(),
                scan_off::par(scan_off::PAR_NSEGS),
                nwbuf as i32,
            );
            wr_at::<usize>(
                img.as_mut_ptr(),
                scan_off::par(scan_off::PAR_DIR_LEN),
                dir_len,
            );
            ptr::copy_nonoverlapping(
                dir.cast::<u8>(),
                img.as_mut_ptr().add(scan_off::par(scan_off::PAR_DATA)),
                dir_len,
            );
            let seg_ptr = img
                .as_mut_ptr()
                .add(par_segs_at(dir_len))
                .cast::<CSiftTblScanSeg>();
            let mut map = CSiftTblSeg::default();
            let pages = snap_segs_rs(rel, st.cast(), seg_ptr, &mut map)?;
            let next_vb: u64 = rd_at(dir, dir_off::META_NEXT_VB);
            let nunits = u64::from(pages) + next_vb / u64::from(SIFT_SB_PAGES) + 1;
            wr_at::<u64>(
                img.as_mut_ptr(),
                scan_off::par(scan_off::PAR_NWBUF),
                u64::from(pages),
            );
            wr_at::<u64>(
                img.as_mut_ptr(),
                scan_off::par(scan_off::PAR_NUNITS),
                nunits,
            );
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
            PAR_IMAGES.with(|q| q.borrow_mut().push((relid, img)));
            Ok(total)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_parallelscan_initialize(
    rel: *mut sift_abi::HostRel,
    pscan: *mut c_void,
) -> usize {
    unsafe {
        tbl_pg_val(rel, || {
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
            let img = PAR_IMAGES.with(|q| {
                let mut v = q.borrow_mut();
                v.iter()
                    .position(|(r, _)| *r == relid)
                    .map(|i| v.remove(i).1)
            });
            let Some(buf) = img else {
                return Err(raise_pg_err(
                    TABLE_ERR_INTERNAL,
                    "sift_table: a parallel scan is initialized without the image its size was taken from",
                    None,
                    None,
                ));
            };
            let len = buf.len();
            ptr::copy_nonoverlapping(buf.as_ptr(), pscan.cast::<u8>(), len);
            crate::table::f2::pg::init_parallel(pscan, rel)?;
            let next_p =
                ptr_at(pscan.cast(), scan_off::par(scan_off::PAR_NEXT)).cast::<AtomicU64>();
            (*next_p).store(0, Ordering::Relaxed);
            #[cfg(feature = "testing")]
            crate::leaf::pg::open_gate()?;
            Ok(len)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_parallelscan_reinitialize(
    _rel: *mut sift_abi::HostRel,
    pscan: *mut c_void,
) {
    unsafe {
        let next_p = ptr_at(pscan.cast(), scan_off::par(scan_off::PAR_NEXT)).cast::<AtomicU64>();
        (*next_p).store(0, Ordering::Relaxed);
    }
}
/* ---- Scan lifecycle ---- */
fn scan_open_state_rs(rel: *mut sift_abi::HostRel, s: *mut c_void) -> Result<(), SiftError> {
    let st: *mut sift_abi::HostTableState = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_ST)) };
    refresh_rs(rel, st)?;
    let par: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_PAR)) };
    let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
    let (nseg, ndpages, nunits, nwbuf_par) = if !par.is_null() {
        let dir_len: usize = unsafe { rd_at(par, scan_off::par(scan_off::PAR_DIR_LEN)) };
        let dir = unsafe { ptr_at(par.cast(), scan_off::par(scan_off::PAR_DATA)) };
        unsafe { sift_tomb_sync_at(rel, tomb_ptr.cast(), dir) };
        let seg = unsafe { ptr_at(par.cast(), par_segs_at(dir_len)) };
        let ns: c_int = unsafe { rd_at(par, scan_off::par(scan_off::PAR_NSEGS)) };
        let np: u64 = unsafe { rd_at(par, scan_off::par(scan_off::PAR_NWBUF)) };
        let nu: u64 = unsafe { rd_at(par, scan_off::par(scan_off::PAR_NUNITS)) };
        unsafe {
            wr_at(s, scan_off::scan(scan_off::SCAN_DIR), dir);
            wr_at(s, scan_off::scan(scan_off::SCAN_SEG), seg);
            wr_at(s, scan_off::scan(scan_off::SCAN_NSEG), ns);
            wr_at(s, scan_off::scan(scan_off::SCAN_NDPAGES), np as u32);
        }
        (ns, np as u32, nu, np)
    } else {
        let nw = unsafe { rd_at::<c_int>(st, rel_off::NWBUF).max(0) };
        let seg = pg_alloc_in(
            ptr::null_mut(),
            (nw as usize).max(1) * size_of::<CSiftTblScanSeg>(),
            false,
        )?
        .cast::<CSiftTblScanSeg>();
        unsafe { sift_tomb_sync(rel, tomb_ptr.cast()) };
        let st_dir: *mut c_void = unsafe { rd_at(st, rel_off::DIR) };
        let dir = crate::table::f2::pg::dir_copy(st_dir.cast())?;
        let map = unsafe {
            &mut *ptr_at(s.cast(), scan_off::scan(scan_off::SCAN_MAP)).cast::<CSiftTblSeg>()
        };
        let np = snap_segs_rs(rel, st, seg, map)?;
        unsafe {
            wr_at(s, scan_off::scan(scan_off::SCAN_DIR), dir);
            wr_at(s, scan_off::scan(scan_off::SCAN_SEG), seg);
            wr_at(s, scan_off::scan(scan_off::SCAN_NSEG), nw);
            wr_at(s, scan_off::scan(scan_off::SCAN_NDPAGES), np);
        }
        (nw, np, 0, 0)
    };
    unsafe {
        ptr::write_bytes(
            ptr_at(s.cast(), scan_off::scan(scan_off::SCAN_CURSOR)).cast::<u8>(),
            0,
            48,
        );
        wr_at::<*mut c_void>(s, scan_off::scan(scan_off::SCAN_CUR), ptr::null_mut());
    }
    let rs: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_RS)) };
    unsafe {
        sift_rs_f1_scan_open_state(rs.cast(), nseg, ndpages, !par.is_null(), nunits, nwbuf_par)
    };
    Ok(())
}
fn scan_close_state_rs(s: *mut c_void, rescan: bool) -> Result<(), SiftError> {
    let rs: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_RS)) };
    let mut rev = 0u64;
    unsafe { sift_rs_f1_scan_close_state(rs.cast(), rescan, &mut rev) };
    let g: *mut GscanState = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_G)) };
    let cur = unsafe { ptr_at(s.cast(), scan_off::scan(scan_off::SCAN_CURSOR)) };
    let reqs: u64 = unsafe { rd_at(cur, 16) };
    let cmps: u64 = unsafe { rd_at(cur, 24) };
    let trs: u64 = unsafe { rd_at(cur, 32) };
    let nseg: c_int = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_NSEG)) };
    let map_sz = size_of::<CSiftTblSeg>() + (nseg.max(0) as usize) * size_of::<CSiftTblScanSeg>();
    let _ = emit_pg_msg(
        PG_DEBUG1,
        &format!(
            "sift_table buffer walk pages={reqs} comparisons={cmps} transitions={trs} reversals={rev} map={map_sz}"
        ),
        None,
        None,
    );
    let par: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_PAR)) };
    if par.is_null() {
        let seg: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_SEG)) };
        let dir: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_DIR)) };
        if !seg.is_null() {
            unsafe { pfree(seg.cast()) };
        }
        if !dir.is_null() {
            unsafe { pfree(dir.cast()) };
        }
    }
    unsafe {
        wr_at::<*mut c_void>(s, scan_off::scan(scan_off::SCAN_SEG), ptr::null_mut());
        wr_at::<*mut c_void>(s, scan_off::scan(scan_off::SCAN_G), ptr::null_mut());
    }
    if !g.is_null() {
        gscan_end_rs(g)?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_begin(
    rel: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    nkeys: c_int,
    key: *mut sift_abi::handles::ScanKeyData,
    pscan: *mut c_void,
    flags: u32,
) -> *mut c_void {
    unsafe {
        tbl_pg_ptr(rel, || {
            let st = tbl_rel_impl(rel)?;
            auto_defrag_tick_rs(rel, st.cast())?;
            let rs = sift_rs_f1_scan_new();
            let s = pg_alloc_in(ptr::null_mut(), scan_off::scan_size(), true)?;
            ptr::write_bytes(s.cast::<u8>(), 0, scan_off::scan_size());
            let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
            wr_at(s, scan_off::BASE_RS_RD, rel);
            wr_at(
                s,
                scan_off::scan(scan_off::SCAN_OPS),
                &raw const sift_tbl_f1_ops,
            );
            wr_at(s, scan_off::scan(scan_off::SCAN_DESC), desc);
            wr_at(s, scan_off::BASE_RS_SNAPSHOT, snapshot);
            wr_at(s, scan_off::BASE_RS_NKEYS, nkeys);
            wr_at(s, scan_off::BASE_RS_KEY, key);
            wr_at(s, scan_off::base_rs_flags(), flags);
            wr_at(s, scan_off::base_rs_parallel(), pscan);
            wr_at(s, scan_off::scan(scan_off::SCAN_PAR), pscan);
            if !snapshot.is_null() {
                let stype: c_int = rd_at(snapshot, 0);
                if stype == SNAPSHOT_MVCC {
                    let reg = crate::table::f2::pg::register_snapshot(snapshot)?;
                    wr_at(s, scan_off::BASE_RS_SNAPSHOT, reg);
                    wr_at::<bool>(s, scan_off::scan(scan_off::SCAN_SNAP_REG), true);
                }
                crate::table::f2::pg::predicate_lock(rel, snapshot)?;
            }
            wr_at(s, scan_off::scan(scan_off::SCAN_ST), st);
            crate::table::f2::pg::count_scan(rel)?;
            let copy = pg_alloc_in(ptr::null_mut(), BLCKSZ, false)?;
            let rowcxt = mcxt_create_default(ptr::null_mut())?;
            let bx = pg_alloc_in(ptr::null_mut(), size_of::<F1ScanRsBox>(), false)?
                .cast::<F1ScanRsBox>();
            (*bx).rs = rs;
            let chunk_cx = crate::table::f2::pg::chunk_context(s.cast())?;
            mcxt_reg_cb(chunk_cx.cast(), scan_rs_drop_cb, bx.cast())?;
            wr_at(s, scan_off::scan(scan_off::SCAN_COPY), copy);
            wr_at(s, scan_off::scan(scan_off::SCAN_ROWCXT), rowcxt);
            wr_at(s, scan_off::scan(scan_off::SCAN_RS), rs);
            wr_at(s, scan_off::scan(scan_off::SCAN_RS_BOX), bx);
            scan_open_state_rs(rel, s.cast())?;
            scan_note_rs(rel, st)?;
            Ok(s.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_end(scan: *mut sift_abi::handles::SiftAggScan) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            crate::table::f2::pg::end_bitmap(scan.cast())?;
            let snap: *mut sift_abi::HostSnap = rd_at(scan, scan_off::BASE_RS_SNAPSHOT);
            let flags: u32 = rd_at(scan, scan_off::base_rs_flags());
            if rd_at::<bool>(scan, scan_off::scan(scan_off::SCAN_SNAP_REG)) {
                crate::table::f2::pg::unregister_snapshot(snap)?;
            }
            if (flags & SO_TEMP_SNAPSHOT) != 0 {
                crate::table::f2::pg::unregister_snapshot(snap)?;
            }
            scan_close_state_rs(scan.cast(), false)?;
            let rs_box: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_RS_BOX));
            scan_rs_drop_cb(rs_box);
            wr_at::<*mut c_void>(scan, scan_off::scan(scan_off::SCAN_RS), ptr::null_mut());
            let copy: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_COPY));
            let rowcxt: *mut sift_abi::HostMemCtx =
                rd_at(scan, scan_off::scan(scan_off::SCAN_ROWCXT));
            pfree(copy.cast());
            mcxt_delete(rowcxt)?;
            pfree(scan.cast());
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_rescan(
    scan: *mut sift_abi::handles::SiftAggScan,
    _key: *mut sift_abi::handles::ScanKeyData,
    _sp: bool,
    _as: bool,
    _asyn: bool,
    _ap: bool,
) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let rel: *mut sift_abi::HostRel = rd_at(scan, scan_off::BASE_RS_RD);
            crate::table::f2::pg::end_bitmap(scan.cast())?;
            scan_close_state_rs(scan.cast(), true)?;
            scan_open_state_rs(rel, scan.cast())
        });
    }
}
pub(crate) fn ensure_scan_gscan_rs(
    s: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) -> Result<*mut GscanState, SiftError> {
    let cur_g: *mut GscanState = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_G)) };
    if !cur_g.is_null() {
        return Ok(cur_g);
    }
    let rel: *mut sift_abi::HostRel = unsafe { rd_at(s, scan_off::BASE_RS_RD) };
    let desc: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_DESC)) };
    let st: *mut sift_abi::HostTableState = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_ST)) };
    let dir: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_DIR)) };
    let want: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_WANT)) };
    let chunk_cx = crate::table::f2::pg::chunk_context(s)?;
    let old_cx = unsafe { MemoryContextSwitchTo(chunk_cx.cast()) };
    let g_res = gscan_begin_rs(rel, desc.cast(), st, dir, snap, u32::MAX);
    unsafe { MemoryContextSwitchTo(old_cx) };
    let g = g_res?;
    gscan_want_rs(g, want);
    unsafe { wr_at(s, scan_off::scan(scan_off::SCAN_G), g) };
    Ok(g)
}
fn scan_version_tuple_rs(
    rel: *mut sift_abi::HostRel,
    s: *mut c_void,
    in_groups: bool,
    rv: &mut CSiftTblRowVer,
) -> Result<*mut c_void, SiftError> {
    if in_groups {
        let g: *mut GscanState = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_G)) };
        return gscan_tuple_rs(g);
    }
    let rec: *const CSiftTblRec = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_REC)) };
    let cur: *const CSiftTblScanSeg = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_CUR)) };
    let cur_gen = unsafe { (*cur).generation };
    let tid = key_tid(rv.key);
    rowver_tuple_rs(rel, rv, rec, cur_gen, tid)?;
    Ok(rv.tuple.cast())
}
pub(crate) fn scan_store_rs(
    rel: *mut sift_abi::HostRel,
    s: *mut c_void,
    rv: &mut CSiftTblRowVer,
    slot: *mut sift_abi::HostSlot,
) -> Result<(), SiftError> {
    let rs: *mut c_void = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_RS)) };
    let in_groups = unsafe { sift_rs_f1_scan_in_groups(rs.cast()) };
    if in_groups && slot_is_lazy_rs(slot) {
        let g: *mut GscanState = unsafe { rd_at(s, scan_off::scan(scan_off::SCAN_G)) };
        let (tok, tid, pos) = gscan_cursor_rs(g);
        slot_store_group_rs(slot, rel, tid, g, tok, pos)
    } else {
        let tup = scan_version_tuple_rs(rel, s, in_groups, rv)?;
        store_tuple_free_rs(slot, tup)
    }
}
pub(crate) fn scan_next_stored_rs(
    scan: *mut sift_abi::HostIndexScan,
    rv: &mut CSiftTblRowVer,
) -> Result<bool, SiftError> {
    let rel: *mut sift_abi::HostRel = unsafe { rd_at(scan, scan_off::BASE_RS_RD) };
    let rs: *mut c_void = unsafe { rd_at(scan, scan_off::scan(scan_off::SCAN_RS)) };
    let mut errctx = [0u64; 25];
    let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
    unsafe { sift_errctx_push(errctx.as_mut_ptr().cast(), relid) };
    let mut found = false;
    let res: Result<(), SiftError> = (|| {
        unsafe {
            sift_rs_f1_scan_next_ver(rs.cast(), scan, rv as *mut CSiftTblRowVer, &mut found)
        }?;
        if found {
            let in_groups = unsafe { sift_rs_f1_scan_in_groups(rs.cast()) };
            rv.tuple = scan_version_tuple_rs(rel, scan.cast(), in_groups, rv)?.cast();
        }
        Ok(())
    })();
    unsafe { sift_errctx_pop(errctx.as_mut_ptr().cast()) };
    res?;
    Ok(found)
}
/* ---- Index fetch, visibility filter, chains, tuple ops ---- */
pub unsafe extern "C" fn sift_rs_f1_index_fetch_begin(
    rel: *mut sift_abi::HostRel,
) -> *mut sift_abi::handles::IndexFetchTableData {
    unsafe {
        tbl_pg_ptr(rel, || {
            let st = tbl_rel_impl(rel)?;
            auto_defrag_tick_rs(rel, st.cast())?;
            refresh_rs(rel, st.cast())?;
            let tomb_ptr = ptr_at(st.cast(), rel_off::TOMB);
            sift_tomb_sync(rel, tomb_ptr.cast());
            let f = pg_alloc_in(ptr::null_mut(), size_of::<F1FetchRs>(), true)?.cast::<F1FetchRs>();
            ptr::write_bytes(f.cast::<u8>(), 0, size_of::<F1FetchRs>());
            let cur_cx = tbl_q(
                crate::dml::leaf::Q_F1_VAC_FIELDS,
                ptr::null(),
                ptr::null(),
                1,
            ) as usize as *mut u8;
            (*f).rel = rel;
            (*f).parent = cur_cx.cast();
            (*f).st = st.cast();
            (*f).fresh = true;
            Ok(f.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_index_fetch_reset(data: *mut u8) {
    let f = unsafe { &mut *data.cast::<F1FetchRs>() };
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            refresh_rs(f.rel, f.st)?;
            let tomb_ptr = ptr_at(f.st.cast(), rel_off::TOMB);
            sift_tomb_sync(f.rel, tomb_ptr.cast());
            f.fresh = true;
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_index_fetch_end(data: *mut u8) {
    let f = unsafe { &mut *data.cast::<F1FetchRs>() };
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            if !f.cxt.is_null() {
                mcxt_delete(f.cxt)?;
            }
            pfree(data.cast());
            Ok(())
        });
    }
}
pub(crate) fn fetch_version_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    tid: CItemPointerData,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
) -> Result<(bool, bool), SiftError> {
    if unsafe { sift_tbl_deleted_by_self(st, snap, tid_key(tid)) } {
        return Ok((false, false));
    }
    let mut rv = zero_row_ver();
    if !fetch_lazy_rs(rel, st, tid, &mut rv)? {
        return Ok((false, true));
    }
    if !unsafe { sift_tbl_visible(rel, st, snap, &rv) } {
        let mut dead = false;
        let _ = unsafe { sift_tbl_inserted_visible(snap, &rv, &mut dead) };
        if !dead {
            let mut del = CSiftTblDel::default();
            unsafe { sift_tbl_del_state(st, rv.key, &mut del) };
            dead = (del.state == SIFT_TBL_DEL_DELETED || del.state == SIFT_TBL_DEL_UPDATED)
                && sift_tbl_xid_removable(rel, del.xid);
        }
        free_row_rs(&mut rv);
        return Ok((false, dead));
    }
    if rv.tuple.is_null() && slot_is_lazy_rs(slot) && slot_locate_rs(slot, rel, st, tid)? {
        return Ok((true, false));
    }
    fetch_tuple_rs(rel, st, tid, &mut rv)?;
    store_tuple_free_rs(slot, rv.tuple.cast())?;
    Ok((true, false))
}
pub(crate) struct FetchVisibleRsArgs {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) st: *mut sift_abi::HostTableState,
    pub(crate) tid: CItemPointerData,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) slot: *mut sift_abi::HostSlot,
    pub(crate) all_dead: *mut bool,
    pub(crate) sync: bool,
    pub(crate) chain: bool,
}
pub(crate) fn fetch_visible_rs(
    FetchVisibleRsArgs {
        rel,
        st,
        tid,
        snap,
        slot,
        all_dead,
        sync,
        chain,
    }: FetchVisibleRsArgs,
) -> Result<bool, SiftError> {
    let mut fctx = F1FetchCtxRs {
        rel,
        st,
        snap,
        slot,
        sync,
    };
    crate::table::f2::pg::predicate_lock(rel, snap)?;
    let mut found = false;
    unsafe {
        sift_rs_f1_fetch_visible(
            (&raw mut fctx).cast(),
            tid_key(tid),
            chain,
            &mut found,
            all_dead,
        )
    }?;
    Ok(found)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_index_fetch_tuple(
    scan: *mut sift_abi::handles::IndexFetchTableData,
    tid: *mut CItemPointerData,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
    call_again: *mut bool,
    all_dead: *mut bool,
) -> bool {
    unsafe {
        *call_again = false;
        let f = &mut *scan.cast::<F1FetchRs>();
        let rel = f.rel;
        let st = f.st;
        tbl_pg_val(rel, || {
            let mut errctx = [0u64; 25];
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
            sift_errctx_push(errctx.as_mut_ptr().cast(), relid);
            let res: Result<bool, SiftError> = (|| {
                let fresh = f.fresh;
                if fresh && isolation_is_serializable() {
                    crate::table::f2::pg::predicate_lock(rel, snap)?;
                    refresh_rs(rel, st)?;
                    let tomb_ptr = ptr_at(st.cast(), rel_off::TOMB);
                    sift_tomb_sync(rel, tomb_ptr.cast());
                }
                f.fresh = false;
                fetch_visible_rs(FetchVisibleRsArgs {
                    rel,
                    st,
                    tid: *tid,
                    snap,
                    slot,
                    all_dead,
                    sync: !fresh,
                    chain: true,
                })
            })();
            sift_errctx_pop(errctx.as_mut_ptr().cast());
            res
        })
    }
}
#[repr(C)]
struct VblockTestRs {
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    snap: *mut sift_abi::HostSnap,
    copy: *mut u8,
    gen_id: u64,
    vp: CSiftTblVerPage,
    chain: bool,
}
fn chain_visible_rs(t: &VblockTestRs, mut key: u64) -> Result<bool, SiftError> {
    let tomb_ptr = unsafe { ptr_at(t.st.cast(), rel_off::TOMB) };
    let mut succ = 0u64;
    while t.chain
        && unsafe { sift_tomb_has_hot(tomb_ptr.cast()) }
        && unsafe { sift_tbl_hot_next(t.st, key, &mut succ) }
    {
        key = unsafe { sift_tbl_chain_skip(t.rel, t.st, t.snap, succ, ptr::null_mut()) };
        let mut rv = zero_row_ver();
        if !fetch_lazy_rs(t.rel, t.st, key_tid(key), &mut rv)? {
            continue;
        }
        let vis = unsafe { sift_tbl_visible(t.rel, t.st, t.snap, &rv) };
        free_row_rs(&mut rv);
        if vis {
            return Ok(true);
        }
    }
    Ok(false)
}
unsafe extern "C" fn vblock_tid_visible_cb(arg: *mut c_void, tid: *mut CItemPointerData) -> bool {
    unsafe {
        let t = &*arg.cast::<VblockTestRs>();
        let ip = *tid;
        tbl_pg_val(t.rel, || {
            if !t.copy.is_null() {
                let rec = sift_tbl_page_rec(t.copy, t.gen_id, u32::from(ip.ip_posid))
                    .cast::<CSiftTblRec>();
                if !rec.is_null() {
                    let mut rv = zero_row_ver();
                    rowver_init(&mut rv, ip, &*rec);
                    if sift_tbl_visible(t.rel, t.st, t.snap, &rv) {
                        return Ok(true);
                    }
                }
                return chain_visible_rs(t, tid_key(ip));
            }
            let mut rv = zero_row_ver();
            rv.key = tid_key(ip);
            crate::dml::table::sift_rs_f1_vers_rowver(
                &t.vp,
                u32::from(ip.ip_posid),
                &mut rv.xmin,
                &mut rv.cmin,
            );
            Ok(sift_tbl_visible(t.rel, t.st, t.snap, &rv) || chain_visible_rs(t, rv.key)?)
        })
    }
}
pub(crate) fn filter_page_vers_rs(
    rel: *mut sift_abi::HostRel,
    ss: &CSiftTblScanState,
    vblock: u32,
    offmask: *mut u64,
    chain: bool,
) -> Result<c_int, SiftError> {
    let s = ss;
    let mut copy = [0u8; BLCKSZ];
    let loaded = crate::table::f2::pg::load_vblock(
        rel,
        s.wbuf.cast(),
        copy.as_mut_ptr().cast(),
        vblock,
        s.nwbuf,
    )?;
    let mut t = VblockTestRs {
        rel,
        st: s.st.cast(),
        snap: s.snapshot,
        copy: if loaded.ok {
            copy.as_mut_ptr()
        } else {
            ptr::null_mut()
        },
        gen_id: loaded.generation,
        vp: CSiftTblVerPage {
            xmin: ptr::null(),
            cmin: ptr::null(),
            first: 0,
            _pad: 0,
            offmask: [0; 8],
        },
        chain,
    };
    if t.copy.is_null() {
        unsafe {
            let state = sift_tbl_vers_sb(rel, s.snapshot, s.vers.cast(), vblock / SIFT_SB_PAGES);
            if state == SIFT_TBL_VER_NONE {
                ptr::write_bytes(offmask, 0, SIFT_OFFMASK_WORDS);
                return Ok(0);
            }
            if state == SIFT_TBL_VER_ROWS {
                sift_tbl_vers_page(s.vers.cast(), vblock, &mut t.vp);
            } else if !chain
                && rd_at::<c_int>(s.snapshot, 0) == SNAPSHOT_MVCC
                && !isolation_is_serializable()
            {
                let want = sift_rs_f1_offmask_popcount(offmask);
                if want >= 16 {
                    let mut deleted = [0u64; SIFT_OFFMASK_WORDS];
                    let tomb_ptr = ptr_at(s.st.cast(), rel_off::TOMB);
                    let fast = sift_tomb_deleted_offsets(
                        rel,
                        tomb_ptr.cast(),
                        s.snapshot,
                        vblock,
                        (3 * want) as u32,
                        deleted.as_mut_ptr(),
                        ptr::null_mut(),
                    );
                    if fast {
                        return Ok(sift_rs_f1_offmask_andnot_count(offmask, deleted.as_ptr()));
                    }
                }
            }
        }
    }
    let a = crate::table::f2::pg::filter_mask(
        offmask.cast(),
        (vblock_tid_visible_cb as *mut u8).cast(),
        (&raw mut t).cast(),
        vblock,
    )?;
    Ok(a)
}
pub unsafe extern "C" fn sift_tbl_filter_page(
    fetch: *mut sift_abi::handles::IndexFetchTableData,
    snap: *mut sift_abi::HostSnap,
    vblock: u32,
    offmask: *mut u64,
) -> c_int {
    unsafe {
        let f = &mut *fetch.cast::<F1FetchRs>();
        let rel = f.rel;
        tbl_pg_val(rel, || {
            f.ss.snapshot = snap;
            if f.cxt.is_null() || vblock >= f.vend {
                let st = f.st;
                refresh_rs(rel, st)?;
                if !f.cxt.is_null() {
                    mcxt_reset(f.cxt)?;
                } else {
                    f.cxt = mcxt_create_small(f.parent, c"sift_table fetch state")?;
                }
                let dir: *const c_void = rd_at(st, rel_off::DIR);
                let nw = rd_at::<c_int>(st, rel_off::NWBUF);
                let wb_src: *const CSiftTblSeg = rd_at(st, rel_off::WBUF);
                let wb = pg_alloc_in(
                    f.cxt,
                    (nw.max(1) as usize) * size_of::<CSiftTblSeg>(),
                    false,
                )?;
                if nw > 0 {
                    ptr::copy_nonoverlapping(wb_src, wb.cast::<CSiftTblSeg>(), nw as usize);
                }
                f.ss = CSiftTblScanState {
                    st: st.cast(),
                    wbuf: wb.cast(),
                    nwbuf: nw,
                    _pad: 0,
                    vers: sift_tbl_vers_build(rel, st, dir, f.cxt),
                    snapshot: snap,
                };
                f.vend = if rd_at::<bool>(st, rel_off::INITIALIZED) {
                    rd_at::<u64>(dir, dir_off::META_NEXT_VB) as u32
                } else {
                    0
                };
            }
            filter_page_vers_rs(rel, &f.ss, vblock, offmask, true)
        })
    }
}
pub unsafe fn sift_tbl_filter_page_vers(
    rel: *mut sift_abi::HostRel,
    ss: &CSiftTblScanState,
    vblock: u32,
    offmask: *mut u64,
    chain: bool,
) -> c_int {
    unsafe { tbl_pg_val(rel, || filter_page_vers_rs(rel, ss, vblock, offmask, chain)) }
}
pub unsafe extern "C" fn sift_tbl_chains(rel: *mut sift_abi::HostRel) -> *const c_void {
    unsafe {
        tbl_pg_cptr(rel, || {
            let st = tbl_rel_impl(rel)?;
            refresh_rs(rel, st.cast())?;
            let tomb_ptr = ptr_at(st.cast(), rel_off::TOMB);
            sift_tomb_sync(rel, tomb_ptr.cast());
            Ok(if sift_tomb_has_hot(tomb_ptr.cast()) {
                tomb_ptr
            } else {
                ptr::null()
            })
        })
    }
}
