//! Direct Rust replacement for `src/host_pg/table_f2_cd_pg.c` (col_delta compact
//! helpers, fold_apply, view_tail, safe_cddir, dir page helpers, disk writer).

#[path = "cd_disk_cb.rs"]
mod cb;
#[path = "cd_disk_writer.rs"]
mod writer;
pub(crate) use cb::*;
pub(crate) use writer::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::{
    CSiftColDeltaMove, CSiftColDeltaRun, sift_col_delta_decode_move, sift_col_delta_run_feed,
    sift_col_delta_run_init,
};
use crate::f2_fsm_manifest_ffi::f2_rt_io_meta::sift_standby_recycled;
use crate::f2_fsm_manifest_ffi::fsm_rt_core::sift_fsm_alloc;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_alloc_meta_page;
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::sift_fsm_meta_has_spare;
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{
    sift_manifest_read_col_delta, sift_part_tail_commit_heads,
};
use crate::f2_fsm_manifest_ffi::mf_rt_read::StructReadGuard;
use crate::f2_fsm_manifest_ffi::mf_rt_tail::{
    part_tail_read_inner, sift_part_tail_page_check, sift_part_tail_read_chain,
    sift_part_tail_read_current,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    sift_f2_pg_blk_read_try, sift_f2_pg_buf_unlock_release, sift_f2_pg_page_expect_try,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::compact_sink_ffi::sift_manifest_new_gen;
use crate::f2d_storage_ffi::f2_cache_ffi::CSiftPlanSnapshot;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk,
};
use crate::ffi_guard;
use crate::flip4_table_f2::cd_bridge::{
    sift_rs_cd_page_append_room, sift_rs_disk_new_page_data_alloc,
};
use crate::flip4_table_f2::cd_dir_cov::sift_rs_cddir_cov_can_widen_last;
use crate::flip4_table_f2::cd_disk_ffi::{
    CDiskOpArg, sift_rs_cddir_promote_fits_v2, sift_rs_disk_dir_add,
};
use crate::flip4_table_f2::cd_exec_ffi::{
    sift_rs_cdc_decode_col_attnums, sift_rs_cdc_page_recs_extract,
};
use crate::flip4_table_f2::cd_fold_store::{
    sift_rs_fold_store_free as fold_store_free, sift_rs_fold_store_new as fold_store_new,
    sift_rs_fold_store_want_add,
};
use crate::flip4_table_f2::cd_watch::CSiftColDeltaWatchRead;
use crate::guard::host_try;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_core_ffi::part_lock::sift_part_lock_mode_held;
use crate::r3_core_ffi::xid_cache::{CXidHorizonCache, sift_xid_horizon_status};
use crate::r3_f2_fm_ffi::col_delta_core::chain::{
    sift_col_delta_batch_free, sift_col_delta_chain_free, sift_col_delta_page_append,
    sift_col_delta_page_init,
};
use crate::r3_f2_fm_ffi::fm_entry_ffi::{
    sift_col_delta_batch_add, sift_col_delta_batch_split, sift_col_delta_chain_read_pruned,
};
use crate::r3_f2_fm_ffi::fsm_release_guard::sift_fsm_release_quiet;
use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_read_next_fxid;
use crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf;
use crate::r3_f2_pc_ffi::sift_pg_raise_status;
use crate::r3_tbl2_ffi::cd_api::{
    sift_cddir_chain_entries, sift_cddir_cov_format_page_gen, sift_cddir_cov_page_append,
    sift_cddir_cov_page_init, sift_cddir_cov_promote_entries, sift_cddir_read_entries,
    sift_cddir_read_entries_cov, sift_cddir_xlog_append, sift_col_delta_xlog_append,
};
use crate::r3_tbl2_ffi::cd_api_ext::sift_col_delta_watch_read;
use crate::r3_tbl2_ffi::cd_api_io::{CSiftColDeltaDiskReader, sift_col_delta_load_chain};
use crate::r3_tbl2_ffi::cd_compact::{
    CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaCompactPlan, CSiftColDeltaEntryHdr,
    CSiftColDeltaPageSource,
};
use crate::r3_tbl2_ffi::cd_dir_cov::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    sift_cddir_cov_extract_page, sift_cddir_page_append_batch, sift_cddir_page_check,
    sift_cddir_page_init,
};
use crate::r3_tbl2_ffi::cd_mapcache::CSiftColDeltaWatch;
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::pg_leaf::cd_exec::sift_col_delta_disk_reader;
use crate::r3_tbl2_ffi::pg_leaf::{CSiftF2PgIo, cd_op, sift_f2_pg_rel_info};
use crate::r3_tbl2_ffi::{
    INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PARTENTRY_HAS_COL_DELTA,
};

