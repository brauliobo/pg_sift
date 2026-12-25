//! Direct Rust replacement for `src/host_pg/table_f2_scan_pg.c`.

#[path = "scan_ops.rs"]
mod ops;
#[path = "scan_window.rs"]
mod window;
pub(crate) use ops::*;
pub(crate) use window::*;

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2_fsm_manifest_ffi::mf_io::{CSiftSourceCursor, CSiftSourcePage};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{sift_source_close, sift_source_next};
use crate::f2_storage::store::store_open_impl;
use crate::f2_storage::store::types_scan::{CSiftF2GranuleBuf, CSiftTblVis};
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_cache_ffi::CSiftPlanSnapshot;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_root_scan_ffi::slab_view::{
    sift_f2_parallel_view, sift_f2_slab_desc_read, view_matching_res,
};
use crate::f2d_storage_ffi::f2_tail_ffi::prims::sift_f2s3_chk_mcxt_create_try;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_core_ffi::dispatch::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_free;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::{sift_f2_gbuf_unref, sift_r3_gbuf_tids};
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_r3_pin_open;
use crate::r3_f2_gp_ffi::gbuf_ffi::slice::sift_f2_gbuf_load_maint;
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
    sift_r3_stage_flush, sift_r3_stage_flush_with_deletes,
};
use crate::r3_f2_pc_ffi::tier_prefetch::sift_tier_pf_close;
use crate::r3_f2_pc_ffi::tier_remote_api::sift_tier_pf_table_step;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};
use crate::r3_tbl2_ffi::cd_api_ext::sift_epq_ack_on_mvcc_fetch;
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaDirEntry;
use crate::r3_tbl2_ffi::cd_scan::{
    sift_col_delta_scan_part_map, sift_col_delta_scan_reset, sift_col_delta_scan_set_tail,
    sift_col_delta_scan_set_view, sift_rs_col_delta_scan_attach, sift_rs_col_delta_scan_begin,
    sift_rs_col_delta_scan_granule,
};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, SIFT_TBL_ROWS_PER_VBLOCK, c_op, d_op, hold_gbuf_try, hold_pin_try,
    sift_f2_pg_gc_op_try, sift_f2_pg_rel_info, sift_f2_pg_ser_op_try, sift_f2_pg_slot_tid,
    sift_f2_pg_snap_info,
};
use crate::r3_tbl2_ffi::tbl_f2_engines::{sift_rs_f2_analyze_blk_range, sift_rs_f2_scan_next_sel};
use crate::r3_tbl2_ffi::tbl_mvcc::{
    sift_rs_tbl_f2_pending_index_head, sift_rs_tbl_f2_vis_begin, sift_rs_tbl_f2_vis_deletes,
    sift_rs_tbl_f2_vis_failed_inserts, sift_rs_tbl_f2_vis_granule, sift_rs_tbl_f2_vis_inserts,
    sift_rs_tbl_f2_vis_scan_dirty_row,
};
use crate::r3_tbl2_ffi::tbl_page_sample::{
    sift_rs_tbl_f2_nvblocks, sift_rs_tbl_f2_page_end, sift_rs_tbl_f2_page_open,
};
use crate::r3_tbl2_ffi::tbl_scan_prune::{
    CScanRoot, sift_rs_scan_freeze_parts, sift_rs_scan_freeze_required,
    sift_rs_scan_next_partition, sift_rs_tbl_f2_parallelscan_reinitialize,
    sift_rs_tbl_f2_prune_granule, sift_rs_tbl_f2_prune_part, sift_rs_tbl_f2_prune_rows,
    sift_rs_tbl_f2_prune_slab, sift_rs_tbl_f2_prune_spans, sift_rs_tbl_f2_read_root,
};
use crate::r3_tbl2_ffi::tbl_slot_fetch::{
    sift_rs_f2_slot_store, sift_rs_tbl_f2_flush_host_pending,
};
use crate::r3_tbl2_ffi::tbl_vac_dml_scan::{
    sift_rs_f2_par_img_clear, sift_rs_f2_par_img_push, sift_rs_f2_par_img_subxact,
    sift_rs_f2_par_img_take,
};
use crate::r3_tbl2_ffi::{
    INVALID_BLOCK_NUMBER, SNAPSHOT_DIRTY, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB,
};

