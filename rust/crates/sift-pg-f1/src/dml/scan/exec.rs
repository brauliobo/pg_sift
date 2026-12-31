use crate::abi::engine::PG_ELEVEL_DEBUG1 as PG_DEBUG1;
use crate::abi::src::SiftDirSnapshotC;
use crate::dml::am_slot::{slot_is_lazy_rs, slot_store_group_rs};
use crate::dml::c_prims::{
    CSiftTblScanState, dir_off, emit_pg_msg, isolation_is_serializable, mcxt_create_default, mcxt_create_small,
    mcxt_delete, mcxt_reg_cb, mcxt_reset,
};
use crate::dml::core::{free_row_rs, load_wbuf_rs, rec_row, rec_version, refresh, store_tuple_free_rs};
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::gscan_exec::{
    GscanState, gscan_begin_rs, gscan_cursor_rs, gscan_end_rs, gscan_tuple_rs, gscan_want_rs,
};
use crate::dml::leaf::{BLCKSZ, CSiftTblScanSeg, CSiftTblSeg, SIFT_OFFMASK_WORDS, SIFT_SB_PAGES, key_tid, tid_key};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::open_table::F1Table;
use crate::dml::scan::reader::CSiftTblCursor;
use crate::dml::scan::{F1ScanRsBox, SiftTblParallel, SiftTblScan, rv_to_c};
use crate::dml::vac_exec::{auto_defrag_tick, scan_note};
use crate::dml::versions::SegmentVersions;
use crate::leaf::ops_vtables::sift_tbl_f1_ops;
use crate::store::pages::f1_pages;
use crate::store::types::CSiftSegEntry;
use crate::table::common::{
    TABLE_ERR_INTERNAL, pg_alloc_in, raise_pg_err, tbl_pg_cptr, tbl_pg_ptr, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{Q_REL_OID, pfree, tbl_q};
use crate::tomb::entry::sift_tomb_sync_at;
use crate::xact;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::bytes::PageBytes;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostSlot, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::{drop_raw_box, opt_slice, opt_slice_mut};
use sift_pg_base::pg::mcxt_current;
use sift_table_f1::mvcc::VerState;
use sift_table_f1::read_plan::{offmask_count, offmask_subtract};
use sift_table_f1::relcache::PageVersions;
use sift_table_f1::scan_engine::F1ScanEngine;
use sift_table_f1::wbuf::page_rec;
use std::cell::RefCell;
const SO_TEMP_SNAPSHOT: u32 = 1 << 9;
static PAR_HOOKED: AtomicBool = AtomicBool::new(false);
struct F1ParImage {
    nunits: u64,
    nwbuf: u64,
    nsegs: c_int,
    dir: Vec<u8>,
    segs: Vec<CSiftTblScanSeg>,
}
impl F1ParImage {
    fn total_bytes(&self) -> usize {
        SiftTblParallel::segs_offset(self.dir.len()) + self.segs.len() * size_of::<CSiftTblScanSeg>()
    }
}
sift_pg_base::pg_backend_local! {
    static PAR_IMAGES: RefCell<Vec<(u32, F1ParImage)>> = const { RefCell::new(Vec::new()) };
}
#[repr(C)]
struct F1FetchRs {
    rel: *mut HostRel,
    header_room: [usize; 2], // the rest of C's `SiftTblFetchHeader`, filled by the table dispatch
    parent: *mut sift_abi::HostMemCtx,
    cxt: *mut sift_abi::HostMemCtx,
    st: *mut sift_abi::HostTableState,
    ss: CSiftTblScanState,
    vend: u32,
    fresh: bool,
}
#[inline]
fn dir_bytes_rs(dir: &SiftDirSnapshotC) -> usize {
    dir_off::SEGS + (dir.nsegs.max(0) as usize) * size_of::<CSiftSegEntry>()
}
#[inline]
fn dir_next_vb_of(dir: &SiftDirSnapshotC) -> u64 {
    dir.meta[5]
}
#[inline]
pub(crate) fn seg_map_rs<'a>(map: &'a mut CSiftTblSeg, seg: &CSiftTblScanSeg) -> &'a mut CSiftTblSeg {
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
    rel: &HostRel,
    wbufs: &[CSiftTblSeg],
    segs: &mut [CSiftTblScanSeg],
    map: &mut CSiftTblSeg,
) -> Result<u32, SiftError> {
    // SAFETY: `rel` is an open relation.
    let pages = unsafe { f1_pages(ptr::from_ref(rel).cast_mut()) };
    let mut total = 0;
    for (w, seg) in wbufs.iter().zip(segs).rev() {
        *seg = CSiftTblScanSeg { generation: w.gen_id, hdr: w.hdr, vbase: w.vbase, vcap: w.vcap as u16, npages: 0 };
        let m = seg_map_rs(map, seg);
        load_wbuf_rs(&pages, m)?;
        seg.npages = m.npages as u16;
        total += m.npages;
    }
    Ok(total)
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
    // SAFETY: `box_ptr` is either null or the `F1ScanRsBox` registered for this context.
    if let Some(bx) = unsafe { box_ptr.cast::<F1ScanRsBox>().as_mut() } {
        if !bx.rs.is_null() {
            // SAFETY: `bx.rs` was created with `Box::into_raw` and is freed at most once.
            unsafe { drop_raw_box(bx.rs) };
            bx.rs = ptr::null_mut();
        }
    }
}
/* ---- Parallel scan ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_parallelscan_estimate(rel: *mut HostRel) -> usize {
    // SAFETY: PostgreSQL passes an open relation.
    unsafe {
        tbl_pg_val(rel, || {
            let host = &*rel;
            let st = tbl_rel(host)?;
            refresh(host, st)?;
            let hook = !PAR_HOOKED.swap(true, Ordering::Relaxed);
            crate::table::f2::leaf_fast::register_callbacks(
                i64::from(hook),
                (par_xact_end_cb as *mut u8).cast(),
                (par_subxact_end_cb as *mut u8).cast(),
            )?;
            let dir_ptr = st.dir.get();
            let dir = &*dir_ptr;
            let dir_len = dir_bytes_rs(dir);
            let dir_bytes = opt_slice(dir_ptr.cast::<u8>(), dir_len).to_vec();
            let wbufs = st.wbufs_mut();
            let mut segs = vec![CSiftTblScanSeg::default(); wbufs.len()];
            let mut map = CSiftTblSeg::default();
            let pages = snap_segs_rs(host, wbufs, &mut segs, &mut map)?;
            let next_vb = dir_next_vb_of(dir);
            let nunits = u64::from(pages) + next_vb / u64::from(SIFT_SB_PAGES) + 1;
            let img = F1ParImage { nunits, nwbuf: u64::from(pages), nsegs: segs.len() as c_int, dir: dir_bytes, segs };
            let total = img.total_bytes();
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
            PAR_IMAGES.with(|q| q.borrow_mut().push((relid, img)));
            Ok(total)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_parallelscan_initialize(rel: *mut HostRel, pscan: *mut c_void) -> usize {
    // SAFETY: PostgreSQL passes an open relation and a DSM buffer sized by `sift_tbl_parallelscan_estimate`.
    unsafe {
        tbl_pg_val(rel, || {
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
            let img = PAR_IMAGES.with(|q| {
                let mut v = q.borrow_mut();
                v.iter().position(|(r, _)| *r == relid).map(|i| v.remove(i).1)
            });
            let Some(img) = img else {
                return Err(raise_pg_err(
                    TABLE_ERR_INTERNAL,
                    "sift_table: a parallel scan is initialized without the image its size was taken from",
                    None,
                    None,
                ));
            };
            let len = img.total_bytes();
            crate::table::f2::pg::init_parallel(pscan, rel)?;
            let par = &mut *pscan.cast::<SiftTblParallel>();
            par.next.store(0, Ordering::Relaxed);
            par.nunits = img.nunits;
            par.nwbuf = img.nwbuf;
            par.nsegs = img.nsegs;
            par.dir_len = img.dir.len();
            par.dir_bytes_mut(img.dir.len()).copy_from_slice(&img.dir);
            par.segs_slice_mut(img.dir.len(), img.segs.len()).copy_from_slice(&img.segs);
            #[cfg(feature = "testing")]
            crate::leaf::pg::open_gate()?;
            Ok(len)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_parallelscan_reinitialize(_rel: *mut HostRel, pscan: *mut c_void) {
    // SAFETY: PostgreSQL passes a live `SiftTblParallel`.
    unsafe { (&*pscan.cast::<SiftTblParallel>()).next.store(0, Ordering::Relaxed) };
}
/* ---- Scan lifecycle ---- */
fn scan_open_state_rs(s: &mut SiftTblScan) -> Result<(), SiftError> {
    let rel = s.rel();
    // SAFETY: `rel` is an open relation and `s.st` is its live table state.
    let (host, st) = unsafe { (&*rel, F1TblRel::from_host(s.st)) };
    refresh(host, st)?;
    // SAFETY: `s.par` is either null or a live parallel scan header in DSM.
    let (nseg, ndpages, nunits, nwbuf_par) = if let Some(par) = unsafe { s.par.as_ref() } {
        let dir = par.dir_ptr();
        // SAFETY: `rel`, `st.tomb_ptr()`, and `dir` are valid for this scan.
        unsafe { sift_tomb_sync_at(rel, st.tomb_ptr().cast(), dir.cast_mut().cast()) };
        let (ns, np, nu) = (par.nsegs, par.nwbuf, par.nunits);
        s.dir = dir;
        s.seg = par.segs_ptr();
        s.nseg = ns;
        s.ndpages = np as u32;
        (ns, np as u32, nu, np)
    } else {
        // SAFETY: `st` is the live table state of `rel`.
        let wbufs = unsafe { st.wbufs_mut() };
        let nw = wbufs.len() as c_int;
        let seg = pg_alloc_in(ptr::null_mut(), wbufs.len().max(1) * size_of::<CSiftTblScanSeg>(), false)?
            .cast::<CSiftTblScanSeg>();
        st.tomb_sync_void(host, false);
        let dir = crate::table::f2::pg::dir_copy(st.dir.get().cast())?;
        // SAFETY: `seg` was allocated for `wbufs.len()` entries.
        let seg_slice = unsafe { opt_slice_mut(seg, wbufs.len()) };
        let np = snap_segs_rs(host, wbufs, seg_slice, &mut s.map)?;
        s.dir = dir.cast();
        s.seg = seg;
        s.nseg = nw;
        s.ndpages = np;
        (nw, np, 0, 0)
    };
    s.cursor = CSiftTblCursor::default();
    s.cur = ptr::null();
    let is_par = !s.par.is_null();
    if let Some(eng) = s.engine_mut() {
        eng.open_state(nseg.max(0) as usize, ndpages, is_par, nunits, nwbuf_par);
    }
    Ok(())
}
fn scan_close_state_rs(s: &mut SiftTblScan, rescan: bool) -> Result<(), SiftError> {
    let mut rev = 0u64;
    if let Some(eng) = s.engine_mut() {
        rev = eng.reversals;
        if rescan {
            eng.rescan_reset();
        } else {
            eng.close_state();
        }
    }
    let CSiftTblCursor { requests: reqs, comparisons: cmps, transitions: trs, .. } = s.cursor;
    let map_sz = size_of::<CSiftTblSeg>() + (s.nseg.max(0) as usize) * size_of::<CSiftTblScanSeg>();
    let _ = emit_pg_msg(
        PG_DEBUG1,
        &format!(
            "sift_table buffer walk pages={reqs} comparisons={cmps} transitions={trs} reversals={rev} map={map_sz}"
        ),
        None,
        None,
    );
    if s.par.is_null() {
        if !s.seg.is_null() {
            // SAFETY: non-parallel scans palloc `seg` in `scan_open_state_rs`.
            unsafe { pfree(s.seg.cast_mut().cast()) };
        }
        if !s.dir.is_null() {
            // SAFETY: non-parallel scans palloc `dir` via `dir_copy`.
            unsafe { pfree(s.dir.cast_mut().cast()) };
        }
    }
    s.seg = ptr::null();
    let g = core::mem::replace(&mut s.g, ptr::null_mut());
    if !g.is_null() {
        // SAFETY: `g` was opened by `ensure_scan_gscan_rs` and is cleared above.
        unsafe { gscan_end_rs(g)? };
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_begin(
    rel: *mut HostRel,
    snapshot: *mut HostSnap,
    nkeys: c_int,
    key: *mut sift_pg_base::sys::pg::ScanKeyData,
    pscan: *mut c_void,
    flags: u32,
) -> *mut c_void {
    // SAFETY: PostgreSQL passes an open relation and valid scan parameters.
    unsafe {
        tbl_pg_ptr(rel, || {
            let host = &*rel;
            let st = tbl_rel(host)?;
            auto_defrag_tick(host, st)?;
            let raw = pg_alloc_in(ptr::null_mut(), size_of::<SiftTblScan>(), true)?;
            let s = SiftTblScan::from_raw(raw);
            let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
            s.base.rs_rd = rel.cast();
            s.ops = (&raw const sift_tbl_f1_ops).cast();
            s.desc = desc.cast();
            s.base.rs_snapshot = snapshot.cast();
            s.base.rs_nkeys = nkeys;
            s.base.rs_key = key.cast();
            s.base.rs_flags = flags;
            s.base.rs_parallel = pscan.cast();
            s.par = pscan.cast();
            if let Some(snap_ref) = snapshot.as_ref() {
                if xact::is_mvcc(snap_ref) {
                    s.base.rs_snapshot = crate::table::f2::pg::register_snapshot(snapshot)?.cast();
                    s.snap_registered = true;
                }
                crate::table::f2::pg::predicate_lock(rel, snapshot)?;
            }
            s.st = st.as_host();
            crate::table::f2::pg::count_scan(rel)?;
            let copy = pg_alloc_in(ptr::null_mut(), BLCKSZ, false)?.cast::<PageBytes>();
            let rowcxt = mcxt_create_default(ptr::null_mut())?;
            let bx = pg_alloc_in(ptr::null_mut(), size_of::<F1ScanRsBox>(), false)?.cast::<F1ScanRsBox>();
            let chunk_cx = crate::table::f2::pg::chunk_context(raw.cast())?;
            let rs = Box::into_raw(Box::new(F1ScanEngine::default()));
            (*bx).rs = rs;
            if let Err(err) = mcxt_reg_cb(&*chunk_cx.cast(), scan_rs_drop_cb, bx.cast()) {
                drop_raw_box(rs);
                return Err(err);
            }
            s.copy = copy;
            s.rowcxt = rowcxt;
            s.rs = rs;
            s.rs_box = bx;
            scan_open_state_rs(s)?;
            scan_note(rel, st)?;
            Ok(raw.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_end(scan: *mut sift_abi::handles::SiftAggScan) {
    // SAFETY: PostgreSQL passes a scan created by `sift_tbl_scan_begin`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            crate::table::f2::pg::end_bitmap(scan.cast())?;
            let s = SiftTblScan::from_raw(scan);
            let (snap, flags) = (s.snapshot(), s.flags());
            if s.snap_registered {
                crate::table::f2::pg::unregister_snapshot(snap)?;
            }
            if (flags & SO_TEMP_SNAPSHOT) != 0 {
                crate::table::f2::pg::unregister_snapshot(snap)?;
            }
            scan_close_state_rs(s, false)?;
            scan_rs_drop_cb(s.rs_box.cast());
            s.rs = ptr::null_mut();
            let (copy, rowcxt) = (s.copy, s.rowcxt);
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
    _key: *mut sift_pg_base::sys::pg::ScanKeyData,
    _sp: bool,
    _as: bool,
    _asyn: bool,
    _ap: bool,
) {
    // SAFETY: PostgreSQL passes a live scan.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            crate::table::f2::pg::end_bitmap(scan.cast())?;
            let s = SiftTblScan::from_raw(scan);
            scan_close_state_rs(s, true)?;
            scan_open_state_rs(s)
        });
    }
}
pub(crate) fn ensure_scan_gscan_rs<'a>(
    s: &'a mut SiftTblScan,
    snap_override: Option<&HostSnap>,
) -> Result<&'a mut GscanState, SiftError> {
    if !s.g.is_null() {
        return Ok(s.gscan_mut());
    }
    let chunk_cx = crate::table::f2::pg::chunk_context(ptr::from_mut(s).cast())?;
    let snap = snap_override.or_else(|| s.snap_opt());
    // SAFETY: `chunk_cx` is the owning memory context of `s`, and `s`'s desc and dir are live.
    let g_res = unsafe {
        let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(chunk_cx.cast());
        gscan_begin_rs(s.host_rel(), &*s.desc.cast(), s.f1_rel(), &*s.dir.cast(), snap, u32::MAX)
    };
    s.g = g_res?;
    let want = s.want;
    let g = s.gscan_mut();
    gscan_want_rs(g, want);
    Ok(g)
}
fn scan_version_tuple_rs(
    s: &mut SiftTblScan,
    in_groups: bool,
    rv: &mut CSiftTblRowVer,
) -> Result<*mut c_void, SiftError> {
    if in_groups {
        return gscan_tuple_rs(s.gscan_mut());
    }
    let generation = s.cur_generation();
    let pages = s.pages();
    let tid = key_tid(rv.key);
    let rec = page_rec(s.copy(), generation, tid.ip_posid)?
        .ok_or_else(|| SiftError::invariant("the scan holds the page of its current row"))?;
    *rv = rec_row(&pages, tid, &rec, generation)?;
    Ok(rv.tuple.cast())
}
pub(crate) fn scan_store_rs(
    s: &mut SiftTblScan,
    in_groups: bool,
    rv: &mut CSiftTblRowVer,
    slot: &mut HostSlot,
) -> Result<(), SiftError> {
    if in_groups && slot_is_lazy_rs(Some(slot)) {
        let (tok, tid, pos) = gscan_cursor_rs(s.gscan_ref());
        let (rel, g) = s.rel_and_gscan();
        slot_store_group_rs(slot, rel, tid, g, tok, pos)
    } else {
        let tup = scan_version_tuple_rs(s, in_groups, rv)?;
        // SAFETY: `tup` is a freshly copied `HeapTuple` owned by this call.
        unsafe { store_tuple_free_rs(slot, tup) }
    }
}
/// # Safety
/// `scan` must point to a live `SiftTblScan`.
pub(crate) unsafe fn scan_next_stored_rs(
    scan: *mut sift_abi::HostIndexScan,
    rv: &mut CSiftTblRowVer,
) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees `scan` is a live `SiftTblScan`.
    let s = unsafe { SiftTblScan::from_raw(scan) };
    s.in_context(|s| {
        let found = s.run_engine(ptr::null_mut(), ptr::null_mut(), |eng, host| eng.next_version(host))?;
        if let Some(meta) = found {
            *rv = rv_to_c(&meta);
            let in_groups = s.in_groups();
            rv.tuple = scan_version_tuple_rs(s, in_groups, rv)?.cast();
            Ok(true)
        } else {
            Ok(false)
        }
    })
}
/* ---- Index fetch, visibility filter, chains, tuple ops ---- */
pub unsafe extern "C" fn sift_rs_f1_index_fetch_begin(
    rel: *mut HostRel,
) -> *mut sift_pg_base::sys::pg::IndexFetchTableData {
    // SAFETY: PostgreSQL passes an open relation.
    unsafe {
        tbl_pg_ptr(rel, || {
            let host = &*rel;
            let st = tbl_rel(host)?;
            auto_defrag_tick(host, st)?;
            refresh(host, st)?;
            st.tomb_sync_void(host, false);
            let f = pg_alloc_in(ptr::null_mut(), size_of::<F1FetchRs>(), true)?.cast::<F1FetchRs>();
            let fr = &mut *f;
            fr.rel = rel;
            fr.parent = mcxt_current();
            fr.st = st.as_host();
            fr.fresh = true;
            Ok(f.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_index_fetch_reset(data: *mut u8) {
    // SAFETY: PostgreSQL passes a fetch state created by `sift_rs_f1_index_fetch_begin`.
    unsafe {
        let f = &mut *data.cast::<F1FetchRs>();
        tbl_pg_void(ptr::null_mut(), || {
            let (host, st) = (&*f.rel, F1TblRel::from_host(f.st));
            refresh(host, st)?;
            st.tomb_sync_void(host, false);
            f.fresh = true;
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_index_fetch_end(data: *mut u8) {
    // SAFETY: PostgreSQL passes a fetch state created by `sift_rs_f1_index_fetch_begin`.
    unsafe {
        let f = &mut *data.cast::<F1FetchRs>();
        tbl_pg_void(ptr::null_mut(), || {
            if !f.cxt.is_null() {
                mcxt_delete(f.cxt)?;
            }
            pfree(data.cast());
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_index_fetch_tuple(
    scan: *mut sift_pg_base::sys::pg::IndexFetchTableData,
    tid: *mut CItemPointerData,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
    call_again: *mut bool,
    all_dead: *mut bool,
) -> bool {
    // SAFETY: PostgreSQL passes valid fetch state, tid, snapshot, slot, and `call_again`.
    unsafe {
        *call_again = false;
        let f = &mut *scan.cast::<F1FetchRs>();
        tbl_pg_val(f.rel, || {
            F1Table::with_state(&*f.rel, F1TblRel::from_host(f.st)).in_context(|table| {
                let fresh = core::mem::replace(&mut f.fresh, false);
                if fresh && isolation_is_serializable() {
                    crate::table::f2::pg::predicate_lock(f.rel, snap)?;
                    table.sync()?;
                }
                let (found, dead) = table.fetch_visible(*tid, &*snap, &mut *slot, true, !fresh)?;
                sift_pg_base::guard::write_opt(all_dead, dead);
                Ok(found)
            })
        })
    }
}
struct VblockTestRs<'p> {
    table: F1Table<'p>,
    snap: &'p HostSnap,
    page: Option<(&'p PageBytes, u64)>,
    versions: PageVersions<'p>,
    chain: bool,
}
impl VblockTestRs<'_> {
    fn sees_row(&mut self, tid: CItemPointerData) -> Result<bool, SiftError> {
        let row = match self.page {
            Some((page, generation)) => {
                page_rec(page, generation, tid.ip_posid)?.map(|rec| rec_version(tid, &rec.head))
            }
            None => {
                let (xmin, cmin) = self.versions.of(u32::from(tid.ip_posid));
                Some(CSiftTblRowVer { key: tid_key(tid), xmin, cmin, ..Default::default() })
            }
        };
        let seen = match row {
            Some(row) => self.table.sees(self.snap, &row)?,
            None => false,
        };
        Ok(seen || self.sees_later_version(tid_key(tid))?)
    }
    fn sees_later_version(&mut self, mut key: u64) -> Result<bool, SiftError> {
        while self.chain && self.table.log().has_hot() {
            let Some(succ) = self.table.hot_next(key)? else {
                break;
            };
            key = self.table.chain_skip(self.snap, succ)?.0;
            if let Some(mut row) = self.table.find(key_tid(key))? {
                let seen = self.table.sees(self.snap, &row)?;
                free_row_rs(&mut row);
                if seen {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
unsafe extern "C" fn vblock_tid_visible_cb(arg: *mut c_void, tid: *mut CItemPointerData) -> bool {
    // SAFETY: the filter passes back its argument and the address of a row.
    unsafe {
        let t = &mut *arg.cast::<VblockTestRs<'_>>();
        tbl_pg_val(t.table.rel(), || t.sees_row(*tid))
    }
}
/// # Safety
/// `ss` must hold live `st`, `wbuf[..nwbuf]`, `vers`, and `snapshot` for `rel`.
pub(crate) unsafe fn filter_page_vers_rs(
    rel: &HostRel,
    ss: &CSiftTblScanState,
    vblock: u32,
    offmask: &mut [u64; SIFT_OFFMASK_WORDS],
    chain: bool,
) -> Result<c_int, SiftError> {
    let rel_ptr = ptr::from_ref(rel).cast_mut();
    let mut copy = [0u8; BLCKSZ];
    let loaded =
        crate::table::f2::pg::load_vblock(rel_ptr, ss.wbuf.cast(), copy.as_mut_ptr().cast(), vblock, ss.nwbuf)?;
    // SAFETY: caller guarantees `ss` holds live state, snapshot, and segment versions for `rel`.
    let snap = unsafe { &*ss.snapshot };
    let mut t = VblockTestRs {
        // SAFETY: `ss.st` is the live state of `rel`.
        table: F1Table::with_state(rel, unsafe { F1TblRel::from_host(ss.st.cast()) }),
        snap,
        page: loaded.ok.then_some((&copy, loaded.generation)),
        versions: PageVersions::default(),
        chain,
    };
    if t.page.is_none() {
        // SAFETY: caller guarantees `ss.vers` is a live `SegmentVersions` with exclusive access here.
        let versions = unsafe { &mut *ss.vers.cast::<SegmentVersions>() };
        let state = versions.superblock_state(Some(snap), vblock / SIFT_SB_PAGES)?;
        if state == VerState::None {
            offmask.fill(0);
            return Ok(0);
        }
        if state == VerState::Rows {
            t.versions = versions.page(vblock)?;
        } else if !chain && xact::is_mvcc(snap) && !isolation_is_serializable() {
            let want = offmask_count(offmask);
            if want >= 16 {
                let (mut deleted, host) = ([0u64; SIFT_OFFMASK_WORDS], t.table.host());
                if t.table.log().deleted_offsets(host, snap, vblock, (3 * want) as u32, &mut deleted, None)? {
                    return Ok(offmask_subtract(offmask, &deleted));
                }
            }
        }
    }
    crate::table::f2::pg::filter_mask(
        offmask.as_mut_ptr(),
        (vblock_tid_visible_cb as *mut u8).cast(),
        (&raw mut t).cast(),
        vblock,
    )
}
pub unsafe extern "C" fn sift_tbl_filter_page(
    fetch: *mut sift_pg_base::sys::pg::IndexFetchTableData,
    snap: *mut HostSnap,
    vblock: u32,
    offmask: *mut u64,
) -> c_int {
    // SAFETY: PostgreSQL passes a live fetch state, snapshot, and `SIFT_OFFMASK_WORDS`-word mask.
    unsafe {
        let f = &mut *fetch.cast::<F1FetchRs>();
        let rel = f.rel;
        tbl_pg_val(rel, || {
            f.ss.snapshot = snap;
            if f.cxt.is_null() || vblock >= f.vend {
                let st = F1TblRel::from_host(f.st);
                refresh(&*rel, st)?;
                if !f.cxt.is_null() {
                    mcxt_reset(f.cxt.as_ref())?;
                } else {
                    f.cxt = mcxt_create_small(f.parent, c"sift_table fetch state")?;
                }
                let dir = st.dir.get();
                let nw = st.nwbuf.get();
                let wb_src = st.wbuf.get();
                let wb = pg_alloc_in(f.cxt, (nw.max(1) as usize) * size_of::<CSiftTblSeg>(), false)?;
                if nw > 0 {
                    sift_pg_base::guard::copy_opt(wb_src, wb.cast::<CSiftTblSeg>(), nw.max(0) as usize);
                }
                f.ss = CSiftTblScanState {
                    st: f.st.cast(),
                    wbuf: wb.cast(),
                    nwbuf: nw,
                    _pad: 0,
                    vers: SegmentVersions::build(&*rel, st, &*dir, &*f.cxt)?.cast(),
                    snapshot: snap,
                };
                f.vend = if st.initialized.get() { st.dir_next_vb() as u32 } else { 0 };
            }
            filter_page_vers_rs(&*rel, &f.ss, vblock, &mut *offmask.cast(), true)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_chains(rel: *mut HostRel) -> *const c_void {
    // SAFETY: PostgreSQL passes an open relation.
    unsafe {
        tbl_pg_cptr(rel, || {
            let host = &*rel;
            let st = tbl_rel(host)?;
            refresh(host, st)?;
            st.tomb_sync_void(host, false);
            Ok(if st.tomb_has_hot() { st.tomb_ptr().cast() } else { ptr::null() })
        })
    }
}