const SIFT_PAGE_HDR_SIZE: usize = 24;
const SIFT_COL_DELTA_PAGE_ROOM: u32 = 8088;
const SIFT_BUDGET_MAINT_MEM: c_int = 2;
const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;
const SIFT_PT_COL_DELTA: u16 = 42;
const SIFT_PT_COL_DELTA_DIR: u16 = 47;
const SIFT_CDPG_CHAIN_MASK: u16 = 32;
const SIFT_CDDIR_CHAIN_MASK: u16 = 1 << 0;
const SIFT_CDDIR_FLAT_PAGES: usize = 4;
const SIFT_CDCOL_IS_NULL: u8 = 1;
const SIFT_CDCOL_HAS_TAG: u8 = 8;
const SIFT_CDCOL_KIND_MASK: u8 = 6;
const SIFT_PART_CHANGE: c_int = 20986;
const SHARE_LOCK: c_int = 5;
const EXCLUSIVE_LOCK: c_int = 7;
const BUFFER_LOCK_SHARE: c_int = 1;
const BUFFER_LOCK_EXCLUSIVE: c_int = 2;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftColDeltaPatch {
    pub row_ordinal: u16,
    pub attnum: i16,
    pub flags: u8,
    pub tag: u8,
    pub vlen: u16,
    pub val_raw: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftColDeltaWriter {
    pub ctx: *mut c_void,
    pub append_head: unsafe extern "C" fn(
        *mut c_void,
        u32,
        u32,
        *mut CSiftColDeltaBatch,
        CFullTransactionId,
    ) -> bool,
    pub dir_data_head: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    pub dir_promote: unsafe extern "C" fn(*mut c_void, u32, c_int) -> u32,
    pub dir_add:
        unsafe extern "C" fn(*mut c_void, u32, *const u32, *const CSiftColDeltaBatch, c_int) -> u32,
    pub reserve_gens: unsafe extern "C" fn(*mut c_void, u32) -> u64,
    pub new_page:
        unsafe extern "C" fn(*mut c_void, *const CSiftColDeltaBatch, u32, u16, u64) -> u32,
    pub commit_anchor: unsafe extern "C" fn(*mut c_void, *const CSiftColDeltaAnchor),
}

#[repr(C)]
pub struct DiskChainRs {
    pub rel: *mut c_void,
    pub entry: *const CSiftPartitionEntry,
    pub capture: *mut CSiftColDeltaAnchor,
    pub tail_blk: u32,
    pub tail_committed: bool,
    pub chain_mask: u32,
    pub gen_next: u64,
    pub gen_left: u32,
    pub new_pages: [u8; 96],
    pub alloc_blks: Vec<u32>,
    pub replace_blks: Vec<u32>,
    pub committed: bool,
}

impl DiskChainRs {
    pub fn new(
        rel: *mut c_void,
        entry: *const CSiftPartitionEntry,
        capture: *mut CSiftColDeltaAnchor,
    ) -> Self {
        Self {
            rel,
            entry,
            capture,
            tail_blk: INVALID_BLOCK_NUMBER,
            tail_committed: false,
            chain_mask: 0,
            gen_next: 0,
            gen_left: 0,
            new_pages: [0u8; 96],
            alloc_blks: Vec::new(),
            replace_blks: Vec::new(),
            committed: false,
        }
    }
}

#[inline]
pub(crate) fn cd_chain_mask(attnum_bloom: u64) -> u32 {
    let folded = (attnum_bloom as u32) | ((attnum_bloom >> 32) as u32);
    if folded == 0 && attnum_bloom != 0 {
        1
    } else {
        folded
    }
}

#[inline]
pub(crate) const fn cd_anchor_none() -> CSiftColDeltaAnchor {
    CSiftColDeltaAnchor {
        magic: 0x4344_4C41,
        version: 1,
        npages: 0,
        delta_head_blkno: INVALID_BLOCK_NUMBER,
        flags: 0,
        pad: 0,
        min_xid: 0,
        max_xid: 0,
    }
}

#[inline]
pub(crate) const fn cd_anchor_has_chain(a: &CSiftColDeltaAnchor) -> bool {
    a.delta_head_blkno != INVALID_BLOCK_NUMBER
}

#[inline]
pub(crate) const fn cd_anchor_sane(a: &CSiftColDeltaAnchor) -> bool {
    a.magic == 0x4344_4C41
        && a.version == 1
        && a.pad == 0
        && (a.flags & !0x1F) == 0
        && if cd_anchor_has_chain(a) {
            a.npages >= 1
        } else {
            a.npages == 0
        }
}

#[inline]
pub(crate) fn cd_anchor_stamp(a: &CSiftColDeltaAnchor) -> u64 {
    let mut io = CSiftF2PgIo {
        a: 7,
        cp0: ptr::from_ref(a).cast(),
        b: size_of::<CSiftColDeltaAnchor>() as u32,
        ..Default::default()
    };
    let _ = cd_op(8, &mut io);
    io.u0
}

#[inline]
pub(crate) fn cd_corrupt_err(rel: *mut c_void, msg: &str) -> SiftError {
    let c = std::ffi::CString::new(msg).unwrap_or_default();
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 6,
            b: 0,
            p0: rel,
            cp0: c.as_ptr().cast(),
            ..Default::default()
        },
    );
    SiftError::invariant(msg)
}

