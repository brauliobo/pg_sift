pub(crate) mod prelude {

    pub(crate) use crate::consts::{SIFT_BLCKSZ, SIFT_LANES, SIFT_PAGE_DATA_OFFSET};
    pub(crate) use crate::dml::core_orch::sift_tbl_rel;
    pub(crate) use crate::host::sift_log_maint;
    pub(crate) use crate::host::sift_pacer_note_lock_yield;
    pub(crate) use crate::host::{promote_locked, sift_mops_of, sift_mops_rewrite_ex};
    pub(crate) use crate::host::{sift_api_shrink_blocked_by, sift_inspect_set_busy};
    pub(crate) use crate::host::{sift_errctx_pop, sift_errctx_push_diagnostic};
    pub(crate) use crate::host::{sift_mem_budget_bytes, sift_mem_init_sub};
    pub(crate) use crate::host::{
        sift_rs_r3_store_block_extents, sift_rs_r3_store_orphans,
        sift_rs_r3_store_segment_blocks_since,
    };
    pub(crate) use crate::lane::ops::{lane_hdr_ptr, lane_head_ptr};
    pub(crate) use crate::seg::core_exports::sift_cseg_dir_units;
    pub(crate) use crate::store::eng::tbl_seg_load_rs;
    pub(crate) use crate::store::host::{
        GetCurrentTimestamp, MemoryContextDelete, PG_ACCESS_EXCLUSIVE_LOCK, PG_BUF_SHARE,
        PG_ELEVEL_ERROR, PG_ROW_EXCLUSIVE_LOCK, PG_SHARE_UPDATE_EXCLUSIVE_LOCK, RecoveryInProgress,
        SIFT_ACTIVE_LOCK_BLKNO, SIFT_LOAD_LOCK_BLKNO, SIFT_PT_SEGHEADER, SIFT_PT_WBUFDATA,
        SIFT_PT_WBUFHEADER, SIFT_WBUFPAGE_PJDIR, STORE_EXCLUSIVE_LOCK, STORE_NO_LOCK,
        UnlockRelationOid, UnlockReleaseBuffer, UnregisterSnapshot, bms_free, check_interrupts,
        check_page_rs, cond_lock_page, current_mcxt, lock_page, page_set_used, raise_ereport,
        rel_info, rel_name_string, rel_nblocks, sift_cseg_close, sift_cseg_live_rows,
        sift_cseg_preagg_bytes, sift_cseg_ver_range, sift_maint_standby_info, sift_maint_unlock,
        sift_maintenance_busy, sift_tbl_seg_unfrozen, switch_mcxt, unlock_page, visit_phase,
    };
    pub(crate) use crate::store::inspect::{
        CF1DirSummary, sift_rs_f1_inspect_dir_summary, sift_rs_f1_inspect_progress_total,
        sift_rs_f1_inspect_status_bytes,
    };
    pub(crate) use crate::store::ops::CSiftDirChange;
    pub(crate) use crate::store::ops::CSiftDirSnapshot;
    pub(crate) use crate::store::ops::dir_read_rs;
    pub(crate) use crate::store::ops::dir_update_rs;
    pub(crate) use crate::store::ops::meta_update_rs;
    pub(crate) use crate::store::ops::sift_dir_free;
    pub(crate) use crate::store::ops::store_free_stats_rs;
    pub(crate) use crate::store::relocate::{
        SiftRsF1StoreRelocateArgs, SiftRsF1StoreShiftArgs, sift_rs_f1_store_relocate,
        sift_rs_f1_store_shift, sift_store_relocated_block,
    };
    pub(crate) use crate::store::shrink_layout::{
        SiftRsF1StoreShrinkArgs, sift_rs_f1_store_shrink,
    };
    pub(crate) use crate::store::space::CFreeStats;
    pub(crate) use crate::store::space_ops::sift_maint_space_worth;
    pub(crate) use crate::store::types::{CSiftExtent, CSiftSegEntry};
    pub(crate) use crate::tomb::ops::sift_tomb_entries;
    pub(crate) use crate::tomb::write::CPairJournalPageSummaryV1;
    pub(crate) use core::ffi::{CStr, c_char, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use sift_abi::pg::INVALID_BUFFER;
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::SiftSegKind;
    pub(crate) use sift_pg_base::pg::frame::pg_rs_call;
    pub(crate) use sift_pg_core::sys::root::format_ux::sift_fmt_bytes;
}
use self::prelude::*;
use crate::store::host::{InspectLimits, InspectRuntime, StoreCallback, StoreLock};
pub(crate) use crate::store::inspect_ops::{
    f1i_verify_run_rs, f1s_orphan_sweep_rs, insp_cb_dispatch,
};
pub use crate::store::space_steps::{F1sRunMoveStepRsArgs, f1s_run_move_step_rs};
pub(crate) use crate::store::space_steps::{
    f1s_run_chain_step_rs, f1s_run_shift_step_rs, f1s_run_shrink_step_rs, f1s_test_space_error_rs,
    space_step_cb_dispatch,
};
use sift_pg_base::pg_leaf;
pub(crate) const CUT_LOCK_WAIT_MS: i32 = 250;
pub(crate) const CUT_LOCK_NAP_MS: i32 = 5;
pub(crate) use crate::abi::consts_shared::SIFT_SHRINK_OPEN;
pub(crate) use sift_pg_base::abi::consts::QUANTITY_BUFFER_BYTES;
pub(crate) const SHRINK_BLOCKED_BY_STANDBY: u16 = 1;
pub(crate) use crate::consts::SHRINK_BLOCKED_BY_LOCK;
pub(crate) const SIFT_SHRINK_SNAPSHOT: u16 = 3;
pub(crate) use crate::abi::consts::{SIFT_API_COL, SIFT_API_TABLE};
pub(crate) use crate::abi::consts_shared::SIFT_API_BM25;
pub(crate) use crate::bm25::pg_b::maint::SIFT_JOB_PROMOTE;
pub(crate) use crate::consts::{SKIP_FALLBACK, SKIP_LOCK, SKIP_SNAPSHOT, SKIP_STANDBY};
pub(crate) const STORE_JOB_MERGE: u32 = 2;
pub(crate) const STORE_JOB_REWRITE: u32 = 3;
pub(crate) use crate::abi::consts::{SIFT_META_LONG_WORDS, SIFT_META_QUARANTINED};
pub(crate) use crate::consts::{SIFT_TBL_SEG_TOMB, SIFT_TBL_SEG_WBUF};
pub(crate) const SIFT_CHAIN_BELOW_FALLBACK: u32 = 1;
pub(crate) const SIFT_CHAIN_BELOW_DEFER: u32 = 2;
pub(crate) use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_CHECK_WHOLE};
/* PartRow column indices (`src/core/scan_types.h`) */
pub(crate) const PC_PART_GEN: usize = 1;
pub(crate) const PC_LEVEL: usize = 2;
pub(crate) const PC_KIND: usize = 3;
pub(crate) const PC_ROWS: usize = 4;
pub(crate) const PC_DEAD_ROWS: usize = 5;
pub(crate) const PC_BYTES: usize = 6;
pub(crate) const PC_GRANULES: usize = 7;
pub(crate) const PC_EXTENTS: usize = 8;
pub(crate) const PC_HAS_DV: usize = 9;
pub(crate) const PC_UNFROZEN: usize = 10;
pub(crate) const PC_MIN_XID: usize = 11;
pub(crate) const PC_MAX_XID: usize = 12;
pub(crate) const PC_PREAGG_BYTES: usize = 13;
pub(crate) const PC_NCOLS: usize = 14;
/* StatusRow column indices */
pub(crate) const ST_UTIL_PCT: usize = 17;
pub(crate) const ST_DATA_BYTES: usize = 18;
pub(crate) const ST_META_BYTES: usize = 19;
pub(crate) const ST_L0_SLABS: usize = 26;
pub(crate) const ST_L0_PARTS: usize = 27;
pub(crate) const ST_L1_PARTS: usize = 28;
pub(crate) const STATUS_GRANULES_COLUMN: usize = 32;
pub(crate) const ST_MAINT_DUE: usize = 36;
pub(crate) const STATUS_MAINT_FAILURES_COLUMN: usize = 37;
pub(crate) const ST_LAST_MAINT_AT: usize = 38;
pub(crate) use crate::abi::consts_shared::ST_NCOLS;
unsafe extern "C" {
    static LockTimeout: c_int;
    pub(crate) fn sift_maint_switch_segments(
        m: *mut sift_abi::handles::SiftMetaPageData,
        d: *mut sift_abi::handles::SiftDirectoryData,
        x: *mut c_void,
        a: *mut c_void,
    );
}
#[repr(C)]
pub(crate) struct ShrinkNote {
    pub(crate) why: u16,
    pub(crate) _pad: [u8; 6],
    pub(crate) shrunk: i64,
}
/// C-ABI `SpaceMove` (`src/core/maint/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSpaceMove {
    pub entry: *const CSiftSegEntry,
    pub release: *mut CSiftExtent,
    pub nrelease: c_int,
    pub limit: u32,
    pub budget: u64,
    pub written: u64,
    pub header: u32,
    pub _pad: u32,
    pub relocate_page: *const c_void,
    pub recut: u64,
}
#[repr(C)]
pub(crate) struct CSpaceShift {
    pub(crate) entry: *const CSiftSegEntry,
    pub(crate) budget: u64,
    pub(crate) release: *mut CSiftExtent,
    pub(crate) nrelease: c_int,
    pub(crate) written: u64,
}
#[repr(C)]
pub(crate) struct SpaceShrinkArg {
    pub(crate) entry: *const CSiftSegEntry,
    pub(crate) keep: u32,
    pub(crate) budget: u64,
    pub(crate) release: *mut CSiftExtent,
    pub(crate) nrelease: c_int,
    pub(crate) written: u64,
}
#[repr(C)]
pub(crate) struct SpaceChainArg {
    pub(crate) keep: u32,
    pub(crate) deferred: bool,
}
#[repr(C)]
pub(crate) struct SiftMaintSwitch {
    pub(crate) part_first: c_int,
    pub(crate) part_n: c_int,
    pub(crate) part_lo: *const c_void,
    pub(crate) old: *const u64,
    pub(crate) nold: c_int,
    pub(crate) _pad: u32,
    pub(crate) neu: *const CSiftSegEntry,
    pub(crate) more: *const CSiftSegEntry,
    pub(crate) nmore: c_int,
    pub(crate) inserted: u32,
}
impl SiftMaintSwitch {
    pub(crate) fn one(old: *const u64, neu: *const CSiftSegEntry) -> Self {
        Self {
            part_first: 0,
            part_n: 0,
            part_lo: ptr::null(),
            old,
            nold: 1,
            _pad: 0,
            neu,
            more: ptr::null(),
            nmore: 0,
            inserted: 0,
        }
    }
}
#[repr(C)]
pub(crate) struct InspectRelation {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) am: u32,
    pub(crate) peek_status: u32,
    pub(crate) peek_major: u16,
    pub(crate) peek_minor: u16,
    pub(crate) peek_flags: u32,
    pub(crate) peek_magic: u32,
    pub(crate) peek_used: u32,
    pub(crate) inspect: *const c_void,
}
pub(crate) use crate::abi::engine::CApiSpace;
const _: () = assert!(size_of::<CApiSpace>() == 208);
pub(crate) use crate::bm25::pg_b::exports_plan::CSiftIndexStats;
const _: () = assert!(size_of::<CSiftIndexStats>() == 32);
#[repr(C)]
pub(crate) struct StoreMaintenanceResult {
    pub(crate) busy: bool,
    pub(crate) _p0: [u8; 7],
    pub(crate) dead_rows: i64,
    pub(crate) promoted: i32,
    pub(crate) merged: i32,
    pub(crate) blocks_before: i64,
    pub(crate) blocks_after: i64,
    pub(crate) step: u32,
    pub(crate) shrink_blocked: u16,
    pub(crate) _p1: u16,
}
const _: () = assert!(size_of::<StoreMaintenanceResult>() == 48);
pub use crate::dml::leaf::CSiftTblMaintain;
const _: () = assert!(size_of::<CSiftTblMaintain>() == 32);
#[repr(C)]
pub(crate) struct SegmentPartRow {
    pub(crate) rsi: *mut sift_abi::handles::ReturnSetInfo,
    pub(crate) v: [u64; PC_NCOLS],
    pub(crate) nulls: [bool; PC_NCOLS],
}
#[repr(C)]
pub(crate) struct StoreStatusRow {
    pub(crate) v: [u64; ST_NCOLS],
    pub(crate) nulls: [bool; ST_NCOLS],
}
#[repr(C)]
pub(crate) struct CSiftF1VerifyOps {
    pub(crate) tracker_name: *const c_char,
    pub(crate) cxt_name: *const c_char,
    pub(crate) step_store: *const c_void,
    pub(crate) after_store: *const c_void,
    pub(crate) step_segment: *const c_void,
    pub(crate) step_totals: *const c_void,
    pub(crate) step_extra: *const c_void,
    pub(crate) step_heap: *const c_void,
    pub(crate) cleanup: *const c_void,
    pub(crate) seg_test_gate: c_int,
    pub(crate) _pad: u32,
}
const _: () = assert!(size_of::<CSiftF1VerifyOps>() == 80);
#[inline]
pub(crate) fn fmt_bytes_str(bytes: u64) -> String {
    let mut buf = [0u8; QUANTITY_BUFFER_BYTES];
    unsafe { sift_fmt_bytes(buf.as_mut_ptr().cast(), buf.len(), bytes) };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}
