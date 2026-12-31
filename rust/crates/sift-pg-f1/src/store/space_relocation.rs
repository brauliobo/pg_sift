use sift_pg_sys::pg::UnlockReleaseBuffer;
pub(crate) mod prelude {

    pub(crate) use crate::consts::SIFT_BLCKSZ;
    pub(crate) use crate::dml::core_orch::sift_tbl_rel;
    pub(crate) use crate::host::sift_log_maint;
    pub(crate) use crate::host::sift_pacer_note_lock_yield;
    pub(crate) use crate::host::{promote_locked, sift_mops_of, sift_mops_rewrite_ex};
    pub(crate) use crate::host::{sift_api_shrink_blocked_by, sift_inspect_set_busy};
    pub(crate) use crate::host::{sift_errctx_pop, sift_errctx_push_diagnostic};
    pub(crate) use crate::host::{sift_mem_budget_bytes, sift_mem_init_sub};
    pub(crate) use crate::host::{
        sift_rs_r3_store_block_extents, sift_rs_r3_store_orphans, sift_rs_r3_store_segment_blocks_since,
    };
    pub(crate) use crate::seg::core_exports::sift_cseg_dir_units;
    pub(crate) use crate::store::eng::tbl_seg_load_rs;
    pub(crate) use crate::store::fl::try_store_free_stats;
    pub(crate) use crate::store::host::{
        GetCurrentTimestamp, MemoryContextDelete, PG_ACCESS_EXCLUSIVE_LOCK, PG_BUF_SHARE, PG_ELEVEL_ERROR,
        PG_ROW_EXCLUSIVE_LOCK, PG_SHARE_UPDATE_EXCLUSIVE_LOCK, RecoveryInProgress, SIFT_ACTIVE_LOCK_BLKNO,
        SIFT_LOAD_LOCK_BLKNO, STORE_EXCLUSIVE_LOCK, STORE_NO_LOCK, UnregisterSnapshot, bms_free, current_mcxt,
        raise_ereport, rel_info, rel_name_string, sift_cseg_close, sift_cseg_live_rows, sift_cseg_preagg_bytes,
        sift_cseg_ver_range, sift_maint_standby_info, sift_maint_unlock, sift_maintenance_busy, sift_tbl_seg_unfrozen,
        switch_mcxt, unlock_page,
    };
    pub(crate) use crate::store::host::{
        try_check_interrupts, try_cond_lock_page, try_lock_page, try_raise_ereport, try_rel_nblocks,
    };
    pub(crate) use crate::store::inspect::{
        CF1DirSummary, sift_rs_f1_inspect_dir_summary, sift_rs_f1_inspect_progress_total,
        sift_rs_f1_inspect_status_bytes,
    };
    pub(crate) use crate::store::ops::CSiftDirChange;
    pub(crate) use crate::store::ops::CSiftDirSnapshot;
    pub(crate) use crate::store::ops::sift_dir_free;
    pub(crate) use crate::store::ops::{try_dir_read, try_meta_update};
    pub(crate) use crate::store::relocate::{sift_rs_f1_store_relocate, sift_rs_f1_store_shift};
    pub(crate) use crate::store::shrink_layout::sift_rs_f1_store_shrink;
    pub(crate) use crate::store::space::CFreeStats;
    pub(crate) use crate::store::space_ops::sift_maint_space_worth;
    pub(crate) use crate::store::types::{CSiftExtent, CSiftSegEntry};
    pub(crate) use crate::store::upd_run::try_dir_update;
    pub(crate) use crate::tomb::ops::sift_tomb_entries;
    pub(crate) use core::ffi::{CStr, c_char, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use sift_abi::pg::INVALID_BUFFER;
    pub(crate) use sift_f1_store::dir_substrate::wire::SiftSegKind;
    pub(crate) use sift_host::SiftError;
    pub(crate) use sift_pg_base::pg::frame::pg_result_out;
    pub(crate) use sift_pg_core::sys::root::format_ux::sift_fmt_bytes;
}
use self::prelude::*;
pub(crate) use crate::abi::consts::{SIFT_API_COL, SIFT_API_TABLE};
pub(crate) use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_CHECK_WHOLE};
pub(crate) use crate::abi::consts::{SIFT_META_LONG_WORDS, SIFT_META_QUARANTINED};
pub(crate) use crate::abi::consts_shared::SIFT_API_BM25;
pub(crate) use crate::abi::consts_shared::SIFT_SHRINK_OPEN;
pub(crate) use crate::consts::SHRINK_BLOCKED_BY_LOCK;
pub(crate) use crate::consts::{SIFT_TBL_SEG_TOMB, SIFT_TBL_SEG_WBUF};
pub(crate) use crate::consts::{SKIP_FALLBACK, SKIP_LOCK, SKIP_SNAPSHOT, SKIP_STANDBY};
use crate::store::host::{InspectLimits, StoreLock};
pub(crate) use crate::store::inspect_ops::{f1i_verify_run_rs, f1s_orphan_sweep_rs, insp_cb_dispatch};
pub use crate::store::space_steps::f1s_run_move_step_rs;
pub(crate) use crate::store::space_steps::{
    f1s_run_chain_step_rs, f1s_run_shift_step_rs, f1s_run_shrink_step_rs, f1s_test_space_error_rs,
    space_step_cb_dispatch,
};
pub(crate) use sift_abi::engine::JOB_PROMOTE as SIFT_JOB_PROMOTE;
pub(crate) use sift_f1_store::store_space_relocation_records::{
    CUT_LOCK_NAP_MS, CUT_LOCK_WAIT_MS, PC_BYTES, PC_DEAD_ROWS, PC_EXTENTS, PC_GRANULES, PC_HAS_DV, PC_KIND, PC_LEVEL,
    PC_MAX_XID, PC_MIN_XID, PC_NCOLS, PC_PART_GEN, PC_PREAGG_BYTES, PC_ROWS, PC_UNFROZEN, SHRINK_BLOCKED_BY_STANDBY,
    SIFT_CHAIN_BELOW_DEFER, SIFT_CHAIN_BELOW_FALLBACK, SIFT_SHRINK_SNAPSHOT, ST_DATA_BYTES, ST_L0_PARTS, ST_L0_SLABS,
    ST_L1_PARTS, ST_LAST_MAINT_AT, ST_MAINT_DUE, ST_META_BYTES, ST_UTIL_PCT, STATUS_GRANULES_COLUMN,
    STATUS_MAINT_FAILURES_COLUMN, STORE_JOB_MERGE, STORE_JOB_REWRITE, ShrinkNote, SpaceChainArg,
    StoreMaintenanceResult,
};
pub(crate) use sift_pg_base::abi::consts::QUANTITY_BUFFER_BYTES;
use sift_pg_base::pg_leaf;
/* PartRow column indices (`src/core/scan_types.h`) */
/* StatusRow column indices */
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
const _: () = assert!(size_of::<StoreMaintenanceResult>() == 48);
pub use crate::dml::leaf::CSiftTblMaintain;
const _: () = assert!(size_of::<CSiftTblMaintain>() == 32);
#[repr(C)]
pub(crate) struct SegmentPartRow {
    pub(crate) rsi: *mut sift_pg_base::sys::pg::ReturnSetInfo,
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
) -> Result<(), SiftError> {
    unsafe {
        let (b, p) = crate::store::host::try_read_buf(rel, blk, 1, PG_BUF_SHARE)?;
        let res = crate::store::host::try_check_page(rel, b, ptype, generation);
        if res.is_ok() {
            sift_pg_base::guard::copy_opt(p, page_out, SIFT_BLCKSZ);
        }
        UnlockReleaseBuffer(b);
        res
    }
}
pub(crate) fn cut_lock_mode(rel: *mut sift_abi::HostRel) -> i64 {
    let ri = rel_info(rel);
    if ri.is_index && ri.indisready_false { STORE_EXCLUSIVE_LOCK } else { PG_ACCESS_EXCLUSIVE_LOCK }
}
pub(crate) fn f1s_online_fallback_possible(rel: *mut sift_abi::HostRel) -> bool {
    let ri = rel_info(rel);
    ri.is_index && cut_lock_mode(rel) == PG_ACCESS_EXCLUSIVE_LOCK && !ri.file_is_new && !unsafe { RecoveryInProgress() }
}
pub(crate) fn cut_say_truncated_rs(
    rel: *mut sift_abi::HostRel,
    what: *const c_char,
    elevel: i32,
    freed: u32,
    online: bool,
) {
    let nblks = try_rel_nblocks(rel).unwrap_or(0);
    let rname = rel_name_string(rel);
    let ws = unsafe { sift_pg_base::cstr::cstr_lossy(what) };
    let sz = fmt_bytes_str(u64::from(freed) * SIFT_BLCKSZ as u64);
    let msg = format!(
        "{ws} \"{rname}\": truncated {} to {nblks} pages (reclaimed {sz}{})",
        nblks.wrapping_add(freed),
        if online { ", online" } else { "" }
    );
    let _ = try_raise_ereport(i64::from(elevel), 0, &msg, None, None);
}
pub(crate) fn cut_say_relocated_rs(rel: *mut sift_abi::HostRel, elevel: i32, bytes: u64) {
    let rname = rel_name_string(rel);
    let sz = fmt_bytes_str(bytes);
    let msg = format!("index \"{rname}\": relocated {sz} from the end of the file into lower free extents");
    let _ = try_raise_ereport(i64::from(elevel), 0, &msg, None, None);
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
    let rname = rel_name_string(rel);
    let ws = unsafe { sift_pg_base::cstr::cstr_lossy(what) };
    let fmt_blk = |b: i64| fmt_bytes_str(b.max(0) as u64 * SIFT_BLCKSZ as u64);
    let (code, detail) = match why {
        SKIP_STANDBY => (
            SHRINK_BLOCKED_BY_STANDBY,
            format!("not truncating while a standby streams: {blocks} free blocks ({}) stay", fmt_blk(blocks)),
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
            format!("{blocks} free blocks ({}) stay, held by a snapshot that may still read them", fmt_blk(blocks)),
        ),
        _ => return SHRINK_BLOCKED_BY_LOCK,
    };
    let msg = format!("{ws} \"{rname}\": {detail}");
    let _ = try_raise_ereport(i64::from(elevel), 0, &msg, None, None);
    code
}
pub(crate) unsafe extern "C" fn stamp_shrink_cb(m: *mut c_void, arg: *mut c_void) -> bool {
    unsafe {
        let n = &*(arg.cast::<ShrinkNote>());
        let mp = m.cast::<crate::store::types::CSiftF1MetaPage>();
        let sb_p = &raw mut (*mp).shrink_blocked;
        let ls_p = &raw mut (*mp).last_shrink;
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
pub(crate) fn f1s_note_shrink_rs(rel: *mut sift_abi::HostRel, why: u16, shrunk: bool) -> Result<(), SiftError> {
    unsafe {
        if !rel_info(rel).is_index || RecoveryInProgress() {
            return Ok(());
        }
        let mut n = ShrinkNote { why, _pad: [0; 6], shrunk: if shrunk { GetCurrentTimestamp() } else { 0 } };
        if n.why == SIFT_SHRINK_OPEN {
            let fs = try_store_free_stats(rel)?;
            let nblks = try_rel_nblocks(rel)?;
            if sift_maint_space_worth(fs.blocks - fs.reusable, nblks) {
                n.why = SIFT_SHRINK_SNAPSHOT;
            }
        }
        try_meta_update(rel, stamp_shrink_cb, ptr::from_mut(&mut n).cast())
    }
}
pub(crate) fn cut_lock_try_rs(rel: *mut sift_abi::HostRel, mode: i64, nowait: bool) -> Result<(bool, i32), SiftError> {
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
            if pg_leaf!(StoreLock; n0: 2, p0: rel, i0: mode).try_run()?.b1 {
                return Ok((true, waited));
            }
            if waited >= wait_ms {
                if is_bgw {
                    sift_pacer_note_lock_yield(rel_info(rel).oid);
                }
                return Ok((false, waited));
            }
            try_check_interrupts()?;
            pg_leaf!(StoreLock; n0: 4, i0: i64::from(CUT_LOCK_NAP_MS)).try_call()?;
            waited += CUT_LOCK_NAP_MS;
        }
    }
}
pub(crate) unsafe fn f1s_lock_for_cut_rs(
    rel: *mut sift_abi::HostRel,
    nowait: bool,
) -> Result<(i32, i32, bool), SiftError> {
    unsafe {
        let m = cut_lock_mode(rel);
        if m == PG_ACCESS_EXCLUSIVE_LOCK
            && !rel_info(rel).file_is_new
            && sift_maint_standby_info(ptr::null_mut(), ptr::null_mut())
        {
            return Ok((STORE_NO_LOCK as i32, 0, true));
        }
        let (got, waited) = cut_lock_try_rs(rel, m, nowait)?;
        Ok((if got { m as i32 } else { STORE_NO_LOCK as i32 }, waited, false))
    }
}
pub(crate) unsafe fn f1s_cut_lock_rs(
    rel: *mut sift_abi::HostRel,
    mode: i32,
    nowait: bool,
) -> Result<(bool, i32), SiftError> {
    cut_lock_try_rs(rel, i64::from(mode), nowait)
}
/* ---- Space step callbacks (invoked by `run_step` via `sift_rs_f1_pg_cb`) ---- */