#[inline]
pub(crate) fn cd_corrupt_raise(rel: *mut c_void, msg: &str) -> ! {
    let c = std::ffi::CString::new(msg).unwrap_or_default();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_cd_op_try(
            2,
            &mut CSiftF2PgIo {
                a: 6,
                b: 0,
                p0: rel,
                cp0: c.as_ptr().cast(),
                ..Default::default()
            },
            &mut eb,
        )
    };
    unsafe { sift_pg_raise_status(rel, st, &eb) }
}

/* ---- Compact helpers (`cd_compact.rs`) ---- */

pub(crate) const fn cdc_page_room() -> u32 {
    SIFT_COL_DELTA_PAGE_ROOM
}

pub(crate) fn cdc_seen_cap() -> u32 {
    let slice = unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4) } / 4;
    let cap = slice / (24 + 64);
    cap.clamp(1024, (MAX_ALLOC_SIZE / 32) / 2) as u32
}

pub(crate) unsafe fn cdc_want_add(plan: *mut CSiftColDeltaCompactPlan, tid: u64) {
    let p = unsafe { &mut *plan };
    if p.want.is_null() {
        let _ = cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 4,
                b: 25,
                ..Default::default()
            },
        );
        p.want = fold_store_new().cast();
    }
    let mut added = false;
    let mut eb = SiftErrBuf::zeroed();
    if unsafe { sift_rs_fold_store_want_add(p.want.cast(), tid, &mut added, &mut eb) }
        == SiftStatus::Ok
        && added
    {
        p.nwant += 1;
    }
}

pub(crate) unsafe fn cdc_fate_free(plan: *mut CSiftColDeltaCompactPlan) {
    let w = unsafe { (*plan).want };
    if !w.is_null() {
        let (mut searches, mut splits) = (0u64, 0u64);
        unsafe {
            crate::flip4_table_f2::cd_fold_store::sift_rs_fold_store_visits(
                w.cast(),
                &mut searches,
                &mut splits,
            )
        };
        if searches > 0 {
            let _ = cd_op(
                2,
                &mut CSiftF2PgIo {
                    a: 4,
                    b: 27,
                    ..Default::default()
                },
            );
        }
        if splits > 0 {
            let _ = cd_op(
                2,
                &mut CSiftF2PgIo {
                    a: 4,
                    b: 28,
                    ..Default::default()
                },
            );
        }
        let _ = cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 4,
                b: 26,
                ..Default::default()
            },
        );
    }
    unsafe { fold_store_free(w.cast()) };
}