pub(crate) unsafe fn f1s_read_checked_page_rs(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    ptype: u16,
    generation: u64,
    page_out: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (b, p) = sift_pg_base::try_status!(
            value,
            crate::store::host::read_buf_mode(rel, blk, 1, PG_BUF_SHARE, err)
        );
        let st = check_page_rs(rel, b, ptype, generation, err);
        if st.is_ok() {
            ptr::copy_nonoverlapping(p, page_out, SIFT_BLCKSZ);
        }
        UnlockReleaseBuffer(b);
        st
    }
}
pub(crate) struct F1sRemapPageRsArgs<'a0> {
    pub(crate) raw_page: *mut u8,
    pub(crate) ptype: u16,
    pub(crate) generation: u64,
    pub(crate) data_ext: *const CSiftExtent,
    pub(crate) ndata: i32,
    pub(crate) map: *const c_void,
    pub(crate) reloc_cb: *const c_void,
    pub(crate) call_cb: bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn f1s_remap_page_rs(
    F1sRemapPageRsArgs {
        raw_page,
        ptype,
        generation,
        data_ext,
        ndata,
        map,
        reloc_cb,
        call_cb,
        err,
    }: F1sRemapPageRsArgs<'_>,
) -> SiftStatus {
    unsafe {
        ptr::write_unaligned(raw_page.add(SIFT_BLCKSZ - 8).cast::<u64>(), generation);
        if u32::from(ptype) == SIFT_PT_SEGHEADER as u32 {
            let h = raw_page.add(SIFT_PAGE_DATA_OFFSET);
            ptr::write_unaligned(h.cast::<u64>(), generation);
            ptr::write_unaligned(h.add(128).cast::<u32>(), ndata as u32);
            if ndata > 0 {
                ptr::copy_nonoverlapping(
                    data_ext,
                    h.add(132).cast::<CSiftExtent>(),
                    ndata as usize,
                );
            }
            page_set_used(
                raw_page,
                (132 + ndata.max(0) as usize * size_of::<CSiftExtent>()) as u32,
            );
            let live_np = ptr::read_unaligned(h.add(48).cast::<u32>());
            if live_np > 0 {
                let lf = ptr::read_unaligned(h.add(44).cast::<u32>());
                let nlf = sift_store_relocated_block(lf, map.cast());
                ptr::write_unaligned(h.add(44).cast::<u32>(), nlf);
            }
        } else if u32::from(ptype) == SIFT_PT_WBUFHEADER as u32 {
            let h = &mut *lane_hdr_ptr(raw_page);
            h.generation = generation;
            for k in 0..SIFT_LANES {
                h.lanes[k].head = sift_store_relocated_block(h.lanes[k].head, map.cast());
                h.lanes[k].tail = sift_store_relocated_block(h.lanes[k].tail, map.cast());
            }
        } else if u32::from(ptype) == SIFT_PT_WBUFDATA as u32 {
            let hd = &mut *lane_head_ptr(raw_page);
            hd.next = sift_store_relocated_block(hd.next, map.cast());
            if (hd.flags & SIFT_WBUFPAGE_PJDIR) != 0 {
                let mut qa = pg_leaf!(InspectRuntime; n0: 21, p0: raw_page);
                qa.read();
                let v2 = qa.b0;
                let mut ga = pg_leaf!(InspectRuntime; n0: 23, b0: v2);
                ga.read();
                let init_b = ga.n1 as usize;
                let ents = raw_page
                    .add(SIFT_PAGE_DATA_OFFSET + init_b)
                    .cast::<CPairJournalPageSummaryV1>();
                visit_phase(8);
                for k in 0..hd.nrecs as usize {
                    let e = &mut *ents.add(k);
                    e.block = sift_store_relocated_block(e.block, map.cast());
                    e.next = sift_store_relocated_block(e.next, map.cast());
                }
                let mut sa = pg_leaf!(InspectRuntime; n0: 22, p0: raw_page);
                sa.read();
            }
        }
        if call_cb && !reloc_cb.is_null() {
            let mut a = pg_leaf!(StoreCallback; n0: 9, p0: reloc_cb.cast_mut(), p1: raw_page, p2: map.cast_mut());
            return a.call(err);
        }
    }
    SiftStatus::Ok
}
pub(crate) fn cut_lock_mode(rel: *mut sift_abi::HostRel) -> i64 {
    let ri = rel_info(rel);
    if ri.is_index && ri.indisready_false {
        STORE_EXCLUSIVE_LOCK
    } else {
        PG_ACCESS_EXCLUSIVE_LOCK
    }
}
pub(crate) fn f1s_online_fallback_possible(rel: *mut sift_abi::HostRel) -> bool {
    let ri = rel_info(rel);
    ri.is_index
        && cut_lock_mode(rel) == PG_ACCESS_EXCLUSIVE_LOCK
        && !ri.file_is_new
        && !unsafe { RecoveryInProgress() }
}
pub(crate) fn cut_say_truncated_rs(
    rel: *mut sift_abi::HostRel,
    what: *const c_char,
    elevel: i32,
    freed: u32,
    online: bool,
) {
    let mut eb = SiftErrBuf::default();
    let mut nblks = 0u32;
    let _ = rel_nblocks(rel, &mut nblks, &mut eb);
    let rname = rel_name_string(rel);
    let ws = unsafe { CStr::from_ptr(what) }.to_string_lossy();
    let sz = fmt_bytes_str(u64::from(freed) * SIFT_BLCKSZ as u64);
    let msg = format!(
        "{ws} \"{rname}\": truncated {} to {nblks} pages (reclaimed {sz}{})",
        nblks.wrapping_add(freed),
        if online { ", online" } else { "" }
    );
    let _ = raise_ereport(i64::from(elevel), 0, &msg, None, None, &mut eb);
}
pub(crate) fn cut_say_relocated_rs(rel: *mut sift_abi::HostRel, elevel: i32, bytes: u64) {
    let mut eb = SiftErrBuf::default();
    let rname = rel_name_string(rel);
    let sz = fmt_bytes_str(bytes);
    let msg = format!(
        "index \"{rname}\": relocated {sz} from the end of the file into lower free extents"
    );
    let _ = raise_ereport(i64::from(elevel), 0, &msg, None, None, &mut eb);
}
pub(crate) fn cut_say_skipped_rs(
    rel: *mut sift_abi::HostRel,
    what: *const c_char,
    elevel: i32,
    why: i32,
    blocks: i64,
    waited: i32,
    more: i64,
) -> u16 {
    let mut eb = SiftErrBuf::default();
    let rname = rel_name_string(rel);
    let ws = unsafe { CStr::from_ptr(what) }.to_string_lossy();
    let fmt_blk = |b: i64| fmt_bytes_str(b.max(0) as u64 * SIFT_BLCKSZ as u64);
    let (code, detail) = match why {
        SKIP_STANDBY => (
            SHRINK_BLOCKED_BY_STANDBY,
            format!(
                "not truncating while a standby streams: {blocks} free blocks ({}) stay",
                fmt_blk(blocks)
            ),
        ),
        SKIP_LOCK => (
            SHRINK_BLOCKED_BY_LOCK,
            format!(
                "not truncating, a lock is held on it (waited {waited} ms): {blocks} free blocks ({}) stay",
                fmt_blk(blocks)
            ),
        ),
        SKIP_FALLBACK => (
            SIFT_SHRINK_OPEN,
            format!(
                "a lock is held on it (waited {waited} ms): {blocks} blocks moved, {more} given back online ({})",
                fmt_blk(more)
            ),
        ),
        SKIP_SNAPSHOT => (
            SIFT_SHRINK_SNAPSHOT,
            format!(
                "{blocks} free blocks ({}) stay, held by a snapshot that may still read them",
                fmt_blk(blocks)
            ),
        ),
        _ => return SHRINK_BLOCKED_BY_LOCK,
    };
    let msg = format!("{ws} \"{rname}\": {detail}");
    let _ = raise_ereport(i64::from(elevel), 0, &msg, None, None, &mut eb);
    code
}
pub(crate) unsafe extern "C" fn stamp_shrink_cb(m: *mut c_void, arg: *mut c_void) -> bool {
    unsafe {
        let n = &*(arg.cast::<ShrinkNote>());
        let sb_p = m.byte_add(698).cast::<u16>();
        let ls_p = m.byte_add(680).cast::<i64>();
        if ptr::read_unaligned(sb_p) == n.why && n.shrunk == 0 {
            return false;
        }
        ptr::write_unaligned(sb_p, n.why);
        if n.shrunk != 0 {
            ptr::write_unaligned(ls_p, n.shrunk);
        }
        true
    }
}
pub(crate) fn f1s_note_shrink_rs(
    rel: *mut sift_abi::HostRel,
    why: u16,
    shrunk: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !rel_info(rel).is_index || RecoveryInProgress() {
            return SiftStatus::Ok;
        }
        let mut n = ShrinkNote {
            why,
            _pad: [0; 6],
            shrunk: if shrunk { GetCurrentTimestamp() } else { 0 },
        };
        if n.why == SIFT_SHRINK_OPEN {
            let mut fs = CFreeStats::default();
            crate::try_status!(store_free_stats_rs(rel, &mut fs, err));
            let mut nblks = 0u32;
            crate::try_status!(rel_nblocks(rel, &mut nblks, err));
            if sift_maint_space_worth(fs.blocks - fs.reusable, nblks) {
                n.why = SIFT_SHRINK_SNAPSHOT;
            }
        }
        meta_update_rs(rel, stamp_shrink_cb, ptr::from_mut(&mut n).cast(), err)
    }
}
pub(crate) fn cut_lock_try_rs(
    rel: *mut sift_abi::HostRel,
    mode: i64,
    nowait: bool,
    got_out: &mut bool,
    waited_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut qa = InspectLimits::default();
        qa.read();
        let (is_bgw, lt) = (qa.b2, LockTimeout);
        let wait_ms = if is_bgw || nowait {
            0
        } else if lt > 0 {
            lt.min(CUT_LOCK_WAIT_MS)
        } else {
            CUT_LOCK_WAIT_MS
        };
        let mut waited = 0i32;
        loop {
            let mut la = pg_leaf!(StoreLock; n0: 2, p0: rel, i0: mode);
            crate::try_status!(la.call(err));
            if la.b1 {
                *got_out = true;
                return SiftStatus::Ok;
            }
            if waited >= wait_ms {
                if is_bgw {
                    sift_pacer_note_lock_yield(rel_info(rel).oid);
                }
                *waited_out = waited;
                *got_out = false;
                return SiftStatus::Ok;
            }
            crate::try_status!(check_interrupts(err));
            let mut wa = pg_leaf!(StoreLock; n0: 4, i0: i64::from(CUT_LOCK_NAP_MS));
            crate::try_status!(wa.call(err));
            waited += CUT_LOCK_NAP_MS;
        }
    }
}
pub(crate) unsafe fn f1s_lock_for_cut_rs(
    rel: *mut sift_abi::HostRel,
    nowait: bool,
    mode_out: &mut i32,
    waited_out: &mut i32,
    standby_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let m = cut_lock_mode(rel);
        *standby_out = false;
        *mode_out = STORE_NO_LOCK as i32;
        *waited_out = 0;
        if m == PG_ACCESS_EXCLUSIVE_LOCK
            && !rel_info(rel).file_is_new
            && sift_maint_standby_info(ptr::null_mut(), ptr::null_mut())
        {
            *standby_out = true;
            return SiftStatus::Ok;
        }
        let (mut got, mut waited) = (false, 0i32);
        let st = cut_lock_try_rs(rel, m, nowait, &mut got, &mut waited, err);
        if st.is_ok() {
            *waited_out = waited;
            if got {
                *mode_out = m as i32;
            }
        }
        st
    }
}
pub(crate) unsafe fn f1s_cut_lock_rs(
    rel: *mut sift_abi::HostRel,
    mode: i32,
    nowait: bool,
    got_out: &mut bool,
    waited_out: *mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (mut got, mut waited) = (false, 0i32);
    let st = cut_lock_try_rs(rel, i64::from(mode), nowait, &mut got, &mut waited, err);
    if st.is_ok() {
        unsafe {
            *got_out = got;
            *waited_out = waited;
        }
    }
    st
}
/* ---- Space step callbacks (invoked by `run_step` via `sift_rs_f1_pg_cb`) ---- */
