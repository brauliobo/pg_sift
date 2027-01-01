use crate::common::CSiftF2Spans;
use crate::host::{sift_f2_gbuf_unhold, sift_f2_pin_unhold};
use sift_abi::handles::SiftTblF2Prune;
use sift_pg_base::pg::McxtOps as _;
mod ops;
mod window;
use crate::cd::delta_events::sift_epq_ack_on_mvcc_fetch;
use crate::cd::dir_cov_pg::CSiftColDeltaDirEntry;
use crate::cd::scan::{
    sift_col_delta_scan_part_map, sift_col_delta_scan_reset, sift_col_delta_scan_set_tail,
    sift_col_delta_scan_set_view, sift_rs_col_delta_scan_attach, sift_rs_col_delta_scan_begin,
    sift_rs_col_delta_scan_granule,
};
use crate::common::{INVALID_BLOCK_NUMBER, SNAPSHOT_DIRTY, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB};
use crate::f2::engines::sift_rs_f2_analyze_blk_range;
use crate::f2::mvcc::{sift_rs_tbl_f2_vis_begin, sift_rs_tbl_f2_vis_granule};
use crate::f2::page_sample::{SiftTblF2PageRs, sift_rs_tbl_f2_page_end};
use crate::f2::scan_prune::CScanRoot;
use crate::f2::slot_fetch::{SlotDeltaCtx, SlotStoreTarget, sift_rs_f2_slot_store};
use crate::host::{
    pg_mcxt_delete, pg_mcxt_reset, sift_f2_gbuf_load_maint, sift_f2_gbuf_unref, sift_f2_parallel_view,
    sift_f2_slab_desc_read, sift_f2s3_chk_mcxt_create_try, sift_pdel_idx_free, sift_r3_gbuf_tids, sift_r3_pin_open,
    sift_r3_stage_flush, sift_r3_stage_flush_with_deletes, sift_source_close, sift_source_next, sift_subxact_callback,
    sift_tier_pf_close, sift_tier_pf_table_step, sift_xact_callback, sift_xact_touch, store_open_impl,
    view_matching_res,
};
pub use crate::leaf::scan::ops::*;
use crate::leaf::scan::window::*;
use crate::leaf::scan_prune::CSiftTblF2Parallel;
use crate::leaf::scan_prune::{pr_granule_try, pr_part, pr_rows_try, pr_slab, sp_freeze_parts, sp_reinit};
use crate::leaf::{
    CSiftF2PgIo, Hold, SIFT_TBL_ROWS_PER_VBLOCK, alloc_exact_mcxt, c_op, fill_slot_missing_attrs,
    gbuf_load_or_open_sliced, hold, host_now_us, pacer_fg_record, pacer_fg_sample, read_stream_next_block,
    scan_shell_alloc, scan_shell_end, scan_shell_end_bitmap, scan_shell_set_snap, struct_epoch_hold,
};
use crate::types::{
    CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin, CSiftF2Store, CSiftPartTailView, CSiftPartitionEntry,
    CSiftPlanSnapshot, CSiftSourceCursor, CSiftSourcePage, CSiftTblVis,
};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_pg_base::pg::borrow::PgRef;
use sift_table_am::ddl_vac_engine::scan_next_selected;
use sift_table_am::vac_runs_engine::F2ParImageQueue;
use std::rc::Rc;
const SO_TYPE_SEQSCAN: u32 = sift_pg_sys::pg::ScanOptions::SO_TYPE_SEQSCAN.0;
const SO_TYPE_ANALYZE: u32 = sift_pg_sys::pg::ScanOptions::SO_TYPE_ANALYZE.0;
const SO_TYPE_TIDRANGESCAN: u32 = sift_pg_sys::pg::ScanOptions::SO_TYPE_TIDRANGESCAN.0;
const SIFT_TBL_SCAN_UNIT_GRANULES: u32 = 16;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftScanWork {
    pub windows: u64,
    pub claims: u64,
    pub skipped: u64,
    pub reads: u64,
    pub rewinds: u64,
    pub rescans: u64,
    pub parts: u32,
    pub units: u32,
    pub directory_pages: u64,
    pub source_pages: u64,
    pub peak: usize,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanPartRef {
    pub entry: CSiftPartitionEntry,
    pub desc: CSiftPartDesc,
    pub tail: CSiftPartTailView,
    pub manifest_ver: u64,
    pub cd_off: usize,
}
sift_pg_base::from_zeros!(CScanPartRef);
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScanUnit {
    pub part_idx: u32,
    pub first: u32,
    pub n: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct CScanWindow {
    pub parts: [CScanPartRef; 16],
    pub units: [CScanUnit; 32],
    pub prefix: [i64; 33],
    pub nparts: c_int,
    pub n: c_int,
}
sift_pg_base::from_zeros!(CScanWindow);
#[repr(C)]
#[derive(Debug)]
pub struct CUnitCursor {
    pub children: [[u32; 127]; 3],
    pub next: [u16; 4],
    pub count: [u16; 4],
    pub entries: [CSiftPartitionEntry; 42],
    pub tail: CSiftPartTailView,
    pub source: CSiftSourceCursor,
    pub page: CSiftSourcePage,
    pub index: u32,
    pub frozen: u64,
    pub span: c_int,
    pub granule: u32,
    pub open: bool,
    pub started: bool,
    pub done: bool,
}
sift_pg_base::from_zeros!(CUnitCursor);
#[repr(C)]
struct ParImage {
    view: *const CSiftPlanSnapshot,
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
}
#[derive(Copy, Clone)]
struct ValidatePart {
    desc: CSiftPartDesc,
    partition: usize,
}
struct ValidateParts {
    parts: Vec<ValidatePart>,
    begin: usize,
    end: usize,
    next: usize,
}
pub(super) struct F2ScanPin {
    raw: *mut CSiftF2PartPin,
}
impl F2ScanPin {
    pub(super) unsafe fn open(
        rel: &HostRel,
        store: &CSiftF2Store,
        desc: &CSiftPartDesc,
        pid: u32,
        uncached: bool,
    ) -> Result<Self, SiftError> {
        let mut raw = ptr::null_mut();
        unsafe {
            sift_r3_pin_open(
                rel.as_ptr(),
                ptr::from_ref(store).cast_mut(),
                ptr::from_ref(desc).cast(),
                pid,
                uncached,
                &mut raw,
            )
        }?;
        let pin = unsafe { PgRef::from_raw(raw.cast()) }.ok_or_else(|| SiftError::invariant("missing opened pin"))?;
        hold(Hold::Pin(pin))?;
        Ok(Self { raw: pin.as_ptr() })
    }
    pub(super) fn borrow(&self) -> Result<PgRef<'_, CSiftF2PartPin>, SiftError> {
        unsafe { PgRef::from_raw(self.raw) }.ok_or_else(|| SiftError::invariant("missing scan part pin"))
    }
    pub(super) fn data(&self) -> &CSiftF2PartPin {
        unsafe { &*self.raw }
    }
}
impl Drop for F2ScanPin {
    fn drop(&mut self) {
        unsafe { sift_f2_pin_unhold(self.raw.cast()) };
    }
}
pub(crate) struct ScanStateRs {
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    flags: u32,
    par: *mut CSiftTblF2Parallel,
    store: *mut CSiftF2Store,
    cx: *mut sift_abi::HostMemCtx,
    rowcx: *mut sift_abi::HostMemCtx,
    slabs: *mut sift_abi::HostMemCtx,
    work: CSiftScanWork,
    parallel_read: bool,
    window: Option<Box<CScanWindow>>,
    cursor: Option<Box<CUnitCursor>>,
    root: CScanRoot,
    view: *const CSiftPlanSnapshot,
    unit: usize,
    total: i64,
    counted: bool,
    validate_parts: Option<ValidateParts>,
    span_lo: i64,
    span_hi: i64,
    g_cur: i64,
    r: c_int,
    started: bool,
    loaded: bool,
    gb: *mut CSiftF2GranuleBuf,
    pin_part_id: u64,
    saw_col_delta: bool,
    pin: Option<core::mem::ManuallyDrop<F2ScanPin>>,
    remote_pf: *mut c_void,
    pf_next_g: u32,
    pf_cb_armed: bool,
    sel: [u64; SIFT_DV_MASK_WORDS],
    vis: Rc<RefCell<CSiftTblVis>>,
    delta: *mut c_void,
    pdel: *mut c_void,
    pdel_part: u64,
    pdel_valid: bool,
    alive_snap: *mut c_void,
    alive_vis: CSiftTblVis,
    alive_pdel: *mut c_void,
    alive: [u64; SIFT_DV_MASK_WORDS],
    has_range: bool,
    mintid: u64,
    maxtid: u64,
    prune: *mut crate::leaf::scan_prune::PruneStateRs,
    page: Option<Box<SiftTblF2PageRs>>,
    an_next: u64,
    an_end: u64,
    deleted: u16,
    fg_sampled: bool,
    fg_t0: i64,
}
sift_pg_base::pg_backend_local! {
    static PAR_IMAGES: RefCell<F2ParImageQueue<ParImage>> = RefCell::new(F2ParImageQueue::default());
    static SC_PAR_HOOKED: Cell<bool> = const { Cell::new(false) };
    static LAST_SCAN_WORK: Cell<CSiftScanWork> = Cell::new(CSiftScanWork::default());
}
#[cfg(feature = "testing")]
pub fn sift_rs_test_last_scan_work(out: &mut CSiftScanWork) {
    *out = LAST_SCAN_WORK.get();
}
fn part_tid_excludes(d: &CSiftPartDesc, mintid: u64, maxtid: u64) -> bool {
    d.tid_max != 0 && (d.tid_max < mintid || d.tid_min > maxtid)
}
unsafe fn scan_rs(sc: &sift_abi::HostScan) -> &ScanStateRs {
    unsafe { &*crate::types::rd_at::<*const ScanStateRs>(sc.as_ptr(), sift_pg_base::sys::pg_layout().f2_scan_rs) }
}
unsafe fn scan_rs_mut(sc: &mut sift_abi::HostScan) -> &mut ScanStateRs {
    unsafe { &mut *crate::types::rd_at::<*mut ScanStateRs>(sc.as_ptr(), sift_pg_base::sys::pg_layout().f2_scan_rs) }
}
unsafe extern "C" fn sc_par_xend(_e: c_int, _a: *mut c_void) {
    PAR_IMAGES.with(|q| q.borrow_mut().clear());
}
unsafe extern "C" fn sc_par_sub(e: c_int, sub: u32, par: u32, _a: *mut c_void) {
    if e == SUBXACT_EVENT_COMMIT_SUB || e == SUBXACT_EVENT_ABORT_SUB {
        let aborted = PAR_IMAGES.with(|q| q.borrow_mut().on_subxact(e == SUBXACT_EVENT_COMMIT_SUB, sub, par));
        for im in aborted {
            unsafe { pg_mcxt_delete(im.cx) };
        }
    }
}
pub unsafe fn sc_par_estimate_try(rel: &HostRel) -> Result<usize, SiftError> {
    unsafe { sift_r3_stage_flush_with_deletes(rel.as_ptr()) }?;
    let cx = unsafe {
        alloc_exact_mcxt(&*crate::leaf::sift_f2_pg_top_xact_cx().as_ptr().cast(), c"sift table parallel scan units")
    }?;
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
    let res = (|| -> Result<ParImage, SiftError> {
        let store = store_open_impl(rel.as_ptr())?;
        let mut bytes = core::mem::offset_of!(crate::leaf::scan_prune::CSiftTblF2Parallel, frozen);
        let mut view = ptr::null();
        let fr = unsafe { crate::leaf::scan_prune::sp_freeze_required_try(rel, &*store) }?;
        if fr {
            view = unsafe { sift_f2_parallel_view(rel, &*store, cx) };
            let v = unsafe { &*view };
            for i in 0..v.npartitions() {
                let np = v.partition_nparts(i);
                let ncd = unsafe { (*v.tails.add(i)).ncd_entries } as usize;
                bytes = bytes
                    .saturating_add(np.saturating_mul(size_of::<CScanPartRef>()))
                    .saturating_add(ncd.saturating_mul(size_of::<CSiftColDeltaDirEntry>()));
            }
        }
        Ok(ParImage { view, cx: cx.as_ptr().cast(), bytes })
    })();
    drop(_old_mcxt);
    let im = match res {
        Ok(v) => v,
        Err(e) => {
            unsafe { pg_mcxt_delete(cx.as_ptr().cast()) };
            return Err(e);
        }
    };
    let bytes = im.bytes;
    let rid = crate::leaf::rel_id(rel);
    let subid = sift_pg_base::pg::xact::current_subxact();
    let top = unsafe { crate::leaf::sift_f2_pg_top_xact_cx() };
    let _old2_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(top.as_ptr().cast()) };
    sift_xact_touch();
    if !SC_PAR_HOOKED.get() {
        sift_xact_callback(Some(sc_par_xend), ptr::null_mut());
        sift_subxact_callback(Some(sc_par_sub), ptr::null_mut());

        SC_PAR_HOOKED.set(true);
    }
    PAR_IMAGES.with(|q| q.borrow_mut().push(rid, subid, im));
    Ok(bytes)
}
pub unsafe fn sc_par_init_try(rel: &HostRel, pscan: PgRef<'_, CSiftTblF2Parallel>) -> Result<usize, SiftError> {
    let rid = crate::leaf::rel_id(rel);
    let Some(im) = PAR_IMAGES.with(|q| q.borrow_mut().take_rel(rid)) else {
        return Err(SiftError::invariant("sc_par_init_try: null ParImage"));
    };
    crate::leaf::par_scan_init(rel, unsafe { &mut *pscan.as_ptr() })?;
    if !im.view.is_null() {
        unsafe { sp_freeze_parts(rel, pscan, &*im.view, im.bytes) }?;
    } else {
        let cur = unsafe { crate::host::sift_r3_mcxt_current() };
        let _ = unsafe { struct_epoch_hold(rel, &*cur) };
        let mut root = crate::f2::scan_prune::CScanRoot::default();
        unsafe { crate::leaf::scan_prune::sp_read_root_try(rel, &mut root) }?;
        unsafe { (*pscan.as_ptr()).lock.lock().root = root };
    }
    unsafe {
        sp_reinit(&*pscan.as_ptr());
        pg_mcxt_delete(im.cx);
    }
    Ok(im.bytes)
}
pub unsafe fn sc_set_snapshot_try(
    sc: &mut sift_abi::HostScan,
    sn: &sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    unsafe { scan_shell_set_snap(sc, sn) };
    let s = unsafe { scan_rs_mut(sc) };
    s.snap = sn.as_ptr();
    unsafe {
        sift_rs_tbl_f2_vis_begin(&mut s.vis.borrow_mut(), &*s.rel, sn);
        crate::leaf::ser_op(&*s.rel, crate::leaf::Serializable::Relation(sn)).map(|_| ())
    }
}
pub unsafe fn sc_validate_window_try(
    sc: &mut sift_abi::HostScan,
    lo: CItemPointerData,
    hi: CItemPointerData,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sc_set_tidrange_try(sc, lo.to_u64(), hi.to_u64())?;
        let s = scan_rs_mut(sc);
        if s.validate_parts.is_none() {
            if s.view.is_null() {
                s.view = view_matching_res(&*s.rel, &*s.store, None, sift_pg_base::pg::McxtRef::from_raw(s.cx))?;
            }
            let (v, mut parts) = (&*s.view, Vec::new());
            for p in 0..v.npartitions() {
                let _ = v.visit_parts(&*s.rel, p, |&desc| {
                    parts.push(ValidatePart { desc, partition: p });
                    core::ops::ControlFlow::Continue::<()>(())
                })?;
            }
            sift_host::sort::sort_by_key(&mut parts[..], |vp| if vp.desc.tid_max != 0 { vp.desc.tid_min } else { 0 });
            s.validate_parts = Some(ValidateParts { parts, begin: 0, end: 0, next: 0 });
        }
        let vp = s
            .validate_parts
            .as_mut()
            .ok_or_else(|| sift_host::SiftError::invariant("validate_parts not initialized"))?;
        let mut keep = vp.end;
        for i in (vp.begin..vp.end).rev() {
            let p = vp.parts[i];
            if !part_tid_excludes(&p.desc, s.mintid, s.maxtid) {
                keep -= 1;
                vp.parts[keep] = p;
            }
        }
        vp.begin = keep;
        vp.next = keep;
        for p in &vp.parts[vp.end..] {
            let d = &p.desc;
            let k = if d.tid_max != 0 { d.tid_min } else { 0 };
            if k > s.maxtid {
                break;
            }
            vp.end += 1;
        }
    }
    Ok(())
}
pub(crate) unsafe fn scan_page(sc: &mut sift_abi::HostScan) -> Option<&mut SiftTblF2PageRs> {
    unsafe { scan_rs_mut(sc) }.page.as_deref_mut()
}
pub(crate) unsafe fn sc_page_try(
    sc: &mut sift_abi::HostScan,
) -> Result<(&mut SiftTblF2PageRs, &RefCell<CSiftTblVis>), SiftError> {
    let s = unsafe { scan_rs_mut(sc) };
    let page = match &mut s.page {
        Some(page) => page,
        empty => unsafe {
            let _current = sift_pg_base::pg::PgMcxtGuard::switch(s.cx);
            let mut raw = ptr::null_mut();
            sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift f2 tid scan".as_ptr(), &mut raw))?;
            let owner = sift_pg_base::pg::PgMemCtx::from_owned(raw)
                .ok_or_else(|| SiftError::invariant("missing TID scan context"))?;
            let cx = sift_pg_base::pg::McxtRef::from_raw(raw);
            let tid_scan =
                crate::host::tid_scan_open_res(crate::types::TidScanContext { store: &*s.store, rel: &*s.rel, cx })?;
            let patch_cx = crate::leaf::alloc_mcxt(owner.mcxt(), c"sift f2 page patches")?.as_ptr();
            sift_col_delta_scan_set_view(s.delta.cast(), (*tid_scan).view.cast());
            crate::leaf::sift_f2_pg_gate(sift_table_f2::leaf_page_smp_records::SIFT_F2_GATE_BITMAP_VIEW);
            empty.insert(Box::new(SiftTblF2PageRs {
                rows: sift_table_am::page_sample::PageRowBuffer::new(),
                rel: s.rel,
                store: s.store,
                delta: s.delta,
                tid_scan: tid_scan.cast(),
                owner: owner.into_raw().cast(),
                rowcx: s.rowcx,
                patch_cx: patch_cx.cast(),
                pdel: ptr::null_mut(),
                pdel_part: 0,
                sample: None,
            }))
        },
    };
    Ok((page, &s.vis))
}
pub fn sc_tid_valid_try(sc: &sift_abi::HostScan, b: u32, off: u16) -> Result<bool, SiftError> {
    let nb = crate::leaf::page_smp::virtual_blocks(crate::leaf::aux::scan_rel(sc))?;
    let clamped = nb.min(u64::from(INVALID_BLOCK_NUMBER));
    Ok(u64::from(b) < clamped && off >= 1 && u32::from(off) <= SIFT_TBL_ROWS_PER_VBLOCK)
}
pub unsafe fn sift_tbl_f2_scan_judge_alive(sc: &mut sift_abi::HostScan, snap: &sift_abi::HostSnap) {
    unsafe {
        let s = scan_rs_mut(sc);
        s.alive_snap = snap.as_ptr().cast();
        sift_rs_tbl_f2_vis_begin(&mut s.alive_vis, &*s.rel, snap);
    }
}
pub unsafe fn sift_tbl_f2_scan_row_alive(sc: &sift_abi::HostScan) -> bool {
    let s = unsafe { scan_rs(sc) };
    let r = s.r as usize;
    ((s.alive[r / 64] >> (r % 64)) & 1) != 0
}
pub unsafe fn sift_tbl_f2_scan_saw_col_delta(sc: &sift_abi::HostScan) -> bool {
    unsafe { scan_rs(sc) }.saw_col_delta
}
pub unsafe extern "C" fn sift_tbl_f2_scan_set_prune(sc: *mut sift_abi::HostScan, p: *const SiftTblF2Prune) {
    unsafe { scan_rs_mut(&mut *sc) }.prune = p.cast_mut().cast();
}
pub unsafe fn sift_tbl_f2_scan_location(sc: &sift_abi::HostScan) -> CSiftF2Loc {
    let s = unsafe { scan_rs(sc) };
    let Some(w) = s.window.as_ref() else {
        return sift_pg_base::zero::FromZeros::new_zeroed();
    };
    let entry = w.parts[w.units[s.unit].part_idx as usize].entry;
    CSiftF2Loc { entry, gb: s.gb.cast(), row: s.r as u16, _pad0: [0; 6], captured_version: 0 }
}