pub(crate) unsafe fn cdc_page_recs_begin_try(
    src: *const CSiftColDeltaPageSource,
    idx: c_int,
    recs_out: *mut *mut u8,
    offs_out: *mut *mut u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &*src };
    let mut io = CSiftF2PgIo {
        a: 5,
        p1: s.page as *mut c_void,
        p2: s.ctx,
        i0: i64::from(idx),
        ..Default::default()
    };
    let st = unsafe { crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_cd_op_try(3, &mut io, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        sift_rs_cdc_page_recs_extract(
            io.cp1.cast(),
            idx,
            s.skip,
            io.b,
            recs_out,
            offs_out,
            n_out,
            err,
        )
    }
}

pub(crate) unsafe fn cdc_decode_col_attnums(
    rec: *const u8,
    rec_bytes: u16,
    ncols: u8,
    out: *mut i16,
) {
    if !unsafe { sift_rs_cdc_decode_col_attnums(rec, rec_bytes, ncols, out) } {
        unsafe {
            crate::r3_tbl2_ffi::pg_leaf::cd_fold::cd_invariant_fail(
                c"a column delta page was read before it was checked".as_ptr(),
            );
        }
    }
}

pub(crate) unsafe fn cdc_decode_move_tid(buf: *const u8, h: *const CSiftColDeltaEntryHdr) -> u64 {
    let mut mv: CSiftColDeltaMove = unsafe { zeroed() };
    if unsafe { sift_col_delta_decode_move(ptr::null(), buf, h.cast(), &mut mv) } {
        mv.new_tid
    } else {
        0
    }
}

pub(crate) unsafe fn cdc_run_new() -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    let r = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<CSiftColDeltaRun>(),
            8,
            true,
            &mut eb,
        )
    };
    if !r.is_null() {
        unsafe { sift_col_delta_run_init(r.cast()) };
    }
    r.cast()
}

pub(crate) unsafe fn cdc_run_free(r: *mut c_void) {
    if !r.is_null() {
        unsafe { sift_host_free(r.cast()) };
    }
}

pub(crate) unsafe fn cdc_run_feed(r: *mut c_void, rec: *const u8, out: *mut u8) -> u32 {
    unsafe { sift_col_delta_run_feed(r.cast(), rec, out) }
}

pub(crate) unsafe fn cdc_batch_add_try(
    b: *mut CSiftColDeltaBatch,
    next: u64,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { sift_col_delta_batch_add(b.cast(), next, rec) };
        Ok(())
    })
}

pub(crate) unsafe fn cdc_emit_try(
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    ctx: *mut c_void,
    pg: *mut CSiftColDeltaBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_cd_op_try(
            3,
            &mut CSiftF2PgIo {
                a: 6,
                p1: emit as *mut c_void,
                p2: ctx,
                p3: pg.cast(),
                ..Default::default()
            },
            err,
        )
    }
}

pub(crate) unsafe fn cdc_chain_page(c: *const CSiftColDeltaChain, i: c_int) -> *const c_char {
    unsafe { (*c).arena.add((i as usize) * 8192) }
}

