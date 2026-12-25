//! Format 1 space, relocate, orphan sweep, verify, and inspect ops orchestration,
//! replacing `src/host_pg/core_f1_space_pg.c` and `src/host_pg/core_f1_space_ext_pg.c`.

pub(super) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{CStr, c_char, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;

    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::SiftSegKind;

    pub(crate) use crate::c_host::sift_host_free;
    pub(crate) use crate::f1_tbl_dml_ffi::f1_core_orch::sift_tbl_rel;
    pub(crate) use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::sift_pacer_note_lock_yield;
    pub(crate) use crate::flip7_core_root::format_ux::sift_fmt_bytes;
    pub(crate) use crate::r3_ajsp_ffi::maint_quar_entry_ffi::{
        promote_locked, sift_mops_of, sift_mops_rewrite_ex,
    };
    pub(crate) use crate::r3_core_ffi::errctx_extlock::{
        sift_errctx_pop, sift_errctx_push_diagnostic,
    };
    pub(crate) use crate::r3_core_ffi::memtrack::{sift_mem_budget_bytes, sift_mem_init_sub};
    pub(crate) use crate::r3_core_ffi::ops_inspect::sift_log_maint;
    pub(crate) use crate::r3_core_ffi::pg_rs_call;
    pub(crate) use crate::r3_core_ffi::verify::{
        sift_rs_r3_store_block_extents, sift_rs_r3_store_orphans,
        sift_rs_r3_store_segment_blocks_since,
    };
    pub(crate) use crate::r3_csys_ffi::sql_api::{
        sift_api_shrink_blocked_by, sift_inspect_set_busy,
    };
    pub(crate) use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_cseg_dir_units;
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_eng::tbl_seg_load_rs;
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_lane_ops::{lane_hdr_ptr, lane_head_ptr};
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_store_ops::{
        CSiftDirChange, CSiftDirSnapshot, dir_read_rs, dir_update_rs, meta_update_rs,
        sift_dir_free, store_free_stats_rs,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_tomb_ops::sift_tomb_entries;
    pub(crate) use crate::r3_f1_ct_ffi::core_inspect::{
        CF1DirSummary, sift_rs_f1_inspect_dir_summary, sift_rs_f1_inspect_progress_total,
        sift_rs_f1_inspect_status_bytes,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_relocate::{
        sift_rs_f1_store_relocate, sift_rs_f1_store_shift, sift_store_relocated_block,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_shrink_layout::sift_rs_f1_store_shrink;
    pub(crate) use crate::r3_f1_ct_ffi::core_space::CFreeStats;
    pub(crate) use crate::r3_f1_ct_ffi::core_space_ops::sift_maint_space_worth;
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_write::CPairJournalPageSummaryV1;
    pub(crate) use crate::r3_f1_ct_ffi::f1_host::{
        GetCurrentTimestamp, MemoryContextDelete, PG_ACCESS_EXCLUSIVE_LOCK, PG_BUF_SHARE,
        PG_ELEVEL_ERROR, PG_EXCLUSIVE_LOCK, PG_NO_LOCK, PG_ROW_EXCLUSIVE_LOCK,
        PG_SHARE_UPDATE_EXCLUSIVE_LOCK, RecoveryInProgress, SIFT_ACTIVE_LOCK_BLKNO,
        SIFT_LOAD_LOCK_BLKNO, SIFT_PT_SEGHEADER, SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER,
        SIFT_WBUFPAGE_PJDIR, SiftF1PgArgs, UnlockPage, UnlockRelationOid, UnlockReleaseBuffer,
        UnregisterSnapshot, bms_free, check_interrupts, check_page_rs, cond_lock_page,
        current_mcxt, lock_page, page_set_used, pg_op, pg_query, raise_ereport, read_buf_op,
        rel_info, rel_name_string, rel_nblocks, sift_cseg_close, sift_cseg_live_rows,
        sift_cseg_preagg_bytes, sift_cseg_ver_range, sift_maint_standby_info, sift_maint_unlock,
        sift_maintenance_busy, sift_tbl_seg_unfrozen, switch_mcxt, unlock_page, visit_phase,
    };
    pub(crate) use crate::r3_f1_ct_ffi::{
        CSiftExtent, CSiftSegEntry, SIFT_BLCKSZ, SIFT_LANES, SIFT_PAGE_DATA_OFFSET,
    };
}
#[allow(unused_imports)]
use self::prelude::*;
#[allow(unused_imports)]
pub(super) use super::core_f1_inspect_maint::{
    insp_fill_f1_rs, insp_long_words_rs, insp_maint_dir_rs, insp_maint_tbl_rs, insp_prog_rs,
    insp_q_mark_rs, stamp_q_cb,
};
#[allow(unused_imports)]
pub(crate) use super::core_f1_inspect_maint::{
    sift_cut_say_relocated, sift_cut_say_skipped, sift_cut_say_truncated,
};
#[allow(unused_imports)]
pub(crate) use super::core_f1_space_steps::{
    f1s_run_chain_step_rs, f1s_run_move_step_rs, f1s_run_shift_step_rs, f1s_run_shrink_step_rs,
    f1s_test_space_error_rs, space_step_cb_dispatch,
};
#[allow(unused_imports)]
pub(super) use super::core_f1_space_steps::{
    run_step_pg_op, space_chain_rs, space_move_rs, space_shift_rs, space_shrink_rs,
    wt_publish_switch,
};

#[allow(unused_imports)]
pub(crate) use super::core_f1_inspect_ops::{
    f1i_verify_run_rs, f1s_orphan_sweep_rs, insp_cb_dispatch,
};
#[allow(unused_imports)]
pub(super) use super::core_f1_inspect_ops::{
    insp_parts_col_rs, insp_parts_tbl_rs, insp_seg_f1_rs, insp_space_dir_rs, insp_space_tbl_rs,
    part_begin, part_emit, part_set, status_put,
};

pub(super) const CUT_LOCK_WAIT_MS: i32 = 250;
pub(super) const CUT_LOCK_NAP_MS: i32 = 5;
pub(super) const SIFT_UX_QUANTITY: usize = 40;
pub(super) const SIFT_SHRINK_OPEN: u16 = 0;
pub(super) const SIFT_SHRINK_STANDBY: u16 = 1;
pub(super) const SIFT_SHRINK_LOCK: u16 = 2;
pub(super) const SIFT_SHRINK_SNAPSHOT: u16 = 3;
pub(super) const SKIP_STANDBY: i32 = 0;
pub(super) const SKIP_LOCK: i32 = 1;
pub(super) const SKIP_SNAPSHOT: i32 = 2;
pub(super) const SKIP_FALLBACK: i32 = 3;
pub(super) const SIFT_API_BM25: u32 = 0;
pub(super) const SIFT_API_COL: u32 = 1;
pub(super) const SIFT_API_TABLE: u32 = 2;
pub(super) const SIFT_JOB_PROMOTE: u32 = 1;
pub(super) const SIFT_JOB_MERGE: u32 = 2;
pub(super) const SIFT_JOB_REWRITE: u32 = 3;
pub(super) const SIFT_META_QUARANTINED: u32 = 0x0004_0000;
pub(super) const SIFT_META_LONG_WORDS: u32 = 0x0000_0100;
pub(super) const SIFT_TBL_SEG_WBUF: u16 = 0x0100;
pub(super) const SIFT_TBL_SEG_TOMB: u16 = 0x0200;
pub(super) const SIFT_CHAIN_BELOW_FALLBACK: u32 = 1;
pub(super) const SIFT_CHAIN_BELOW_DEFER: u32 = 2;
pub(super) const SIFT_CHECK_WHOLE: u64 = u64::MAX;
pub(super) const SIFT_BUDGET_MAINT_MEM: u32 = 2;

/* PartRow column indices (`src/core/sql/inspect_ops.h`) */
pub(super) const PC_PART_GEN: usize = 1;
pub(super) const PC_LEVEL: usize = 2;
pub(super) const PC_KIND: usize = 3;
pub(super) const PC_ROWS: usize = 4;
pub(super) const PC_DEAD_ROWS: usize = 5;
pub(super) const PC_BYTES: usize = 6;
pub(super) const PC_GRANULES: usize = 7;
pub(super) const PC_EXTENTS: usize = 8;
pub(super) const PC_HAS_DV: usize = 9;
pub(super) const PC_UNFROZEN: usize = 10;
pub(super) const PC_MIN_XID: usize = 11;
pub(super) const PC_MAX_XID: usize = 12;
pub(super) const PC_PREAGG_BYTES: usize = 13;
pub(super) const PC_NCOLS: usize = 14;

/* StatusRow column indices */
pub(super) const ST_UTIL_PCT: usize = 17;
pub(super) const ST_DATA_BYTES: usize = 18;
pub(super) const ST_META_BYTES: usize = 19;
pub(super) const ST_L0_SLABS: usize = 26;
pub(super) const ST_L0_PARTS: usize = 27;
pub(super) const ST_L1_PARTS: usize = 28;
pub(super) const ST_GRANULES: usize = 32;
pub(super) const ST_MAINT_DUE: usize = 36;
pub(super) const ST_MAINT_FAILURES: usize = 37;
pub(super) const ST_LAST_MAINT_AT: usize = 38;
pub(super) const ST_NCOLS: usize = 47;

unsafe extern "C" {
    static LockTimeout: c_int;
    pub(super) fn sift_maint_switch_segments(
        m: *mut c_void,
        d: *mut c_void,
        x: *mut c_void,
        a: *mut c_void,
    );
}

#[repr(C)]
pub(super) struct ShrinkNote {
    pub(super) why: u16,
    pub(super) _pad: [u8; 6],
    pub(super) shrunk: i64,
}

/// C-ABI `SpaceMove` (`src/core/maint/int.h`).
#[repr(C)]
pub(crate) struct CSpaceMove {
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
pub(super) struct CSpaceShift {
    pub(super) entry: *const CSiftSegEntry,
    pub(super) budget: u64,
    pub(super) release: *mut CSiftExtent,
    pub(super) nrelease: c_int,
    pub(super) written: u64,
}

#[repr(C)]
pub(super) struct SpaceShrinkArg {
    pub(super) entry: *const CSiftSegEntry,
    pub(super) keep: u32,
    pub(super) budget: u64,
    pub(super) release: *mut CSiftExtent,
    pub(super) nrelease: c_int,
    pub(super) written: u64,
}

#[repr(C)]
pub(super) struct SpaceChainArg {
    pub(super) keep: u32,
    pub(super) deferred: bool,
}

#[repr(C)]
pub(super) struct SiftMaintSwitch {
    pub(super) part_first: c_int,
    pub(super) part_n: c_int,
    pub(super) part_lo: *const c_void,
    pub(super) old: *const u64,
    pub(super) nold: c_int,
    pub(super) _pad: u32,
    pub(super) neu: *const CSiftSegEntry,
    pub(super) more: *const CSiftSegEntry,
    pub(super) nmore: c_int,
    pub(super) inserted: u32,
}

impl SiftMaintSwitch {
    pub(super) fn one(old: *const u64, neu: *const CSiftSegEntry) -> Self {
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
pub(super) struct CSiftApiRel {
    pub(super) rel: *mut c_void,
    pub(super) am: u32,
    pub(super) peek_status: u32,
    pub(super) peek_major: u16,
    pub(super) peek_minor: u16,
    pub(super) peek_flags: u32,
    pub(super) peek_magic: u32,
    pub(super) peek_used: u32,
    pub(super) inspect: *const c_void,
}

#[repr(C)]
pub(super) struct CSiftApiSpace {
    pub(super) relation_blocks: i64,
    pub(super) high_water: i64,
    pub(super) used_blocks: i64,
    pub(super) free_blocks: i64,
    pub(super) reusable_blocks: i64,
    pub(super) tail_blocks: i64,
    pub(super) pending_blocks: i64,
    pub(super) struct_pending_blocks: i64,
    pub(super) free_extents: i64,
    pub(super) largest_free_extent: i64,
    pub(super) has_largest: bool,
    pub(super) _p0: [u8; 3],
    pub(super) parts: i32,
    pub(super) rows: i64,
    pub(super) dead_rows: i64,
    pub(super) bytes: i64,
    pub(super) has_buffered: bool,
    pub(super) _p1: [u8; 7],
    pub(super) buffered_rows: i64,
    pub(super) busy_known: bool,
    pub(super) busy: bool,
    pub(super) _p2: [u8; 6],
    pub(super) last_shrink: i64,
    pub(super) shrink_blocked_by: *const c_char,
    pub(super) has_vblocks: bool,
    pub(super) _p3: [u8; 7],
    pub(super) vblocks_left: i64,
    pub(super) has_dir_summary: bool,
    pub(super) _p4: [u8; 3],
    pub(super) l0_open: i32,
    pub(super) l0_sealed: i32,
    pub(super) l1_parts: i32,
    pub(super) granules: i64,
    pub(super) maint_failures: u32,
    pub(super) _p5: u32,
    pub(super) last_maint_at: i64,
}
pub(super) const _: () = assert!(size_of::<CSiftApiSpace>() == 208);

#[repr(C)]
#[derive(Default)]
pub(super) struct CSiftIndexStats {
    pub(super) _pad0: u64,
    pub(super) buffered_rows: i64,
    pub(super) rows: i64,
    pub(super) dead_rows: i64,
}
pub(super) const _: () = assert!(size_of::<CSiftIndexStats>() == 32);

#[repr(C)]
pub(super) struct CMaintainResult {
    pub(super) busy: bool,
    pub(super) _p0: [u8; 7],
    pub(super) dead_rows: i64,
    pub(super) promoted: i32,
    pub(super) merged: i32,
    pub(super) blocks_before: i64,
    pub(super) blocks_after: i64,
    pub(super) step: u32,
    pub(super) shrink_blocked: u16,
    pub(super) _p1: u16,
}
pub(super) const _: () = assert!(size_of::<CMaintainResult>() == 48);

#[repr(C)]
#[derive(Default)]
pub(super) struct CSiftTblMaintain {
    pub(super) busy: bool,
    pub(super) _p0: [u8; 7],
    pub(super) dead_rows: i64,
    pub(super) promoted: i32,
    pub(super) merged: i32,
    pub(super) blocks_before: u32,
    pub(super) blocks_after: u32,
}
pub(super) const _: () = assert!(size_of::<CSiftTblMaintain>() == 32);

#[repr(C)]
pub(super) struct CPartRow {
    pub(super) rsi: *mut c_void,
    pub(super) v: [u64; PC_NCOLS],
    pub(super) nulls: [bool; PC_NCOLS],
}

#[repr(C)]
pub(super) struct CStatusRow {
    pub(super) v: [u64; ST_NCOLS],
    pub(super) nulls: [bool; ST_NCOLS],
}

#[repr(C)]
pub(super) struct CSiftF1VerifyOps {
    pub(super) tracker_name: *const c_char,
    pub(super) cxt_name: *const c_char,
    pub(super) step_store: *const c_void,
    pub(super) after_store: *const c_void,
    pub(super) step_segment: *const c_void,
    pub(super) step_totals: *const c_void,
    pub(super) step_extra: *const c_void,
    pub(super) step_heap: *const c_void,
    pub(super) cleanup: *const c_void,
    pub(super) seg_test_gate: c_int,
    pub(super) _pad: u32,
}
pub(super) const _: () = assert!(size_of::<CSiftF1VerifyOps>() == 80);

#[inline]
pub(super) fn fmt_bytes_str(bytes: u64) -> String {
    let mut buf = [0u8; SIFT_UX_QUANTITY];
    // SAFETY: calls Rust `sift_fmt_bytes` directly.
    unsafe { sift_fmt_bytes(buf.as_mut_ptr().cast(), buf.len(), bytes) };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

pub(crate) unsafe fn f1s_read_checked_page_rs(
    rel: *mut c_void,
    blk: u32,
    ptype: u16,
    generation: u64,
    page_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (b, p) = match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(rel, blk, 1, PG_BUF_SHARE, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let st = check_page_rs(rel, b, u32::from(ptype), generation, err);
    if st.is_ok() {
        unsafe { ptr::copy_nonoverlapping(p, page_out, SIFT_BLCKSZ) };
    }
    unsafe { UnlockReleaseBuffer(b) };
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1s_remap_page_rs(
    raw_page: *mut u8,
    ptype: u16,
    generation: u64,
    data_ext: *const CSiftExtent,
    ndata: i32,
    map: *const c_void,
    reloc_cb: *const c_void,
    call_cb: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        // SiftPageGetOpaque(page)->gen = gen (at offset 8176 + 8)
        ptr::write_unaligned(raw_page.add(SIFT_BLCKSZ - 8).cast::<u64>(), generation);
        if u32::from(ptype) == SIFT_PT_SEGHEADER {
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
        } else if u32::from(ptype) == SIFT_PT_WBUFHEADER {
            let h = &mut *lane_hdr_ptr(raw_page);
            h.generation = generation;
            for k in 0..SIFT_LANES {
                h.lanes[k].head = sift_store_relocated_block(h.lanes[k].head, map.cast());
                h.lanes[k].tail = sift_store_relocated_block(h.lanes[k].tail, map.cast());
            }
        } else if u32::from(ptype) == SIFT_PT_WBUFDATA {
            let hd = &mut *lane_head_ptr(raw_page);
            hd.next = sift_store_relocated_block(hd.next, map.cast());
            if (hd.flags & SIFT_WBUFPAGE_PJDIR) != 0 {
                let mut qa = SiftF1PgArgs::default();
                qa.n[0] = 21;
                qa.p[0] = raw_page.cast();
                pg_query(7, &mut qa);
                let v2 = qa.b[0];
                let mut ga = SiftF1PgArgs::default();
                ga.n[0] = 23;
                ga.b[0] = v2;
                pg_query(7, &mut ga);
                let init_b = ga.n[1] as usize;
                let ents = raw_page
                    .add(SIFT_PAGE_DATA_OFFSET + init_b)
                    .cast::<CPairJournalPageSummaryV1>();
                visit_phase(8);
                for k in 0..hd.nrecs as usize {
                    let e = &mut *ents.add(k);
                    e.block = sift_store_relocated_block(e.block, map.cast());
                    e.next = sift_store_relocated_block(e.next, map.cast());
                }
                let mut sa = SiftF1PgArgs::default();
                sa.n[0] = 22;
                sa.p[0] = raw_page.cast();
                pg_query(7, &mut sa);
            }
        }
        if call_cb && !reloc_cb.is_null() {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 9;
            a.p[0] = reloc_cb.cast_mut();
            a.p[1] = raw_page.cast();
            a.p[2] = map.cast_mut();
            return pg_op(12, &mut a, err);
        }
    }
    SiftStatus::Ok
}

pub(super) fn cut_lock_mode(rel: *mut c_void) -> i64 {
    let ri = rel_info(rel);
    if ri.is_index && ri.indisready_false {
        PG_EXCLUSIVE_LOCK
    } else {
        PG_ACCESS_EXCLUSIVE_LOCK
    }
}

pub(crate) fn f1s_online_fallback_possible(rel: *mut c_void) -> bool {
    let ri = rel_info(rel);
    ri.is_index
        && cut_lock_mode(rel) == PG_ACCESS_EXCLUSIVE_LOCK
        && !ri.file_is_new
        && !unsafe { RecoveryInProgress() }
}

pub(crate) fn cut_say_truncated_rs(
    rel: *mut c_void,
    what: *const c_char,
    elevel: i32,
    freed: u32,
    online: bool,
) {
    let mut eb = SiftErrBuf::zeroed();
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

pub(crate) fn cut_say_relocated_rs(rel: *mut c_void, elevel: i32, bytes: u64) {
    let mut eb = SiftErrBuf::zeroed();
    let rname = rel_name_string(rel);
    let sz = fmt_bytes_str(bytes);
    let msg = format!(
        "index \"{rname}\": relocated {sz} from the end of the file into lower free extents"
    );
    let _ = raise_ereport(i64::from(elevel), 0, &msg, None, None, &mut eb);
}

pub(crate) fn cut_say_skipped_rs(
    rel: *mut c_void,
    what: *const c_char,
    elevel: i32,
    why: i32,
    blocks: i64,
    waited: i32,
    more: i64,
) -> u16 {
    let mut eb = SiftErrBuf::zeroed();
    let rname = rel_name_string(rel);
    let ws = unsafe { CStr::from_ptr(what) }.to_string_lossy();
    let fmt_blk = |b: i64| fmt_bytes_str(b.max(0) as u64 * SIFT_BLCKSZ as u64);
    let (code, detail) = match why {
        SKIP_STANDBY => (
            SIFT_SHRINK_STANDBY,
            format!(
                "not truncating while a standby streams: {blocks} free blocks ({}) stay",
                fmt_blk(blocks)
            ),
        ),
        SKIP_LOCK => (
            SIFT_SHRINK_LOCK,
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
        _ => return SIFT_SHRINK_LOCK,
    };
    let msg = format!("{ws} \"{rname}\": {detail}");
    let _ = raise_ereport(i64::from(elevel), 0, &msg, None, None, &mut eb);
    code
}

pub(super) unsafe extern "C" fn stamp_shrink_cb(m: *mut c_void, arg: *mut c_void) -> bool {
    unsafe {
        let n = &*(arg.cast::<ShrinkNote>());
        let sb_p = m.cast::<u8>().add(698).cast::<u16>();
        let ls_p = m.cast::<u8>().add(680).cast::<i64>();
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
    rel: *mut c_void,
    why: u16,
    shrunk: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !rel_info(rel).is_index || unsafe { RecoveryInProgress() } {
        return SiftStatus::Ok;
    }
    let mut n = ShrinkNote {
        why,
        _pad: [0; 6],
        shrunk: if shrunk {
            unsafe { GetCurrentTimestamp() }
        } else {
            0
        },
    };
    if n.why == SIFT_SHRINK_OPEN {
        let mut fs = CFreeStats::default();
        crate::r3_core_ffi::st_try!(store_free_stats_rs(rel, &mut fs, err));
        let mut nblks = 0u32;
        crate::r3_core_ffi::st_try!(rel_nblocks(rel, &mut nblks, err));
        if sift_maint_space_worth(fs.blocks - fs.reusable, nblks) {
            n.why = SIFT_SHRINK_SNAPSHOT;
        }
    }
    meta_update_rs(rel, stamp_shrink_cb, ptr::from_mut(&mut n).cast(), err)
}

pub(super) fn cut_lock_try_rs(
    rel: *mut c_void,
    mode: i64,
    nowait: bool,
    got_out: &mut bool,
    waited_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut qa = SiftF1PgArgs::default();
    pg_query(3, &mut qa);
    let is_bgw = qa.b[2];
    let lt = unsafe { LockTimeout };
    let wait_ms = if is_bgw || nowait {
        0
    } else if lt > 0 {
        lt.min(CUT_LOCK_WAIT_MS)
    } else {
        CUT_LOCK_WAIT_MS
    };
    let mut waited = 0i32;
    loop {
        let mut la = SiftF1PgArgs::default();
        la.n[0] = 2;
        la.p[0] = rel;
        la.i[0] = mode;
        crate::r3_core_ffi::st_try!(pg_op(5, &mut la, err));
        if la.b[1] {
            *got_out = true;
            return SiftStatus::Ok;
        }
        if waited >= wait_ms {
            if is_bgw {
                unsafe { sift_pacer_note_lock_yield(rel_info(rel).oid) };
            }
            *waited_out = waited;
            *got_out = false;
            return SiftStatus::Ok;
        }
        crate::r3_core_ffi::st_try!(check_interrupts(err));
        let mut wa = SiftF1PgArgs::default();
        wa.n[0] = 4;
        wa.i[0] = i64::from(CUT_LOCK_NAP_MS);
        crate::r3_core_ffi::st_try!(pg_op(5, &mut wa, err));
        waited += CUT_LOCK_NAP_MS;
    }
}

pub(crate) unsafe fn f1s_lock_for_cut_rs(
    rel: *mut c_void,
    nowait: bool,
    mode_out: *mut i32,
    waited_out: *mut i32,
    standby_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let m = cut_lock_mode(rel);
    unsafe {
        *standby_out = false;
        *mode_out = PG_NO_LOCK as i32;
        *waited_out = 0;
    }
    if m == PG_ACCESS_EXCLUSIVE_LOCK
        && !rel_info(rel).file_is_new
        && unsafe { sift_maint_standby_info(ptr::null_mut(), ptr::null_mut()) }
    {
        unsafe { *standby_out = true };
        return SiftStatus::Ok;
    }
    let mut got = false;
    let mut waited = 0i32;
    let st = cut_lock_try_rs(rel, m, nowait, &mut got, &mut waited, err);
    if st.is_ok() {
        unsafe {
            *waited_out = waited;
            if got {
                *mode_out = m as i32;
            }
        }
    }
    st
}

pub(crate) unsafe fn f1s_cut_lock_rs(
    rel: *mut c_void,
    mode: i32,
    nowait: bool,
    got_out: *mut bool,
    waited_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut got = false;
    let mut waited = 0i32;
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
