use crate::common::CSiftF2Spans;
use crate::host::{sift_f2_gbuf_unhold, sift_f2_pin_unhold};
use sift_abi::handles::SiftTblF2Prune;
mod ops;
mod window;
use crate::cd::delta_events::sift_epq_ack_on_mvcc_fetch;
use crate::cd::dir_cov_pg::CSiftColDeltaDirEntry;
use crate::cd::scan::{
    sift_col_delta_scan_part_map, sift_col_delta_scan_reset, sift_col_delta_scan_set_tail,
    sift_col_delta_scan_set_view, sift_rs_col_delta_scan_attach, sift_rs_col_delta_scan_begin,
    sift_rs_col_delta_scan_granule,
};
use crate::common::{
    INVALID_BLOCK_NUMBER, SNAPSHOT_DIRTY, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB,
};
use crate::f2::engines::{sift_rs_f2_analyze_blk_range, sift_rs_f2_scan_next_sel};
use crate::f2::mvcc::{
    sift_rs_tbl_f2_vis_begin, sift_rs_tbl_f2_vis_granule, sift_rs_tbl_f2_vis_scan_dirty_row,
};
use crate::f2::page_sample::{sift_rs_tbl_f2_page_end, sift_rs_tbl_f2_page_open};
use crate::f2::scan_prune::{
    CScanRoot, sift_rs_scan_freeze_parts, sift_rs_tbl_f2_parallelscan_reinitialize,
    sift_rs_tbl_f2_prune_granule, sift_rs_tbl_f2_prune_part, sift_rs_tbl_f2_prune_rows,
    sift_rs_tbl_f2_prune_slab,
};
use crate::f2::slot_fetch::{SlotDeltaCtx, SlotStoreTarget, sift_rs_f2_slot_store};
use crate::f2::vac_dml_scan::{
    sift_rs_f2_par_img_clear, sift_rs_f2_par_img_push, sift_rs_f2_par_img_subxact,
    sift_rs_f2_par_img_take,
};
use crate::host::{
    pg_mcxt_delete, pg_mcxt_reset, sift_f2_gbuf_load_maint, sift_f2_gbuf_unref,
    sift_f2_parallel_view, sift_f2_slab_desc_read, sift_f2s3_chk_mcxt_create_try,
    sift_pdel_idx_free, sift_r3_gbuf_tids, sift_r3_pin_open, sift_r3_stage_flush,
    sift_r3_stage_flush_with_deletes, sift_source_close, sift_source_next, sift_subxact_callback,
    sift_tier_pf_close, sift_tier_pf_table_step, sift_xact_callback, sift_xact_touch,
    store_open_impl, view_matching_res,
};
pub use crate::leaf::scan::ops::*;
use crate::leaf::scan::window::*;
use crate::leaf::{
    CSiftF2PgIo, SIFT_TBL_ROWS_PER_VBLOCK, c_op, d_op, hold_gbuf_try, hold_pin_try,
    sift_f2_pg_slot_tid, sift_f2_pg_snap_info,
};
use crate::types::{
    CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin, CSiftF2Store, CSiftPartTailView,
    CSiftPartitionEntry, CSiftPlanSnapshot, CSiftSourceCursor, CSiftSourcePage, CSiftTblVis,
};
use core::cell::Cell;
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
const SO_TYPE_SEQSCAN: u32 = 1 << 0;
const SO_TYPE_ANALYZE: u32 = 1 << 5;
const SO_TYPE_TIDRANGESCAN: u32 = 1 << 4;
const SIFT_TBL_SCAN_UNIT_GRANULES: u32 = 16;
use crate::host::sift_r3_host_current_subxid;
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
    relid: u32,
    subid: u32,
    view: *const CSiftPlanSnapshot,
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
}
#[derive(Copy, Clone)]
struct ValidatePart {
    desc: *const CSiftPartDesc,
    partition: usize,
}
struct ValidateParts {
    parts: Vec<ValidatePart>,
    begin: usize,
    end: usize,
    next: usize,
}
struct ScanStateRs {
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    flags: u32,
    par: *mut c_void,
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
    pin: *mut CSiftF2PartPin,
    remote_pf: *mut c_void,
    pf_next_g: u32,
    pf_cb_armed: bool,
    sel: [u64; SIFT_DV_MASK_WORDS],
    vis: CSiftTblVis,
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
    prune: *const c_void,
    page: *mut c_void,
    an_next: u64,
    an_end: u64,
    deleted: u16,
    fg_sampled: bool,
    fg_t0: i64,
}
sift_pg_base::pg_backend_local! {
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
unsafe fn scan_rs_mut<'a>(sc: *mut sift_abi::HostScan) -> &'a mut ScanStateRs {
    let mut io = CSiftF2PgIo {
        p1: sc.cast(),
        a: 0,
        ..Default::default()
    };
    let _ = d_op(14, &mut io);
    unsafe { &mut *io.p2.cast::<ScanStateRs>() }
}
fn sc_par_free_im(p: *mut c_void) {
    unsafe {
        if let Some(im) = sift_pg_base::guard::take_raw_box(p.cast::<ParImage>()) {
            pg_mcxt_delete(im.cx);
        }
    }
}
unsafe extern "C" fn sc_par_xend(_e: c_int, _a: *mut c_void) {
    sift_rs_f2_par_img_clear();
}
unsafe extern "C" fn sc_par_sub(e: c_int, sub: u32, par: u32, _a: *mut c_void) {
    if e == SUBXACT_EVENT_COMMIT_SUB || e == SUBXACT_EVENT_ABORT_SUB {
        unsafe {
            sift_rs_f2_par_img_subxact(
                e == SUBXACT_EVENT_COMMIT_SUB,
                sub,
                par,
                Some(sc_par_free_im),
            )
        };
    }
}
pub unsafe fn sc_par_estimate_try(rel: *mut HostRel) -> Result<usize, SiftError> {
    unsafe { sift_r3_stage_flush_with_deletes(rel) }?;
    let mut cx_io = CSiftF2PgIo {
        p2: unsafe { crate::leaf::sift_f2_pg_top_xact_cx() },
        cp0: c"sift table parallel scan units".as_ptr().cast(),
        ..Default::default()
    };
    d_op(19, &mut cx_io)?;
    let cx = cx_io.p1;
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let res = (|| -> Result<Box<ParImage>, SiftError> {
        let store = store_open_impl(rel)?;
        let rid = crate::leaf::rel_id(rel);
        let cur_sub = unsafe { sift_r3_host_current_subxid() };
        let mut base_io = CSiftF2PgIo {
            a: 3,
            ..Default::default()
        };
        d_op(15, &mut base_io)?;
        let mut bytes = base_io.u0 as usize;
        let mut view = ptr::null();
        let mut fr = false;
        unsafe { crate::leaf::scan_prune::sp_freeze_required_try(rel, store.cast(), &mut fr) }?;
        if fr {
            view = unsafe { sift_f2_parallel_view(rel, store, cx.cast()) };
            let v = unsafe { &*view };
            for i in 0..v.npartitions.max(0) as usize {
                let np = unsafe { (*v.partlists.add(i)).nparts }.max(0) as usize;
                let ncd = unsafe { (*v.tails.add(i)).ncd_entries } as usize;
                bytes = bytes
                    .saturating_add(np.saturating_mul(size_of::<CScanPartRef>()))
                    .saturating_add(ncd.saturating_mul(size_of::<CSiftColDeltaDirEntry>()));
            }
        }
        Ok(Box::new(ParImage {
            relid: rid,
            subid: cur_sub,
            view,
            cx: cx.cast(),
            bytes,
        }))
    })();
    drop(_old_mcxt);
    let im = match res {
        Ok(v) => v,
        Err(e) => {
            unsafe { pg_mcxt_delete(cx.cast()) };
            return Err(e);
        }
    };
    let bytes = im.bytes;
    let rid = im.relid;
    let subid = im.subid;
    let top = unsafe { crate::leaf::sift_f2_pg_top_xact_cx() };
    let _old2_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(top.cast()) };
    sift_xact_touch();
    if !SC_PAR_HOOKED.get() {
        sift_xact_callback(Some(sc_par_xend), ptr::null_mut());
        sift_subxact_callback(Some(sc_par_sub), ptr::null_mut());

        SC_PAR_HOOKED.set(true);
    }
    sift_rs_f2_par_img_push(rid, subid, Box::into_raw(im).cast());
    Ok(bytes)
}
pub unsafe fn sc_par_init_try(
    rel: *mut HostRel,
    pscan: *mut crate::leaf::scan_prune::CSiftTblF2Parallel,
) -> Result<usize, SiftError> {
    let rid = crate::leaf::rel_id(rel);
    let raw = sift_rs_f2_par_img_take(rid);
    let Some(im) = (unsafe { sift_pg_base::guard::take_raw_box(raw.cast::<ParImage>()) }) else {
        return Err(SiftError::invariant("sc_par_init_try: null ParImage"));
    };
    d_op(
        15,
        &mut CSiftF2PgIo {
            p0: rel.cast(),
            p1: pscan.cast(),
            a: 0,
            ..Default::default()
        },
    )?;
    if !im.view.is_null() {
        unsafe { sift_rs_scan_freeze_parts(pscan.cast(), im.view.cast(), im.bytes) };
    } else {
        let cur = unsafe { crate::host::sift_r3_mcxt_current() };
        let _ = d_op(
            22,
            &mut CSiftF2PgIo {
                p0: rel.cast(),
                p1: cur.cast(),
                ..Default::default()
            },
        )?;
        let mut root = crate::f2::scan_prune::CScanRoot::default();
        unsafe { crate::leaf::scan_prune::sp_read_root_try(rel, &mut root) }?;
        let par = unsafe { &mut *pscan };
        par.root = root;
    }
    unsafe {
        sift_rs_tbl_f2_parallelscan_reinitialize(pscan.cast());
        pg_mcxt_delete(im.cx);
    }
    Ok(im.bytes)
}
pub unsafe fn sc_set_snapshot_try(
    sc: *mut sift_abi::HostScan,
    sn: *mut sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    let s = unsafe { scan_rs_mut(sc) };
    s.snap = sn;
    d_op(
        14,
        &mut CSiftF2PgIo {
            p1: sc.cast(),
            p2: sn.cast(),
            a: 1,
            ..Default::default()
        },
    )?;
    unsafe {
        sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut s.vis).cast(), s.rel, sn);
        crate::leaf::serializable_check(s.rel, sn.cast(), 0, 2)
    }
}
pub unsafe fn sc_validate_window_try(
    sc: *mut sift_abi::HostScan,
    lo_p: *mut CItemPointerData,
    hi_p: *mut CItemPointerData,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let lo = *lo_p.cast::<CItemPointerData>();
        let hi = *hi_p.cast::<CItemPointerData>();
        let mn = ((u64::from(lo.bi_hi) << 16 | u64::from(lo.bi_lo)) << 16) | u64::from(lo.ip_posid);
        let mx = ((u64::from(hi.bi_hi) << 16 | u64::from(hi.bi_lo)) << 16) | u64::from(hi.ip_posid);
        sc_set_tidrange_try(sc, mn, mx)?;
        let s = scan_rs_mut(sc);
        if s.validate_parts.is_none() {
            if s.view.is_null() {
                s.view = view_matching_res(s.rel, s.store, ptr::null(), ptr::null_mut(), s.cx)?;
            }
            let (v, mut parts) = (&*s.view, Vec::new());
            for (p, pl) in
                (sift_pg_base::guard::opt_slice(v.partlists, v.npartitions.max(0) as usize))
                    .iter()
                    .enumerate()
            {
                for i in 0..pl.nparts.max(0) as usize {
                    parts.push(ValidatePart {
                        desc: pl.parts.add(i),
                        partition: p,
                    });
                }
            }
            sift_host::sort::sort_by_key(&mut parts[..], |vp| {
                let d = &*vp.desc;
                if d.tid_max != 0 { d.tid_min } else { 0 }
            });
            s.validate_parts = Some(ValidateParts {
                parts,
                begin: 0,
                end: 0,
                next: 0,
            });
        }
        let vp = s
            .validate_parts
            .as_mut()
            .ok_or_else(|| sift_host::SiftError::invariant("validate_parts not initialized"))?;
        let mut keep = vp.end;
        for i in (vp.begin..vp.end).rev() {
            let p = vp.parts[i];
            if !part_tid_excludes(&*p.desc, s.mintid, s.maxtid) {
                keep -= 1;
                vp.parts[keep] = p;
            }
        }
        vp.begin = keep;
        vp.next = keep;
        for p in &vp.parts[vp.end..] {
            let d = &*p.desc;
            let k = if d.tid_max != 0 { d.tid_min } else { 0 };
            if k > s.maxtid {
                break;
            }
            vp.end += 1;
        }
    }
    Ok(())
}
pub unsafe fn sc_page_try(sc: *mut sift_abi::HostScan, cr: bool) -> Result<*mut c_void, SiftError> {
    unsafe {
        let s = scan_rs_mut(sc);
        if s.page.is_null() && cr {
            (sift_rs_tbl_f2_page_open(
                sc,
                s.store,
                ptr::from_mut(&mut s.vis).cast(),
                s.delta,
                s.cx,
                s.rowcx,
                &mut s.page,
            ))?;
        }
        Ok(s.page)
    }
}
pub unsafe fn sc_tid_valid_try(
    sc: *mut sift_abi::HostScan,
    b: u32,
    off: u16,
) -> Result<bool, SiftError> {
    let rel = unsafe { crate::leaf::aux::scan_rel(sc) };
    let nb = crate::leaf::page_smp::virtual_blocks(rel.cast())?;
    let clamped = nb.min(u64::from(INVALID_BLOCK_NUMBER));
    Ok(u64::from(b) < clamped && off >= 1 && u32::from(off) <= SIFT_TBL_ROWS_PER_VBLOCK)
}
pub unsafe fn sift_tbl_f2_scan_judge_alive(
    sc: *mut sift_abi::HostScan,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        let s = scan_rs_mut(sc);
        s.alive_snap = snap.cast();
        sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut s.alive_vis).cast(), s.rel, snap);
    }
}
pub unsafe fn sift_tbl_f2_scan_row_alive(sc: *mut sift_abi::HostScan) -> bool {
    let s = unsafe { scan_rs_mut(sc) };
    let r = s.r as usize;
    ((s.alive[r / 64] >> (r % 64)) & 1) != 0
}
pub unsafe fn sift_tbl_f2_scan_saw_col_delta(sc: *mut sift_abi::HostScan) -> bool {
    unsafe { scan_rs_mut(sc) }.saw_col_delta
}
pub unsafe extern "C" fn sift_tbl_f2_scan_set_prune(
    sc: *mut sift_abi::HostScan,
    p: *const SiftTblF2Prune,
) {
    unsafe { scan_rs_mut(sc) }.prune = p.cast();
}
pub unsafe fn sift_tbl_f2_scan_location(sc: *mut sift_abi::HostScan) -> CSiftF2Loc {
    let s = unsafe { scan_rs_mut(sc) };
    let Some(w) = s.window.as_ref() else {
        return sift_pg_base::zero::FromZeros::new_zeroed();
    };
    let entry = w.parts[w.units[s.unit].part_idx as usize].entry;
    CSiftF2Loc {
        entry,
        gb: s.gb.cast(),
        row: s.r as u16,
        _pad0: [0; 6],
        captured_version: 0,
    }
}