/* ---- fold_apply ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_fold_apply(
    rb_p: *mut CRowBuf,
    leaf: c_int,
    p_p: *const CSiftColDeltaPatch,
    old_ref: *mut *const c_char,
    old_ref_len: *mut u32,
) -> bool {
    let rb = unsafe { &mut *rb_p };
    let p = unsafe { &*p_p };
    let l = leaf as usize;
    let r = usize::from(p.row_ordinal);
    let mut replaced_wide = false;
    let tag_col = unsafe { *rb.tag.add(l) };
    if unsafe { *tag_col.add(r) } == SIFT_COLTAG_WIDE_BLOB && !rb.xpay.is_null() {
        let xp = unsafe { *rb.xpay.add(l) };
        if !xp.is_null() && !unsafe { *xp.add(r) }.is_null() {
            unsafe {
                *old_ref = (*xp.add(r)).cast();
                *old_ref_len = *(*rb.xplen.add(l)).add(r);
                *xp.add(r) = ptr::null_mut();
                *(*rb.xplen.add(l)).add(r) = 0;
            }
            replaced_wide = true;
        }
    }
    let is_null = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
    unsafe {
        *tag_col.add(r) = if (p.flags & SIFT_CDCOL_HAS_TAG) != 0 {
            p.tag
        } else {
            0
        };
        *(*rb.isnull.add(l)).add(r) = is_null;
    }
    let k = unsafe { *rb.kinds.add(l) };
    if k == SIFT_CELL_INT as c_int {
        unsafe { *(*rb.i.add(l)).add(r) = if is_null { 0 } else { p.val_raw as i64 } };
    } else if k == SIFT_CELL_F8 as c_int {
        unsafe {
            *(*rb.f.add(l)).add(r) = if is_null {
                0.0
            } else {
                f64::from_bits(p.val_raw)
            }
        };
    } else {
        let mut copy: *mut c_char = ptr::null_mut();
        if !is_null {
            let mut eb = SiftErrBuf::zeroed();
            let sz = usize::from(p.vlen) + 1;
            let mem =
                unsafe { sift_host_alloc(rb.cx.cast(), ptr::null_mut(), sz, 1, false, &mut eb) };
            if !mem.is_null() {
                let mem_u8 = mem.cast::<u8>();
                unsafe {
                    ptr::copy_nonoverlapping(p.val_raw as *const u8, mem_u8, usize::from(p.vlen));
                    *mem_u8.add(usize::from(p.vlen)) = 0;
                }
                copy = mem.cast();
            }
        }
        unsafe {
            *(*rb.s.add(l)).add(r) = copy;
            *(*rb.slen.add(l)).add(r) = if is_null { 0 } else { u32::from(p.vlen) };
        }
    }
    replaced_wide
}

/* ---- XLog helpers (non-WAL part) ---- */

pub(crate) unsafe fn cdxl_damage_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_cd_op_try(
            2,
            &mut CSiftF2PgIo {
                a: 6,
                b: 1,
                cp0: msg.cast(),
                ..Default::default()
            },
            err,
        )
    }
}

pub(crate) unsafe fn cdxl_part_gen_at(parts: *const c_void, idx: c_int) -> u64 {
    unsafe { (*parts.cast::<CSiftPartDesc>().add(idx as usize)).part_gen }
}

pub(crate) unsafe fn cdxl_check_try(
    rel: *mut c_void,
    entry: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let e = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
        let flagged = (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
        let mut chain: CSiftColDeltaChain = unsafe { zeroed() };
        if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
            let mut tv: CSiftPartTailView = unsafe { zeroed() };
            part_tail_read_inner(
                rel,
                unsafe { &*entry.cast::<SiftPartitionEntry>() },
                unsafe { &mut *ptr::from_mut(&mut tv).cast() },
            )?;
            if flagged != tv.has_col_delta {
                return Err(cd_corrupt_err(
                    rel,
                    &format!(
                        "Partition {} and its tail block disagree on SIFT_PARTENTRY_HAS_COL_DELTA.",
                        e.part_id
                    ),
                ));
            }
            if tv.has_col_delta && unsafe { sift_col_delta_load_chain(rel, entry, 0, &mut chain) } {
                unsafe { sift_col_delta_chain_free(ptr::from_mut(&mut chain).cast()) };
            }
        } else {
            let raw_a = unsafe { sift_manifest_read_col_delta(rel, entry.cast()) };
            let a: CSiftColDeltaAnchor = unsafe { core::ptr::read(ptr::from_ref(&raw_a).cast()) };
            if flagged != cd_anchor_has_chain(&a) {
                return Err(cd_corrupt_err(
                    rel,
                    &format!(
                        "Partition {} and its anchor disagree on column delta chain.",
                        e.part_id
                    ),
                ));
            }
            if unsafe { sift_col_delta_load_chain(rel, entry, 0, &mut chain) } {
                unsafe { sift_col_delta_chain_free(ptr::from_mut(&mut chain).cast()) };
            }
        }
        Ok(())
    })
}