const SO_TYPE_SEQSCAN: u32 = 1 << 0;
const SO_TYPE_ANALYZE: u32 = 1 << 5;
const SO_TYPE_TIDRANGESCAN: u32 = 1 << 4;
const SIFT_TBL_SCAN_UNIT_GRANULES: u32 = 16;

use crate::r3_core_ffi::crt::runtime::sift_r3_host_current_subxid;

unsafe extern "C" {
    fn sift_f2_pin_unhold(pin: *mut c_void);
    fn sift_f2_gbuf_unhold(gb: *mut c_void);
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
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
#[derive(Copy, Clone)]
pub(crate) struct CScanPartRef {
    pub entry: CSiftPartitionEntry,
    pub desc: CSiftPartDesc,
    pub tail: CSiftPartTailView,
    pub manifest_ver: u64,
    pub cd_off: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CScanUnit {
    pub part_idx: u32,
    pub first: u32,
    pub n: u32,
}

#[repr(C)]
pub(crate) struct CScanWindow {
    pub parts: [CScanPartRef; 16],
    pub units: [CScanUnit; 32],
    pub prefix: [i64; 33],
    pub nparts: c_int,
    pub n: c_int,
}

#[repr(C)]
pub(crate) struct CUnitCursor {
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

#[repr(C)]
struct CSiftF2Spans {
    items: *mut [u32; 2],
    local: [[u32; 2]; 16],
}

#[repr(C)]
struct ParImage {
    relid: u32,
    subid: u32,
    view: *const CSiftPlanSnapshot,
    cx: *mut c_void,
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
    rel: *mut c_void,
    snap: *mut c_void,
    flags: u32,
    par: *mut c_void,
    store: *mut CSiftF2Store,
    cx: *mut c_void,
    rowcx: *mut c_void,
    slabs: *mut c_void,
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

thread_local! {
    static SC_PAR_HOOKED: Cell<bool> = const { Cell::new(false) };
    static LAST_SCAN_WORK: Cell<CSiftScanWork> = Cell::new(CSiftScanWork::default());
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_last_scan_work(out: *mut CSiftScanWork) {
    unsafe { *out = LAST_SCAN_WORK.get() };
}

fn part_tid_excludes(d: &CSiftPartDesc, mintid: u64, maxtid: u64) -> bool {
    d.tid_max != 0 && (d.tid_max < mintid || d.tid_min > maxtid)
}

unsafe fn scan_rs_mut<'a>(sc: *mut c_void) -> &'a mut ScanStateRs {
    let mut io = CSiftF2PgIo {
        p1: sc,
        a: 0,
        ..Default::default()
    };
    let _ = d_op(14, &mut io);
    unsafe { &mut *io.p2.cast::<ScanStateRs>() }
}

extern "C" fn sc_par_free_im(p: *mut c_void) {
    if !p.is_null() {
        let im = unsafe { Box::from_raw(p.cast::<ParImage>()) };
        unsafe { pg_mcxt_delete(im.cx) };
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

pub(crate) unsafe fn sc_par_estimate_try(
    rel: *mut c_void,
    o: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| unsafe { sift_r3_stage_flush_with_deletes(rel, eb) })?;
        let mut cx_io = CSiftF2PgIo {
            p2: unsafe { crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_top_xact_cx() },
            cp0: c"sift table parallel scan units".as_ptr().cast(),
            ..Default::default()
        };
        d_op(19, &mut cx_io)?;
        let cx = cx_io.p1;
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let res = (|| -> Result<Box<ParImage>, SiftError> {
            let store = store_open_impl(rel)?;
            let mut rid = 0u32;
            unsafe {
                sift_f2_pg_rel_info(
                    rel,
                    ptr::null_mut(),
                    &mut rid,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            let cur_sub = unsafe { sift_r3_host_current_subxid() };
            let mut base_io = CSiftF2PgIo {
                a: 3,
                ..Default::default()
            };
            d_op(15, &mut base_io)?;
            let mut bytes = base_io.u0 as usize;
            let mut view = ptr::null();
            let mut fr = false;
            host_try(|eb| unsafe { sift_rs_scan_freeze_required(rel, store.cast(), &mut fr, eb) })?;
            if fr {
                view = unsafe { sift_f2_parallel_view(rel, store.cast(), cx) };
                let v = unsafe { &*view };
                for i in 0..v.npartitions.max(0) as usize {
                    let np = unsafe { (*v.partlists.add(i)).nparts }.max(0) as usize;
                    let ncd = unsafe { (*v.tails.cast::<CSiftPartTailView>().add(i)).ncd_entries }
                        as usize;
                    bytes = bytes
                        .saturating_add(np.saturating_mul(size_of::<CScanPartRef>()))
                        .saturating_add(ncd.saturating_mul(size_of::<CSiftColDeltaDirEntry>()));
                }
            }
            Ok(Box::new(ParImage {
                relid: rid,
                subid: cur_sub,
                view,
                cx,
                bytes,
            }))
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        let im = match res {
            Ok(v) => v,
            Err(e) => {
                unsafe { pg_mcxt_delete(cx) };
                return Err(e);
            }
        };
        let bytes = im.bytes;
        let rid = im.relid;
        let subid = im.subid;
        let top = unsafe { crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_top_xact_cx() };
        let old2 = unsafe { sift_r3_mcxt_switch(top) };
        unsafe { sift_xact_touch() };
        if !SC_PAR_HOOKED.get() {
            unsafe {
                sift_xact_callback(Some(sc_par_xend), ptr::null_mut());
                sift_subxact_callback(Some(sc_par_sub), ptr::null_mut());
            }
            SC_PAR_HOOKED.set(true);
        }
        unsafe {
            sift_rs_f2_par_img_push(rid, subid, Box::into_raw(im).cast());
            sift_r3_mcxt_switch(old2);
            *o = bytes;
        }
        Ok(())
    })
}

pub(crate) unsafe fn sc_par_init_try(
    rel: *mut c_void,
    pscan: *mut c_void,
    o: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut rid = 0u32;
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                ptr::null_mut(),
                &mut rid,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let raw = unsafe { sift_rs_f2_par_img_take(rid) };
        let im = unsafe { Box::from_raw(raw.cast::<ParImage>()) };
        d_op(
            15,
            &mut CSiftF2PgIo {
                p0: rel,
                p1: pscan,
                a: 0,
                ..Default::default()
            },
        )?;
        if !im.view.is_null() {
            unsafe { sift_rs_scan_freeze_parts(pscan, im.view.cast(), im.bytes) };
        } else {
            let cur = unsafe { crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current() };
            let _ = d_op(
                22,
                &mut CSiftF2PgIo {
                    p0: rel,
                    p1: cur,
                    ..Default::default()
                },
            )?;
            let mut root = CScanRoot::default();
            host_try(|eb| unsafe { sift_rs_tbl_f2_read_root(rel, &mut root, eb) })?;
            let par = unsafe {
                &mut *pscan.cast::<crate::r3_tbl2_ffi::pg_leaf::scan_prune::CSiftTblF2Parallel>()
            };
            par.root = root;
        }
        unsafe {
            sift_rs_tbl_f2_parallelscan_reinitialize(pscan);
            *o = im.bytes;
            pg_mcxt_delete(im.cx);
        }
        Ok(())
    })
}

pub(crate) unsafe fn sc_set_snapshot_try(
    sc: *mut c_void,
    sn: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { scan_rs_mut(sc) };
        s.snap = sn;
        d_op(
            14,
            &mut CSiftF2PgIo {
                p1: sc,
                p2: sn,
                a: 1,
                ..Default::default()
            },
        )?;
        unsafe { sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut s.vis).cast(), s.rel, sn) };
        host_try(|eb| unsafe { sift_f2_pg_ser_op_try(s.rel, sn, 0, 2, ptr::null_mut(), eb) })
    })
}

pub(crate) unsafe fn sc_validate_window_try(
    sc: *mut c_void,
    lo_p: *mut c_void,
    hi_p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let lo = unsafe { *lo_p.cast::<CItemPointerData>() };
        let hi = unsafe { *hi_p.cast::<CItemPointerData>() };
        let mn = ((u64::from(lo.bi_hi) << 16 | u64::from(lo.bi_lo)) << 16) | u64::from(lo.ip_posid);
        let mx = ((u64::from(hi.bi_hi) << 16 | u64::from(hi.bi_lo)) << 16) | u64::from(hi.ip_posid);
        host_try(|eb| unsafe { sc_set_tidrange_try(sc, mn, mx, eb) })?;
        let s = unsafe { scan_rs_mut(sc) };
        if s.validate_parts.is_none() {
            if s.view.is_null() {
                s.view = unsafe {
                    view_matching_res(s.rel, s.store.cast(), ptr::null(), ptr::null_mut(), s.cx)?
                };
            }
            let v = unsafe { &*s.view };
            let mut parts = Vec::new();
            for p in 0..v.npartitions.max(0) as usize {
                let pl = unsafe { &*v.partlists.add(p) };
                for i in 0..pl.nparts.max(0) as usize {
                    parts.push(ValidatePart {
                        desc: unsafe { pl.parts.add(i) },
                        partition: p,
                    });
                }
            }
            parts.sort_by_key(|vp| {
                let d = unsafe { &*vp.desc };
                if d.tid_max != 0 { d.tid_min } else { 0 }
            });
            s.validate_parts = Some(ValidateParts {
                parts,
                begin: 0,
                end: 0,
                next: 0,
            });
        }
        let vp = s.validate_parts.as_mut().unwrap();
        let mut keep = vp.end;
        let mut i = vp.end;
        while i > vp.begin {
            i -= 1;
            let p = vp.parts[i];
            if !part_tid_excludes(unsafe { &*p.desc }, s.mintid, s.maxtid) {
                keep -= 1;
                vp.parts[keep] = p;
            }
        }
        vp.begin = keep;
        vp.next = keep;
        while vp.end < vp.parts.len() {
            let d = unsafe { &*vp.parts[vp.end].desc };
            let k = if d.tid_max != 0 { d.tid_min } else { 0 };
            if k > s.maxtid {
                break;
            }
            vp.end += 1;
        }
        Ok(())
    })
}

