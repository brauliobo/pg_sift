pub use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_base::zero::FromZeros;
mod cb;
mod writer;
use crate::cd::api::{
    SiftCddirCovFormatPageGenArgs, SiftCddirCovPageAppendArgs, SiftCddirCovPromoteEntriesArgs,
    SiftCddirXlogAppendArgs, sift_cddir_chain_entries, sift_cddir_cov_format_page_gen,
    sift_cddir_cov_page_append, sift_cddir_cov_promote_entries, sift_cddir_read_entries,
    sift_cddir_read_entries_cov, sift_cddir_xlog_append, sift_col_delta_xlog_append,
};
use crate::cd::api_io::{CSiftColDeltaDiskReader, sift_col_delta_load_chain};
use crate::cd::bridge::{sift_rs_cd_page_append_room, sift_rs_disk_new_page_data_alloc};
use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaChain, CSiftColDeltaCompactPlan, CSiftColDeltaEntryHdr,
    CSiftColDeltaPageSource,
};
use crate::cd::delta_events::{SiftColDeltaWatchReadArgs, sift_col_delta_watch_read};
use crate::cd::dir_cov::sift_rs_cddir_cov_can_widen_last;
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    sift_cddir_cov_extract_page, sift_cddir_page_append_batch, sift_cddir_page_check,
    sift_cddir_page_init,
};
use crate::cd::disk::{
    CDiskOpArg, SiftRsDiskDirAddArgs, sift_rs_cddir_promote_fits_v2, sift_rs_disk_dir_add,
};
use crate::cd::exec::{sift_rs_cdc_decode_col_attnums, sift_rs_cdc_page_recs_extract};
use crate::cd::fold_store::{
    sift_rs_fold_store_free as fold_store_free, sift_rs_fold_store_new as fold_store_new,
    sift_rs_fold_store_want_add,
};
use crate::cd::mapcache::CSiftColDeltaWatch;
use crate::cd::watch::CSiftColDeltaWatchRead;
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_PARTENTRY_HAS_COL_DELTA};
use crate::common::{
    SIFT_CDDIR_CHAIN_MASK, SIFT_CDPG_CHAIN_MASK, SIFT_COL_DELTA_PAGE_ROOM, SIFT_PAGE_HDR_SIZE,
    SIFT_PART_CHANGE, SIFT_PT_COL_DELTA, SIFT_PT_COL_DELTA_DIR,
};
use crate::host::{
    part_tail_read_inner, partentry_disk_tail_blk, sift_col_delta_batch_add,
    sift_col_delta_batch_free, sift_col_delta_batch_split, sift_col_delta_chain_free,
    sift_col_delta_chain_read_pruned, sift_col_delta_decode_move, sift_col_delta_page_append,
    sift_col_delta_page_init, sift_col_delta_run_feed, sift_col_delta_run_init,
    sift_f2_pg_blk_read_try, sift_f2_pg_buf_unlock_release, sift_f2_pg_page_expect_try,
    sift_f2d_read_next_fxid, sift_fsm_alloc, sift_fsm_alloc_meta_page, sift_fsm_meta_has_spare,
    sift_fsm_note_orphans, sift_fsm_release_quiet, sift_manifest_read_col_delta,
    sift_mem_budget_bytes, sift_part_lock_mode_held, sift_part_tail_commit_heads,
    sift_part_tail_page_check, sift_part_tail_read_chain, sift_part_tail_read_current,
    sift_standby_recycled, sift_xid_horizon_status,
};
pub use crate::leaf::cd_disk::cb::*;
pub use crate::leaf::cd_disk::writer::*;
use crate::leaf::cd_exec::sift_col_delta_disk_reader;
use crate::leaf::{CSiftF2PgIo, cd_op, sift_f2_pg_rel_info};
use crate::types::{
    CRowBuf, CSiftColDeltaMove, CSiftColDeltaRun, CSiftPartTailView, CSiftPartitionEntry,
    CSiftPlanSnapshot, CXidHorizonCache, SIFT_PARTENTRY_TAIL_BACKED,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, EXCLUSIVE_LOCK, MAX_ALLOC_SIZE, SHARE_LOCK,
    SIFT_BUDGET_MAINT_MEM, SIFT_CDCOL_IS_NULL,
};
use sift_pg_base::abi::consts_shared::SIFT_CDCOL_HAS_TAG;
use sift_pg_base::abi::consts_shared::SIFT_CDDIR_FLAT_PAGES;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::c::{sift_host_alloc, sift_host_free};
use sift_pg_base::pg::externs::{sift_manifest_new_gen, sift_pg_raise_status};
use sift_pg_core::sys::common::CFullTransactionId;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
#[derive(Debug)]
pub struct DiskChainRs {
    pub rel: *mut HostRel,
    pub entry: *const CSiftPartitionEntry,
    pub capture: *mut CSiftColDeltaAnchor,
    pub tail_blk: u32,
    pub tail_committed: bool,
    pub chain_mask: u32,
    pub gen_next: u64,
    pub gen_left: u32,
    pub new_pages: [u64; 12],
    pub alloc_blks: Vec<u32>,
    pub replace_blks: Vec<u32>,
    pub committed: bool,
}
impl DiskChainRs {
    pub fn new(
        rel: *mut HostRel,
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
            new_pages: [0u64; 12],
            alloc_blks: Vec::new(),
            replace_blks: Vec::new(),
            committed: false,
        }
    }
}
#[inline]
pub fn cd_chain_mask(attnum_bloom: u64) -> u32 {
    let folded = (attnum_bloom as u32) | ((attnum_bloom >> 32) as u32);
    if folded == 0 && attnum_bloom != 0 {
        1
    } else {
        folded
    }
}
#[inline]
pub const fn cd_anchor_none() -> CSiftColDeltaAnchor {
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
pub const fn cd_anchor_has_chain(a: &CSiftColDeltaAnchor) -> bool {
    a.delta_head_blkno != INVALID_BLOCK_NUMBER
}
#[inline]
pub const fn cd_anchor_sane(a: &CSiftColDeltaAnchor) -> bool {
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
pub fn cd_anchor_stamp(a: &CSiftColDeltaAnchor) -> u64 {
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
pub fn cd_corrupt_err(rel: *mut HostRel, msg: &str) -> SiftError {
    let c = std::ffi::CString::new(msg).unwrap_or_default();
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 6,
            b: 0,
            p0: rel.cast(),
            cp0: c.as_ptr().cast(),
            ..Default::default()
        },
    );
    SiftError::invariant(msg)
}
#[inline]
pub fn cd_corrupt_raise(rel: *mut HostRel, msg: &str) -> ! {
    let c = std::ffi::CString::new(msg).unwrap_or_default();
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        crate::leaf::sift_f2_pg_cd_op_try(
            2,
            &mut CSiftF2PgIo {
                a: 6,
                b: 0,
                p0: rel.cast(),
                cp0: c.as_ptr().cast(),
                ..Default::default()
            },
            &mut eb,
        )
    };
    drop(c);
    unsafe { sift_pg_raise_status(ptr::null_mut(), st, &eb) }
}
/* ---- Compact helpers (`cd_compact.rs`) ---- */
pub const fn cdc_page_room() -> u32 {
    SIFT_COL_DELTA_PAGE_ROOM
}
pub fn cdc_seen_cap() -> u32 {
    let slice = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4) / 8;
    let cap = slice / 128;
    cap.clamp(512, (MAX_ALLOC_SIZE / 32) / 2) as u32
}
pub unsafe fn cdc_want_add(p: &mut CSiftColDeltaCompactPlan, tid: u64) {
    unsafe {
        if p.want.is_null() {
            let _ = cd_op(
                2,
                &mut CSiftF2PgIo {
                    a: 4,
                    b: 25,
                    ..Default::default()
                },
            );
            p.want = fold_store_new();
        }
        let mut added = false;
        let mut eb = SiftErrBuf::default();
        if sift_rs_fold_store_want_add(p.want, tid, &mut added, &mut eb) == SiftStatus::Ok && added
        {
            p.nwant += 1;
        }
    }
}
pub unsafe fn cdc_fate_free(plan: *mut CSiftColDeltaCompactPlan) {
    unsafe {
        let w = (*plan).want;
        if !w.is_null() {
            let (mut searches, mut splits) = (0u64, 0u64);
            crate::cd::fold_store::sift_rs_fold_store_visits(w, &mut searches, &mut splits);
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
        fold_store_free(w);
    }
}
pub unsafe fn cdc_page_recs_begin_try(
    src: &CSiftColDeltaPageSource,
    idx: c_int,
    recs_out: &mut *mut u8,
    offs_out: &mut *mut u32,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let s = src;
    let mut io = CSiftF2PgIo {
        a: 5,
        p1: s.page as *mut c_void,
        p2: s.ctx,
        i0: i64::from(idx),
        ..Default::default()
    };
    crate::try_status!(unsafe { crate::leaf::sift_f2_pg_cd_op_try(3, &mut io, err) });
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_cdc_page_recs_extract(
                io.cp1.cast(),
                idx,
                s.skip,
                io.b,
                recs_out,
                offs_out,
                n_out,
            )
        })
    }
}
pub unsafe fn cdc_decode_col_attnums(rec: *const u8, rec_bytes: u16, ncols: u8, out: *mut i16) {
    if !unsafe { sift_rs_cdc_decode_col_attnums(rec, rec_bytes, ncols, out) } {
        unsafe {
            crate::leaf::cd_fold::cd_invariant_fail(
                c"a column delta page was read before it was checked".as_ptr(),
            );
        }
    }
}
pub unsafe fn cdc_decode_move_tid(buf: *const u8, h: *const CSiftColDeltaEntryHdr) -> u64 {
    let mut mv: CSiftColDeltaMove = CSiftColDeltaMove::default();
    if unsafe { sift_col_delta_decode_move(ptr::null(), buf, h.cast(), &mut mv) } {
        mv.new_tid
    } else {
        0
    }
}
pub unsafe fn cdc_run_new() -> *mut c_void {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let r = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<CSiftColDeltaRun>(),
            8,
            true,
            &mut eb,
        );
        if !r.is_null() {
            sift_col_delta_run_init(r.cast());
        }
        r
    }
}
pub unsafe fn cdc_run_free(r: *mut c_void) {
    if !r.is_null() {
        unsafe { sift_host_free(r) };
    }
}
pub unsafe fn cdc_run_feed(r: *mut c_void, rec: *const u8, out: *mut u8) -> u32 {
    unsafe { sift_col_delta_run_feed(r.cast(), rec, out) }
}
pub unsafe fn cdc_batch_add_try(
    b: *mut CSiftColDeltaBatch,
    next: u64,
    rec: *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_col_delta_batch_add(b, next, rec) };
    Ok(())
}
pub unsafe fn cdc_emit_try(
    emit: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    ctx: *mut c_void,
    pg: *mut CSiftColDeltaBatch,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::sift_f2_pg_cd_op_try(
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
/* ---- fold_apply ---- */
pub unsafe fn sift_col_delta_fold_apply(
    rb: &mut CRowBuf,
    leaf: c_int,
    p: &CSiftColDeltaPatch,
    old_ref: &mut *const c_char,
    old_ref_len: &mut u32,
) -> bool {
    unsafe {
        let (l, r, mut replaced_wide) = (leaf as usize, usize::from(p.row_ordinal), false);
        let tag_col = *rb.tag.add(l);
        if *tag_col.add(r) == SIFT_COLTAG_WIDE_BLOB && !rb.xpay.is_null() {
            let xp = *rb.xpay.add(l);
            if !xp.is_null() && !(*xp.add(r)).is_null() {
                *old_ref = *xp.add(r);
                *old_ref_len = *(*rb.xplen.add(l)).add(r);
                *xp.add(r) = ptr::null_mut();
                *(*rb.xplen.add(l)).add(r) = 0;
                replaced_wide = true;
            }
        }
        let is_null = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
        *tag_col.add(r) = if (p.flags & SIFT_CDCOL_HAS_TAG) != 0 {
            p.tag
        } else {
            0
        };
        *(*rb.isnull.add(l)).add(r) = is_null;
        let k = *rb.kinds.add(l);
        if k == SIFT_CELL_INT as i32 {
            *(*rb.i.add(l)).add(r) = if is_null { 0 } else { p.val_bits as i64 };
        } else if k == SIFT_CELL_F8 as i32 {
            *(*rb.f.add(l)).add(r) = if is_null {
                0.0
            } else {
                f64::from_bits(p.val_bits)
            };
        } else {
            let mut copy: *mut c_char = ptr::null_mut();
            if !is_null {
                let mut eb = SiftErrBuf::default();
                let sz = usize::from(p.vlen) + 1;
                let mem = sift_host_alloc(rb.cx.cast(), ptr::null_mut(), sz, 1, false, &mut eb);
                if !mem.is_null() {
                    let mem_u8 = mem.cast::<u8>();
                    ptr::copy_nonoverlapping(p.val_bits as *const u8, mem_u8, usize::from(p.vlen));
                    *mem_u8.add(usize::from(p.vlen)) = 0;
                    copy = mem.cast();
                }
            }
            *(*rb.s.add(l)).add(r) = copy;
            *(*rb.slen.add(l)).add(r) = if is_null { 0 } else { u32::from(p.vlen) };
        }
        replaced_wide
    }
}
/* ---- XLog helpers (non-WAL part) ---- */
pub unsafe fn cdxl_damage_try(msg: *const c_char, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::leaf::sift_f2_pg_cd_op_try(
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
pub unsafe fn cdxl_part_gen_at(parts: *const c_void, idx: c_int) -> u64 {
    unsafe { (*parts.cast::<CSiftPartDesc>().add(idx as usize)).part_gen }
}
pub unsafe fn cdxl_check_try(
    rel: *mut HostRel,
    entry: *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let e = &*entry.cast::<CSiftPartitionEntry>();
        let flagged = (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
        let mut chain: CSiftColDeltaChain = FromZeros::new_zeroed();
        if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
            let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
            part_tail_read_inner(
                rel,
                &*entry.cast::<SiftPartitionEntry>(),
                &mut *ptr::from_mut(&mut tv),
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
            if tv.has_col_delta && sift_col_delta_load_chain(rel.cast(), entry, 0, &mut chain) {
                sift_col_delta_chain_free(ptr::from_mut(&mut chain));
            }
        } else {
            let raw_a = sift_manifest_read_col_delta(rel, entry.cast());
            let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&raw_a).cast());
            if flagged != cd_anchor_has_chain(&a) {
                return Err(cd_corrupt_err(
                    rel,
                    &format!(
                        "Partition {} and its anchor disagree on column delta chain.",
                        e.part_id
                    ),
                ));
            }
            if sift_col_delta_load_chain(rel.cast(), entry, 0, &mut chain) {
                sift_col_delta_chain_free(ptr::from_mut(&mut chain));
            }
        }
        Ok(())
    }
}
/* ---- Horizon / ViewTail / Safe CDDIR / LoadChainView ---- */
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
    let val = crate::leaf::lock::xid_fxid_at(base, xid);
    unsafe {
        *fxid = CFullTransactionId { value: val };
        sift_xid_horizon_status(hc, xid)
    }
}
pub unsafe fn sift_col_delta_view_tail(
    v_p: *const CSiftPlanSnapshot,
    e_p: *const CSiftPartitionEntry,
) -> *const CSiftPartTailView {
    unsafe {
        if v_p.is_null() {
            return ptr::null();
        }
        let v = &*v_p;
        if v.tails.is_null() || v.npartitions <= 0 {
            return ptr::null();
        }
        let e = &*e_p;
        let (n, tails, mut lo) = (v.npartitions as usize, v.tails, 0usize);
        let mut hi = n;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mk = &(*v.partitions.add(mid)).key_lo;
            if mk[..] <= e.key_lo[..] {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo > 0 {
            let idx = lo - 1;
            if (*v.partitions.add(idx)).part_id == e.part_id {
                return tails.add(idx);
            }
        }
        for i in 0..n {
            if (*v.partitions.add(i)).part_id == e.part_id {
                return tails.add(i);
            }
        }
        ptr::null()
    }
}
fn part_change_held(rel: *mut HostRel, pid: u64) -> bool {
    unsafe {
        sift_part_lock_mode_held(rel, pid as u32, SIFT_PART_CHANGE, EXCLUSIVE_LOCK)
            || sift_part_lock_mode_held(rel, pid as u32, SIFT_PART_CHANGE, SHARE_LOCK)
    }
}
pub unsafe fn sift_col_delta_safe_cddir_entries(
    rel: *mut HostRel,
    pid: u64,
    smv: u64,
    a: *const CSiftColDeltaAnchor,
    e: &mut *mut CSiftColDeltaDirEntry,
    db: &mut *mut u32,
    nd: &mut c_int,
) -> *const c_char {
    unsafe {
        let mut d = CSiftColDeltaDiskReader {
            rel,
            part_id: pid as u32,
            snap_manifest_ver: smv,
            head_mask: ptr::null_mut(),
        };
        let r = sift_col_delta_disk_reader(&mut d);
        if part_change_held(rel, pid) {
            return sift_cddir_chain_entries(a, &r, e, db, nd);
        }
        let Ok(_g) = crate::types::StructReadGuard::begin(rel) else {
            return c"could not begin structural read".as_ptr();
        };
        sift_cddir_chain_entries(a, &r, e, db, nd)
    }
}
pub unsafe fn sift_col_delta_safe_cddir_open(
    rel: *mut HostRel,
    e_raw: *const c_void,
    ao: &mut CSiftColDeltaAnchor,
    ent: &mut *mut CSiftColDeltaDirEntry,
    db: &mut *mut u32,
    nd: &mut c_int,
    ho: &mut bool,
) -> *const c_char {
    unsafe {
        let e = e_raw.cast::<CSiftPartitionEntry>();
        *ent = ptr::null_mut();
        *db = ptr::null_mut();
        *nd = 0;
        *ho = false;
        *ao = cd_anchor_none();
        let Ok(g) = crate::types::StructReadGuard::begin(rel) else {
            return ptr::null();
        };
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        let mut why: *const c_char = ptr::null();
        if sift_part_tail_read_current(g.as_ref(), e.cast(), ptr::from_mut(&mut tv))
            && tv.has_col_delta
        {
            *ho = true;
            *ao = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
            if ((*ao).flags & SIFT_CDLA_INDEXED_DIR) != 0 {
                why = sift_col_delta_safe_cddir_entries(rel, (*e).part_id, 0, ao, ent, db, nd);
            }
        }
        why
    }
}
#[derive(Debug)]
pub struct SiftColDeltaWatchReadSafeArgs {
    pub rel: *mut HostRel,
    pub e: *const CSiftPartitionEntry,
    pub a: *const CSiftColDeltaAnchor,
    pub w: *const CSiftColDeltaWatch,
    pub pr: *const CSiftColDeltaPrune,
    pub v: *mut c_void,
    pub arg: *mut c_void,
    pub r: *mut CSiftColDeltaWatchRead,
}
pub unsafe fn sift_col_delta_watch_read_safe(
    SiftColDeltaWatchReadSafeArgs {
        rel,
        e,
        a,
        w,
        pr,
        v,
        arg,
        r,
    }: SiftColDeltaWatchReadSafeArgs,
) -> bool {
    unsafe {
        let (anc, pid) = (&*a, (*e).part_id);
        if (anc.flags & SIFT_CDLA_INDEXED_DIR) == 0 || part_change_held(rel, pid) {
            return sift_col_delta_watch_read(
                rel,
                e.cast(),
                a,
                ptr::null(),
                0,
                w,
                SiftColDeltaWatchReadArgs {
                    prune: pr,
                    visit: v,
                    arg,
                    r,
                },
            );
        }
        let Ok(_g) = crate::types::StructReadGuard::begin(rel) else {
            return false;
        };
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        let pg = if !pr.is_null() { (*pr).part_gen } else { 0 };
        if !sift_part_tail_read_chain(rel, e.cast(), 0, pg, ptr::from_mut(&mut tv)) {
            return false;
        }
        let t_anc: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
        tv.has_col_delta
            && t_anc.delta_head_blkno == anc.delta_head_blkno
            && t_anc.npages >= anc.npages
            && sift_col_delta_watch_read(
                rel,
                e.cast(),
                a,
                ptr::null(),
                0,
                w,
                SiftColDeltaWatchReadArgs {
                    prune: pr,
                    visit: v,
                    arg,
                    r,
                },
            )
    }
}
#[derive(Debug)]
pub struct SiftColDeltaLoadChainViewArgs {
    pub rel: *mut HostRel,
    pub e: *const CSiftPartitionEntry,
    pub tv_p: *const CSiftPartTailView,
    pub r: *const CSiftColDeltaPageReader,
    pub pr: *const CSiftColDeltaPrune,
    pub smv: u64,
    pub c: *mut CSiftColDeltaChain,
    pub wo: *mut *const c_char,
    pub ro: *mut bool,
}
pub unsafe fn sift_col_delta_load_chain_view(
    SiftColDeltaLoadChainViewArgs {
        rel,
        e,
        tv_p,
        r,
        pr,
        smv,
        c,
        wo,
        ro,
    }: SiftColDeltaLoadChainViewArgs,
) -> bool {
    unsafe {
        *wo = ptr::null();
        *ro = false;
        let tv = &*tv_p;
        if !tv.has_col_delta {
            return false;
        }
        let anc: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
        let why: *const c_char = if (anc.flags & SIFT_CDLA_INDEXED_DIR) != 0
            && !tv.cd_entries.is_null()
        {
            if tv.cd_cov_complete {
                sift_cddir_read_entries_cov(
                    tv.cd_entries.cast(),
                    tv.ncd_entries,
                    tv.cd_cov.cast(),
                    tv.ncd_cov,
                    r,
                    pr,
                    c,
                )
            } else {
                sift_cddir_read_entries(tv.cd_entries.cast(), tv.ncd_entries, r, pr, c)
            }
        } else if (anc.flags & SIFT_CDLA_INDEXED_DIR) != 0 && !part_change_held(rel, (*e).part_id) {
            let Ok(_g) = crate::types::StructReadGuard::begin(rel) else {
                return true;
            };
            sift_col_delta_chain_read_pruned(ptr::from_ref(&anc).cast(), r.cast(), pr.cast(), c)
        } else {
            sift_col_delta_chain_read_pruned(ptr::from_ref(&anc).cast(), r.cast(), pr.cast(), c)
        };
        if !why.is_null() {
            *wo = why;
            let stamp = cd_anchor_stamp(&anc);
            *ro = sift_standby_recycled(rel, anc.delta_head_blkno, stamp, smv);
        }
        true
    }
}
