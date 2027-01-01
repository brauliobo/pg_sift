use crate::abi::engine::PG_ELEVEL_DEBUG1 as PG_DEBUG1;
use crate::abi::src::SiftDirSnapshotC;
use crate::dml::am_slot::{slot_is_lazy_rs, slot_store_group_rs};
use crate::dml::c_prims::{
    CSiftTblScanState, emit_pg_msg, isolation_is_serializable, mcxt_create_small, mcxt_delete,
    sift_host_mcxt_register_cb,
};
use crate::dml::core::{load_wbuf_rs, rec_row, rec_version, refresh, store_tuple_free_rs};
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::gscan_exec::{
    GroupDirectory, GscanState, gscan_begin_rs, gscan_cursor_rs, gscan_tuple_rs, gscan_want_rs,
};
use crate::dml::leaf::{BLCKSZ, CSiftTblScanSeg, CSiftTblSeg, SIFT_OFFMASK_WORDS, SIFT_SB_PAGES, key_tid, tid_key};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::open_table::F1Table;
use crate::dml::scan::reader::CSiftTblCursor;
use crate::dml::scan::{F1ScanRsBox, F1ScanState, ScanImage, SiftTblParallel, SiftTblScan, rv_to_c};
use crate::dml::vac_exec::{auto_defrag_tick, scan_note};
use crate::dml::versions::SegmentVersions;
use crate::leaf::ops_vtables::sift_tbl_f1_ops;
use crate::store::pages::f1_pages;
use crate::store::types::CSiftSegEntry;
use crate::table::common::{
    TABLE_ERR_INTERNAL, pg_alloc_in, raise_pg_err, tbl_pg_cptr, tbl_pg_ptr, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::pfree;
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
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt_current;
use sift_table_f1::mvcc::VerState;
use sift_table_f1::read_plan::{offmask_count, offmask_subtract};
use sift_table_f1::relcache::PageVersions;
use sift_table_f1::wbuf::page_rec;
use std::cell::RefCell;
const SO_TEMP_SNAPSHOT: u32 = sift_pg_sys::pg::ScanOptions::SO_TEMP_SNAPSHOT.0;
static PAR_HOOKED: AtomicBool = AtomicBool::new(false);
struct F1ParImage {
    nunits: u64,
    nwbuf: u64,
    dir: SiftDirSnapshotC,
    entries: Vec<CSiftSegEntry>,
    segs: Vec<CSiftTblScanSeg>,
}
impl F1ParImage {
    fn dir_len(&self) -> usize {
        size_of::<SiftDirSnapshotC>() + self.entries.len() * size_of::<CSiftSegEntry>()
    }
    fn total_bytes(&self) -> usize {
        SiftTblParallel::segs_offset(self.dir_len()) + self.segs.len() * size_of::<CSiftTblScanSeg>()
    }
}
sift_pg_base::pg_backend_local! {
    static PAR_IMAGES: RefCell<Vec<(u32, F1ParImage)>> = const { RefCell::new(Vec::new()) };
}
#[repr(C)]
pub(crate) struct F1FetchRs {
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
    let pages = f1_pages(rel);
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
    if let Some(bx) = unsafe { box_ptr.cast::<F1ScanRsBox<'_>>().as_ref() } {
        drop(bx.state.take());
    }
}
/* ---- Parallel scan ---- */
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_parallelscan_estimate(rel: &HostRel) -> usize {
    // SAFETY: PostgreSQL passes an open relation.
    unsafe {
        tbl_pg_val(rel.as_ptr(), || {
            let host = rel;
            let st = tbl_rel(host)?;
            refresh(host, st)?;
            let hook = !PAR_HOOKED.swap(true, Ordering::Relaxed);
            crate::table::f2::leaf_fast::register_callbacks(hook, par_xact_end_cb, par_subxact_end_cb)?;
            let (dir, entries, next_vb) = st.parallel_directory();
            let wbufs = st.wbufs_mut();
            let mut segs = vec![CSiftTblScanSeg::default(); wbufs.len()];
            let mut map = CSiftTblSeg::default();
            let pages = snap_segs_rs(host, wbufs, &mut segs, &mut map)?;
            let nunits = u64::from(pages) + next_vb / u64::from(SIFT_SB_PAGES) + 1;
            let img = F1ParImage { nunits, nwbuf: u64::from(pages), dir, entries, segs };
            let total = img.total_bytes();
            let relid = crate::table::leaf::rel_id(&rel);
            PAR_IMAGES.with(|q| q.borrow_mut().push((relid, img)));
            Ok(total)
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_parallelscan_initialize(
    rel: &HostRel,
    pscan: core::ptr::NonNull<SiftTblParallel>,
) -> usize {
    // SAFETY: PostgreSQL passes an open relation and a DSM buffer sized by `sift_tbl_parallelscan_estimate`.
    unsafe {
        tbl_pg_val(rel.as_ptr(), || {
            let relid = crate::table::leaf::rel_id(&rel);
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
            crate::table::f2::pg::init_parallel(&mut *pscan.as_ptr().cast(), &*rel);
            let par = &mut *pscan.as_ptr();
            par.next.store(0, Ordering::Relaxed);
            par.nunits = img.nunits;
            par.nwbuf = img.nwbuf;
            par.nsegs = img.segs.len() as c_int;
            par.dir_len = img.dir_len();
            let dir = pscan.as_ptr().add(1).cast::<SiftDirSnapshotC>();
            dir.write(img.dir);
            dir.add(1).cast::<CSiftSegEntry>().copy_from_nonoverlapping(img.entries.as_ptr(), img.entries.len());
            let offset = SiftTblParallel::segs_offset(img.dir_len());
            let segs = pscan.as_ptr().cast::<u8>().add(offset).cast::<CSiftTblScanSeg>();
            segs.copy_from_nonoverlapping(img.segs.as_ptr(), img.segs.len());
            #[cfg(feature = "testing")]
            crate::leaf::pg::open_gate()?;
            Ok(len)
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_parallelscan_reinitialize(_rel: Option<&HostRel>, pscan: &SiftTblParallel) {
    // SAFETY: PostgreSQL passes a live `SiftTblParallel`.
    pscan.next.store(0, Ordering::Relaxed);
}
/* ---- Scan lifecycle ---- */
fn scan_open_state_rs(s: &mut SiftTblScan<'_>) -> Result<(), SiftError> {
    let host = s.host_rel();
    let st = s.st;
    refresh(host, st)?;
    let (image, ndpages, nunits, nwbuf_par) = if let Some(par) = s.par {
        let dir = par.dir_ptr();
        // SAFETY: the parallel scan keeps the directory and trailing segment map in DSM.
        let image = unsafe {
            sift_tomb_sync_at(host, &mut *st.tomb_ptr(), dir.cast::<crate::store::ops::CSiftDirSnapshot>().as_ref());
            ScanImage::Parallel(&*dir, opt_slice(par.segs_ptr(), par.nsegs.max(0) as usize))
        };
        (image, par.nwbuf as u32, par.nunits, par.nwbuf)
    } else {
        st.tomb_sync_void(host, false);
        let copy = crate::table::f2::pg::dir_copy(st.dir_meta_ptr().cast())?;
        // SAFETY: dir_copy transfers a new allocation in the scan context to this image.
        let dir = unsafe { sift_pg_base::pg::PgBox::from_raw(copy.cast()) }
            .ok_or_else(|| SiftError::invariant("missing scan directory"))?;
        let wbufs = st.wbufs_mut();
        let mut segs = vec![CSiftTblScanSeg::default(); wbufs.len()];
        let np = snap_segs_rs(host, wbufs, &mut segs, &mut s.map)?;
        (ScanImage::Local(dir, segs), np, 0, 0)
    };
    s.nseg = image.parts().1.len() as c_int;
    s.ndpages = ndpages;
    s.cursor = CSiftTblCursor::default();
    s.rs_box.generation.set(0);
    let mut hold = crate::dml::scan::ScanHold::take(s.rs_box)?;
    let state = hold.state.as_mut().expect("scan state");
    state.image = Some(image);
    state.engine.open_state(s.nseg as usize, ndpages, s.par.is_some(), nunits, nwbuf_par);
    Ok(())
}
fn scan_close_state_rs(s: &mut SiftTblScan<'_>, rescan: bool) -> Result<(), SiftError> {
    let mut hold = crate::dml::scan::ScanHold::take(s.rs_box)?;
    let state = hold.state.as_mut().expect("scan state");
    let rev = state.engine.reversals;
    if rescan {
        state.engine.rescan_reset();
    } else {
        state.engine.close_state();
    }
    state.image = None;
    drop(hold);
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
    s.nseg = 0;
    if let Some(g) = s.g.take() {
        let _ = g.end()?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_scan_begin(
    rel: &HostRel,
    snapshot: Option<&HostSnap>,
    nkeys: c_int,
    key: Option<core::ptr::NonNull<sift_pg_base::sys::pg::ScanKeyData>>,
    pscan: Option<&SiftTblParallel>,
    flags: u32,
) -> *mut c_void {
    // SAFETY: PostgreSQL passes an open relation and valid scan parameters.
    unsafe {
        tbl_pg_ptr(rel.as_ptr(), || {
            let host = rel;
            let st = tbl_rel(host)?;
            auto_defrag_tick(host, st)?;
            let raw = pg_alloc_in(ptr::null_mut(), size_of::<SiftTblScan<'_>>(), true)?;
            let copy = pg_alloc_in(ptr::null_mut(), BLCKSZ, true)?.cast::<PageBytes>();
            let scan = raw.cast::<SiftTblScan<'_>>();
            let bx = pg_alloc_in(ptr::null_mut(), size_of::<F1ScanRsBox<'_>>(), false)?.cast::<F1ScanRsBox<'_>>();
            let chunk_cx = crate::table::f2::pg::chunk_context(&*raw.cast::<core::mem::MaybeUninit<SiftTblScan<'_>>>());
            bx.write(F1ScanRsBox {
                state: sift_pg_base::backend_cell::StateCell::new(Some(Box::new(F1ScanState::default()))),
                generation: Default::default(),
            });
            if let Err(err) = sift_pg_base::host_result!(sift_host_mcxt_register_cb(
                chunk_cx.as_ptr().cast(),
                scan_rs_drop_cb,
                bx.cast()
            )) {
                scan_rs_drop_cb(bx.cast());
                return Err(err);
            }
            let mut state = (*bx).state.take().ok_or_else(|| SiftError::invariant("missing scan state"))?;
            let rs = ptr::from_mut(&mut state.engine);
            (*bx).state.replace(Some(state));
            // Initialize all non-null references before borrowing the zeroed descriptor.
            (&raw mut (*scan).rs_box).write(&*bx);
            (&raw mut (*scan).st).write(st);
            (&raw mut (*scan).copy).write(&mut *copy);
            let s = &mut *scan;
            let desc = crate::table::f2::leaf_fast::relation_desc(rel);
            s.base.rs_rd = rel.as_ptr().cast();
            s.ops = (&raw const sift_tbl_f1_ops).cast();
            s.desc = Some(desc);
            s.base.rs_snapshot = snapshot.map_or(ptr::null_mut(), HostSnap::as_ptr).cast();
            s.base.rs_nkeys = nkeys;
            s.base.rs_key = key.map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr).cast();
            s.base.rs_flags = flags;
            s.base.rs_parallel = pscan.map_or(ptr::null(), ptr::from_ref).cast_mut().cast();
            s.par = pscan;
            if let Some(snap_ref) = snapshot {
                if xact::is_mvcc(snap_ref) {
                    s.base.rs_snapshot = crate::table::f2::pg::register_snapshot(
                        snapshot.map_or(core::ptr::null_mut(), HostSnap::as_ptr),
                    )?
                    .cast();
                    s.snap_registered = true;
                }
                crate::table::f2::pg::predicate_lock(
                    rel.as_ptr(),
                    snapshot.map_or(core::ptr::null_mut(), HostSnap::as_ptr),
                )?;
            }
            crate::table::f2::pg::count_scan(rel.as_ptr())?;
            s.rs = rs;
            scan_open_state_rs(s)?;
            scan_note(host, st)?;
            Ok(raw.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_scan_end(s: &mut SiftTblScan<'_>) {
    // SAFETY: PostgreSQL passes a scan created by `sift_tbl_scan_begin`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            crate::table::f2::pg::end_bitmap(ptr::from_mut(s).cast())?;

            let (snap, flags) = (s.base.rs_snapshot.cast(), s.flags());
            if s.snap_registered {
                crate::table::f2::pg::unregister_snapshot(snap)?;
            }
            if (flags & SO_TEMP_SNAPSHOT) != 0 {
                crate::table::f2::pg::unregister_snapshot(snap)?;
            }
            scan_close_state_rs(s, false)?;
            drop(s.rs_box.state.take());
            s.rs = ptr::null_mut();
            pfree(ptr::from_mut(s.copy).cast());
            pfree(ptr::from_mut(s).cast());
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_scan_rescan(
    s: &mut SiftTblScan<'_>,
    _key: Option<core::ptr::NonNull<sift_pg_base::sys::pg::ScanKeyData>>,
    _sp: bool,
    _as: bool,
    _asyn: bool,
    _ap: bool,
) {
    // SAFETY: PostgreSQL passes a live scan.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            crate::table::f2::pg::end_bitmap(ptr::from_mut(s).cast())?;

            scan_close_state_rs(s, true)?;
            let cx = crate::table::f2::pg::chunk_context(s);
            let _context = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
            scan_open_state_rs(s)
        });
    }
}
pub(crate) fn ensure_scan_gscan_rs<'a>(
    s: &'a mut SiftTblScan<'_>,
    dir: &SiftDirSnapshotC,
    snap_override: Option<&HostSnap>,
) -> Result<&'a mut GscanState<'a>, SiftError> {
    if s.g.is_some() {
        return s.gscan_mut();
    }
    let chunk_cx = unsafe { crate::table::f2::pg::chunk_context(s) };
    let desc = s.desc.ok_or_else(|| SiftError::invariant("missing scan descriptor"))?;
    let snap = snap_override.or_else(|| s.snap_opt());
    // SAFETY: `chunk_cx` is the owning memory context of `s`, and `s`'s desc and dir are live.
    let g_res = unsafe {
        let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(chunk_cx.as_ptr());
        gscan_begin_rs(s.host_rel(), desc, s.st, GroupDirectory::Scan(dir), snap)
    };
    s.g = Some(g_res?);
    let want = s.want;
    let g = s.gscan_mut()?;
    gscan_want_rs(g, want)?;
    Ok(g)
}
fn scan_version_tuple_rs(
    s: &mut SiftTblScan<'_>,
    in_groups: bool,
    rv: &mut CSiftTblRowVer,
) -> Result<crate::dml::heap_tuple::HeapTuple, SiftError> {
    if in_groups {
        return gscan_tuple_rs(s.gscan_mut()?);
    }
    let generation = s.cur_generation();
    let pages = s.pages();
    let tid = key_tid(rv.key);
    let rec = page_rec(s.copy, generation, tid.ip_posid)?
        .ok_or_else(|| SiftError::invariant("the scan holds the page of its current row"))?;
    *rv = rec_row(&pages, tid, &rec, generation)?;
    rv.take_tuple()
}
pub(crate) fn scan_store_rs(
    s: &mut SiftTblScan<'_>,
    in_groups: bool,
    rv: &mut CSiftTblRowVer,
    slot: &mut HostSlot,
) -> Result<(), SiftError> {
    if in_groups && slot_is_lazy_rs(slot) {
        let (tok, tid, pos) = gscan_cursor_rs(s.gscan_mut()?);
        let (rel, g) = s.rel_and_pin()?;
        slot_store_group_rs(slot, rel, tid, g, tok, pos)
    } else {
        let tup = scan_version_tuple_rs(s, in_groups, rv)?;
        store_tuple_free_rs(slot, tup)
    }
}
pub(crate) fn scan_next_stored_rs(s: &mut SiftTblScan<'_>) -> Result<Option<CSiftTblRowVer>, SiftError> {
    s.in_context(|s| {
        let Some(meta) = s.run_engine(None, None, |eng, host| eng.next_version(host))? else { return Ok(None) };
        let mut rv = rv_to_c(&meta);
        rv.tuple = Some(scan_version_tuple_rs(s, s.in_groups(), &mut rv)?);
        Ok(Some(rv))
    })
}
/* ---- Index fetch, visibility filter, chains, tuple ops ---- */
pub unsafe extern "C" fn sift_rs_f1_index_fetch_begin(
    rel: &HostRel,
) -> *mut sift_pg_base::sys::pg::IndexFetchTableData {
    // SAFETY: PostgreSQL passes an open relation.
    unsafe {
        tbl_pg_ptr(rel.as_ptr(), || {
            let host = rel;
            let st = tbl_rel(host)?;
            auto_defrag_tick(host, st)?;
            refresh(host, st)?;
            st.tomb_sync_void(host, false);
            let f = pg_alloc_in(ptr::null_mut(), size_of::<F1FetchRs>(), true)?.cast::<F1FetchRs>();
            let fr = &mut *f;
            fr.rel = rel.as_ptr();
            fr.parent = mcxt_current();
            fr.st = st.as_host();
            fr.fresh = true;
            Ok(f.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_index_fetch_reset(f: &mut F1FetchRs) {
    // SAFETY: PostgreSQL passes a fetch state created by `sift_rs_f1_index_fetch_begin`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let (host, st) = (&*f.rel, F1TblRel::from_host(&*f.st));
            refresh(host, st)?;
            st.tomb_sync_void(host, false);
            f.fresh = true;
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_index_fetch_end(f: &mut F1FetchRs) {
    // SAFETY: PostgreSQL passes a fetch state created by `sift_rs_f1_index_fetch_begin`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            if !f.cxt.is_null() {
                mcxt_delete(f.cxt)?;
            }
            pfree(ptr::from_mut(f).cast());
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_tbl_index_fetch_tuple(
    f: &mut F1FetchRs,
    tid: &CItemPointerData,
    snap: &HostSnap,
    slot: &mut HostSlot,
    call_again: &mut core::mem::MaybeUninit<bool>,
    all_dead: Option<&mut core::mem::MaybeUninit<bool>>,
) -> bool {
    // SAFETY: PostgreSQL passes valid fetch state, tid, snapshot, slot, and `call_again`.
    unsafe {
        call_again.write(false);
        tbl_pg_val(f.rel, || {
            F1Table::with_state(&*f.rel, F1TblRel::from_host(&*f.st)).in_context(|table| {
                let fresh = core::mem::replace(&mut f.fresh, false);
                if fresh && isolation_is_serializable() {
                    crate::table::f2::pg::predicate_lock(f.rel, snap.as_ptr())?;
                    table.sync()?;
                }
                let (found, dead) = table.fetch_visible(*tid, snap, slot, true, !fresh)?;
                if let Some(out) = all_dead {
                    out.write(dead);
                }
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
            if let Some(row) = self.table.find(key_tid(key))? {
                let seen = self.table.sees(self.snap, &row)?;
                drop(row);
                if seen {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
unsafe extern "C" fn vblock_tid_visible_cb(t: &mut VblockTestRs<'_>, tid: &CItemPointerData) -> bool {
    // SAFETY: the filter passes back its argument and the address of a row.
    unsafe { tbl_pg_val(t.table.rel(), || t.sees_row(*tid)) }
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
        table: F1Table::with_state(rel, unsafe { F1TblRel::from_host(&*ss.st.cast()) }),
        snap,
        page: loaded.ok.then_some((&copy, loaded.generation)),
        versions: PageVersions::default(),
        chain,
    };
    if t.page.is_none() {
        // SAFETY: caller guarantees `ss.vers` is a live `SegmentVersions` with exclusive access here.
        let versions = unsafe { &mut *ss.vers.cast::<SegmentVersions<'_>>() };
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
pub(crate) unsafe extern "C" fn sift_tbl_filter_page(
    f: &mut F1FetchRs,
    snap: &HostSnap,
    vblock: u32,
    offmask: &mut [u64; SIFT_OFFMASK_WORDS],
) -> c_int {
    // SAFETY: PostgreSQL passes a live fetch state, snapshot, and `SIFT_OFFMASK_WORDS`-word mask.
    unsafe {
        let rel = f.rel;
        tbl_pg_val(rel, || {
            f.ss.snapshot = snap.as_ptr();
            if f.cxt.is_null() || vblock >= f.vend {
                let st = F1TblRel::from_host(&*f.st);
                refresh(&*rel, st)?;
                if !f.cxt.is_null() {
                    crate::pg::mcxt::host_mcxt_reset(f.cxt.cast())?;
                } else {
                    f.cxt = mcxt_create_small(f.parent, c"sift_table fetch state")?;
                }

                let wb = st.copy_wbufs_in(&*f.cxt)?;
                f.ss = CSiftTblScanState {
                    st: f.st.cast(),
                    wbuf: wb.as_mut_ptr().cast(),
                    nwbuf: wb.len() as i32,
                    _pad: 0,
                    vers: SegmentVersions::build(&*rel, st, &st.dir_segs_copy(), &*f.cxt)?.cast(),
                    snapshot: snap.as_ptr(),
                };
                f.vend = if st.initialized.get() { st.dir_next_vb() as u32 } else { 0 };
            }
            filter_page_vers_rs(&*rel, &f.ss, vblock, offmask, true)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_chains(rel: &HostRel) -> *const c_void {
    // SAFETY: PostgreSQL passes an open relation.
    unsafe {
        tbl_pg_cptr(rel.as_ptr(), || {
            let host = rel;
            let st = tbl_rel(host)?;
            refresh(host, st)?;
            st.tomb_sync_void(host, false);
            Ok(if st.tomb_has_hot() { st.tomb_ptr().cast() } else { ptr::null() })
        })
    }
}