/* ---- Horizon / ViewTail / Safe CDDIR / LoadChainView ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_horizon_status(
    ctx: *mut c_void,
    xid: u32,
    fxid: *mut CFullTransactionId,
) -> c_int {
    let hc = unsafe { &mut *ctx.cast::<CXidHorizonCache>() };
    let next_u64 = hc.next.value;
    let next_xid = next_u64 as u32;
    let after = (xid.wrapping_sub(next_xid) as i32) > 0;
    let base = if after {
        unsafe { sift_f2d_read_next_fxid() }
    } else {
        next_u64
    };
    let val = crate::r3_tbl2_ffi::pg_leaf::lock::xid_fxid_at(base, xid);
    unsafe { *fxid = CFullTransactionId { value: val } };
    unsafe { sift_xid_horizon_status(hc, xid) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_view_tail(
    v_p: *const CSiftPlanSnapshot,
    e_p: *const CSiftPartitionEntry,
) -> *const CSiftPartTailView {
    if v_p.is_null() {
        return ptr::null();
    }
    let v = unsafe { &*v_p };
    if v.tails.is_null() || v.npartitions <= 0 {
        return ptr::null();
    }
    let e = unsafe { &*e_p };
    let n = v.npartitions as usize;
    let tails = v.tails.cast::<CSiftPartTailView>();
    // Binary search by key_lo then linear fallback by part_id.
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mk = unsafe { &(*v.partitions.add(mid)).key_lo };
        if mk[..] <= e.key_lo[..] {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo > 0 {
        let idx = lo - 1;
        if unsafe { (*v.partitions.add(idx)).part_id } == e.part_id {
            return unsafe { tails.add(idx) };
        }
    }
    for i in 0..n {
        if unsafe { (*v.partitions.add(i)).part_id } == e.part_id {
            return unsafe { tails.add(i) };
        }
    }
    ptr::null()
}

fn part_change_held(rel: *mut c_void, pid: u64) -> bool {
    unsafe {
        sift_part_lock_mode_held(rel, pid as u32, SIFT_PART_CHANGE, EXCLUSIVE_LOCK)
            || sift_part_lock_mode_held(rel, pid as u32, SIFT_PART_CHANGE, SHARE_LOCK)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_safe_cddir_entries(
    rel: *mut c_void,
    pid: u64,
    smv: u64,
    a: *const CSiftColDeltaAnchor,
    e: *mut *mut CSiftColDeltaDirEntry,
    db: *mut *mut u32,
    nd: *mut c_int,
) -> *const c_char {
    let mut d = CSiftColDeltaDiskReader {
        rel,
        part_id: pid as u32,
        snap_manifest_ver: smv,
        head_mask: ptr::null_mut(),
    };
    let r = unsafe { sift_col_delta_disk_reader(&mut d) };
    if part_change_held(rel, pid) {
        return unsafe { sift_cddir_chain_entries(a, &r, e, db, nd) };
    }
    let Ok(_g) = StructReadGuard::begin(rel) else {
        return c"could not begin structural read".as_ptr();
    };
    unsafe { sift_cddir_chain_entries(a, &r, e, db, nd) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_safe_cddir_open(
    rel: *mut c_void,
    e_raw: *const c_void,
    ao: *mut CSiftColDeltaAnchor,
    ent: *mut *mut CSiftColDeltaDirEntry,
    db: *mut *mut u32,
    nd: *mut c_int,
    ho: *mut bool,
) -> *const c_char {
    let e = e_raw.cast::<CSiftPartitionEntry>();
    unsafe {
        *ent = ptr::null_mut();
        *db = ptr::null_mut();
        *nd = 0;
        *ho = false;
        *ao = cd_anchor_none();
    }
    let Ok(g) = StructReadGuard::begin(rel) else {
        return ptr::null();
    };
    let mut tv: CSiftPartTailView = unsafe { zeroed() };
    let mut why: *const c_char = ptr::null();
    if unsafe { sift_part_tail_read_current(g.as_ref(), e.cast(), ptr::from_mut(&mut tv).cast()) }
        && tv.has_col_delta
    {
        unsafe {
            *ho = true;
            *ao = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
            if ((*ao).flags & SIFT_CDLA_INDEXED_DIR) != 0 {
                why = sift_col_delta_safe_cddir_entries(rel, (*e).part_id, 0, ao, ent, db, nd);
            }
        }
    }
    why
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_watch_read_safe(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    a: *const CSiftColDeltaAnchor,
    w: *const CSiftColDeltaWatch,
    pr: *const CSiftColDeltaPrune,
    v: *mut c_void,
    arg: *mut c_void,
    r: *mut CSiftColDeltaWatchRead,
) -> bool {
    let anc = unsafe { &*a };
    let pid = unsafe { (*e).part_id };
    if (anc.flags & SIFT_CDLA_INDEXED_DIR) == 0 || part_change_held(rel, pid) {
        return unsafe {
            sift_col_delta_watch_read(rel, e.cast(), a, ptr::null(), 0, w, pr, v, arg, r)
        };
    }
    let Ok(_g) = StructReadGuard::begin(rel) else {
        return false;
    };
    let mut tv: CSiftPartTailView = unsafe { zeroed() };
    let pg = if !pr.is_null() {
        unsafe { (*pr).part_gen }
    } else {
        0
    };
    if !unsafe { sift_part_tail_read_chain(rel, e.cast(), 0, pg, ptr::from_mut(&mut tv).cast()) } {
        return false;
    }
    let t_anc: CSiftColDeltaAnchor =
        unsafe { core::ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
    tv.has_col_delta
        && t_anc.delta_head_blkno == anc.delta_head_blkno
        && t_anc.npages >= anc.npages
        && unsafe { sift_col_delta_watch_read(rel, e.cast(), a, ptr::null(), 0, w, pr, v, arg, r) }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_delta_load_chain_view(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv_p: *const CSiftPartTailView,
    r: *const CSiftColDeltaPageReader,
    pr: *const CSiftColDeltaPrune,
    smv: u64,
    c: *mut CSiftColDeltaChain,
    wo: *mut *const c_char,
    ro: *mut bool,
) -> bool {
    unsafe {
        *wo = ptr::null();
        *ro = false;
    }
    let tv = unsafe { &*tv_p };
    if !tv.has_col_delta {
        return false;
    }
    let anc: CSiftColDeltaAnchor = unsafe { core::ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
    let why: *const c_char = if (anc.flags & SIFT_CDLA_INDEXED_DIR) != 0 && !tv.cd_entries.is_null()
    {
        if tv.cd_cov_complete {
            unsafe {
                sift_cddir_read_entries_cov(
                    tv.cd_entries.cast(),
                    tv.ncd_entries,
                    tv.cd_cov.cast(),
                    tv.ncd_cov,
                    r,
                    pr,
                    c,
                )
            }
        } else {
            unsafe { sift_cddir_read_entries(tv.cd_entries.cast(), tv.ncd_entries, r, pr, c) }
        }
    } else if (anc.flags & SIFT_CDLA_INDEXED_DIR) != 0
        && !part_change_held(rel, unsafe { (*e).part_id })
    {
        let Ok(_g) = StructReadGuard::begin(rel) else {
            return true;
        };
        unsafe {
            sift_col_delta_chain_read_pruned(
                ptr::from_ref(&anc).cast(),
                r.cast(),
                pr.cast(),
                c.cast(),
            )
        }
    } else {
        unsafe {
            sift_col_delta_chain_read_pruned(
                ptr::from_ref(&anc).cast(),
                r.cast(),
                pr.cast(),
                c.cast(),
            )
        }
    };
    if !why.is_null() {
        unsafe {
            *wo = why;
            let stamp = cd_anchor_stamp(&anc);
            *ro = sift_standby_recycled(rel, anc.delta_head_blkno, stamp, smv);
        }
    }
    true
}