pub(crate) unsafe fn sc_page_try(
    sc: *mut c_void,
    cr: bool,
    o: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { scan_rs_mut(sc) };
        if s.page.is_null() && cr {
            host_try(|eb| unsafe {
                sift_rs_tbl_f2_page_open(
                    sc,
                    s.store.cast(),
                    ptr::from_mut(&mut s.vis).cast(),
                    s.delta,
                    s.cx,
                    s.rowcx,
                    &mut s.page,
                    eb,
                )
            })?;
        }
        unsafe { *o = s.page };
        Ok(())
    })
}

pub(crate) unsafe fn sc_tid_valid_try(
    sc: *mut c_void,
    b: u32,
    off: u16,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = unsafe { crate::r3_tbl2_ffi::pg_leaf::aux::scan_rel(sc) };
        let mut nb = 0u64;
        host_try(|eb| unsafe { sift_rs_tbl_f2_nvblocks(rel, &mut nb, eb) })?;
        let clamped = nb.min(u64::from(INVALID_BLOCK_NUMBER));
        unsafe {
            *o = u64::from(b) < clamped && off >= 1 && u32::from(off) <= SIFT_TBL_ROWS_PER_VBLOCK
        };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_judge_alive(sc: *mut c_void, snap: *mut c_void) {
    let s = unsafe { scan_rs_mut(sc) };
    s.alive_snap = snap;
    unsafe { sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut s.alive_vis).cast(), s.rel, snap) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_row_alive(sc: *mut c_void) -> bool {
    let s = unsafe { scan_rs_mut(sc) };
    let r = s.r as usize;
    ((s.alive[r / 64] >> (r % 64)) & 1) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_saw_col_delta(sc: *mut c_void) -> bool {
    unsafe { scan_rs_mut(sc) }.saw_col_delta
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_set_prune(sc: *mut c_void, p: *const c_void) {
    unsafe { scan_rs_mut(sc) }.prune = p;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_location(sc: *mut c_void) -> CSiftF2Loc {
    let s = unsafe { scan_rs_mut(sc) };
    let w = s.window.as_ref().unwrap();
    let entry = w.parts[w.units[s.unit].part_idx as usize].entry;
    CSiftF2Loc {
        entry,
        gb: s.gb.cast(),
        row: s.r as u16,
        captured_version: 0,
    }
}
