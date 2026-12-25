//! Live C-ABI cutover for `src/col/f1/wbuf/*` (`wbuf.c`, `read.c`,
//! `ref.c`, `stream.c`, `lookup.c`, `pending.c`, `batches.c`, `arena.c`).

use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CItemPointerData;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::INVALID_XID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip2_f1::SiftColBatchC;

pub mod arena;
pub mod batches;
pub mod core_wbuf;
pub mod lookup;
pub mod pending;
pub mod read;
pub mod ref_fetch;
pub mod stream;
#[cfg(feature = "testing")]
pub mod test_sql;

pub const SIFT_LANES: usize = 8;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub const SIFT_PAGE_DATA_OFFSET: usize = 24;

pub const SIFT_COL_FORMAT_KINDS: u16 = 6;
pub const SIFT_COL_FORMAT_REFBUF: u16 = 44;
pub const SIFT_COL_FORMAT_WBUFKEY: u16 = 55;

pub const SIFT_COLR_DELETED: u16 = 0x0001;
pub const SIFT_COLR_CONT: u16 = 0x0002;
pub const SIFT_COLR_XMIN: u16 = 0x0004;
pub const SIFT_COLR_REF: u16 = 0x0008;

pub const COLV_NULL: u8 = 0x01;
pub const COLV_OVERFLOW: u8 = 0x02;
pub const COLV_TAG_SHIFT: u32 = 4;

pub const SIFT_COL_MAX_VALUE: u64 = 1_073_741_823;
pub const SIFT_COL_UNIT_MAX_ROWS: u64 = 74_496;

pub const SIFT_WBUFPAGE_SPANS: u16 = 2;
pub const SIFT_WBUFPAGE_KEYS: u16 = 8;
pub const SIFT_WBUFPAGE_KEYUNK: u16 = 16;
pub const SIFT_WBUFPAGE_LEAF_MASK: u16 = 0xFF00;
pub const SIFT_WBUFPAGE_LEAF_SHIFT: u32 = 8;

pub const SIFT_SEG_WBUF_OPEN: u8 = 2;
pub const SIFT_SEG_WBUF_SEALED: u8 = 3;

pub const XST_NONE: u8 = 0;
pub const XST_COMMITTED: u8 = 1;
pub const XST_OPEN: u8 = 2;
pub const XST_ABORTED: u8 = 3;

pub const ARENA_NOT_STORED: c_int = 0;
pub const ARENA_STORED: c_int = 1;
pub const ARENA_FULL: c_int = 2;

pub const ARENA_REBUILD_OWN: c_int = 0;
pub const ARENA_REBUILD_WAITED: c_int = 1;
pub const ARENA_REBUILD_NO_SLOT: c_int = 2;
pub const ARENA_GONE: usize = u32::MAX as usize;

#[inline]
pub const fn wbuf_hs(format: u16) -> usize {
    if format >= SIFT_COL_FORMAT_WBUFKEY {
        size_of::<SiftColPageHeadC>()
    } else {
        size_of::<SiftLanePageHeadC>()
    }
}

#[inline]
pub const fn wbuf_room(hs: usize) -> usize {
    SIFT_PAGE_PAYLOAD - hs
}

#[inline]
pub const fn recsize(len: usize) -> usize {
    (size_of::<SiftColRecHeadC>() + len + 3) & !3
}

#[inline]
pub const fn wbuf_rec_flags(xmin: u32, is_ref: bool) -> u16 {
    (if xmin != INVALID_XID {
        SIFT_COLR_XMIN
    } else {
        0
    }) | (if is_ref { SIFT_COLR_REF } else { 0 })
}

#[inline]
pub const fn key_from_tid(tid: CItemPointerData) -> u64 {
    let blk = ((tid.bi_hi as u64) << 16) | (tid.bi_lo as u64);
    (blk << 16) | (tid.ip_posid as u64)
}

#[inline]
pub const fn key_block(key: u64) -> u32 {
    (key >> 16) as u32
}

#[inline]
pub const fn block_sb(blk: u32) -> u32 {
    #[cfg(feature = "sb-shift-3")]
    {
        blk >> 3
    }
    #[cfg(not(feature = "sb-shift-3"))]
    {
        blk >> 8
    }
}

#[inline]
pub const fn tid_valid(tid: CItemPointerData) -> bool {
    tid.ip_posid != 0
}

#[inline]
pub const fn tid_cmp(a: CItemPointerData, b: CItemPointerData) -> core::cmp::Ordering {
    let ka = key_from_tid(a);
    let kb = key_from_tid(b);
    if ka < kb {
        core::cmp::Ordering::Less
    } else if ka > kb {
        core::cmp::Ordering::Greater
    } else {
        core::cmp::Ordering::Equal
    }
}

#[inline]
pub const fn xid_follows(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

#[inline]
pub const fn xid_follows_or_eq(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) >= 0
}

#[inline]
pub const fn xid_advance(x: u32) -> u32 {
    let next = x.wrapping_add(1);
    if next < 3 { 3 } else { next }
}

#[inline]
pub const fn unzigzag(v: u64) -> i64 {
    ((v >> 1) ^ 0u64.wrapping_sub(v & 1)) as i64
}

/// # Safety
/// `p`, `end` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn get_varint64_n(p: *const u8, end: *const u8) -> Option<(*const u8, u64)> {
    let mut x: u64 = 0;
    let mut shift: u32 = 0;
    let mut cur = p;
    while cur < end {
        // SAFETY: `cur < end` within valid slice.
        let b = unsafe { *cur };
        // SAFETY: `cur < end`.
        cur = unsafe { cur.add(1) };
        x |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some((cur, x));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
    None
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCWbufHintC {
    pub seg_gen: u64,
    pub hdr: u32,
    pub tail: [u32; SIFT_LANES],
    pub ovf_gen: u64,
    pub ovf_known: u32,
    pub jnull_known: u32,
    pub ref_gen: u64,
    pub format: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCWbufKeysC {
    pub leaf: c_int,
    pub lo: i64,
    pub hi: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCWbufTokenC {
    pub serial: u64,
    pub fills: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColRecHeadC {
    pub tid: CItemPointerData,
    pub flags: u16,
    pub len: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLanePageHeadC {
    pub next: u32,
    pub nrecs: u16,
    pub flags: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColPageHeadC {
    pub lane: SiftLanePageHeadC,
    pub kmin: i64,
    pub kmax: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct WbufKeyC {
    pub leaf: c_int,
    pub has: bool,
    pub unknown: bool,
    pub v: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PageCursorC {
    pub index: *mut c_void,
    pub page: *mut u8,
    pub hs: usize,
    pub pos: usize,
    pub used: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RefRowC {
    pub pos: usize,
    pub tid: CItemPointerData,
    pub xmin: u32,
    pub off: usize,
    pub len: usize,
    pub live: bool,
    pub gone: bool,
    pub got: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSegEntryC {
    pub seg_gen: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub pad_12: [u8; 12],
    pub reserved: u32,
    pub pad_28: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub pad_48: [u8; 8],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLaneIterC {
    pub index: *mut c_void,
    pub entry: *const SiftSegEntryC,
    pub head: [u32; SIFT_LANES],
    pub lane: c_int,
    pub nextblk: u32,
    pub blk: u32,
    pub skip: Option<unsafe extern "C" fn(arg: *mut c_void, src: *mut u8) -> bool>,
    pub skip_arg: *mut c_void,
    pub skipped: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct StringInfoDataC {
    pub data: *mut c_char,
    pub len: c_int,
    pub maxlen: c_int,
    pub cursor: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCWbufReaderC {
    pub entry: SiftSegEntryC,
    pub schema: *const SiftColSchema,
    pub mcxt: *mut HostMemCtx,
    pub hs: usize,
    pub keys: *const SiftCWbufKeysC,
    pub prev_spans: bool,
    pub page_recs: u64,
    pub read_recs: u64,
    pub it: SiftLaneIterC,
    pub pagefn:
        Option<unsafe extern "C" fn(arg: *mut c_void, blk: u32, page: *mut u8, used: usize)>,
    pub pagearg: *mut c_void,
    pub page: *mut u8,
    pub cur: PageCursorC,
    pub pflags: u16,
    pub torn: bool,
    pub ref_rows: *mut RefRowC,
    pub nref: c_int,
    pub refcap: c_int,
    pub refnext: c_int,
    pub refready: bool,
    pub refpay: StringInfoDataC,
    pub joined: *mut u8,
    pub joinedlen: usize,
    pub joinedcap: usize,
    pub val: *mut SiftColValueC,
    pub elem: *mut *mut SiftColValueC,
    pub evals: *mut SiftColValueC,
    pub evalcap: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RawRecC {
    pub tid: CItemPointerData,
    pub deleted: bool,
    pub xmin: u32,
    pub payload: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct WbufLaneC {
    pub blk: u32,
    pub pos: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftWbufSetStatsC {
    pub rows: i64,
    pub allocated: i64,
    pub consumed: i64,
    pub recbytes: i64,
    pub kept: i64,
    pub batches: i64,
}

/// # Safety
/// `page` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn page_get_used(page: *const u8) -> usize {
    // SAFETY: `SiftPageHeader` sits at `page + 24`? Wait: `SiftPageGetUsed` reads `PageHeaderData.pd_lower - SIFT_PAGE_DATA_OFFSET`.
    // In PG `PageHeaderData`, `pd_lower` is `uint16` at byte offset 12!
    unsafe { usize::from(*(page.add(12) as *const u16)) - SIFT_PAGE_DATA_OFFSET }
}

/// # Safety
/// `page` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn page_set_used(page: *mut u8, used: usize) {
    // SAFETY: writes `pd_lower` at byte offset 12 of PostgreSQL `PageHeaderData`.
    unsafe { *(page.add(12) as *mut u16) = (SIFT_PAGE_DATA_OFFSET + used) as u16 };
}

/// # Safety
/// `page` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn page_data(page: *const u8) -> *const u8 {
    // SAFETY: `SiftPageGetData(page) == page + SIFT_PAGE_DATA_OFFSET`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET) }
}

/// # Safety
/// `page` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn page_data_mut(page: *mut u8) -> *mut u8 {
    // SAFETY: `SiftPageGetData(page) == page + SIFT_PAGE_DATA_OFFSET`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET) }
}

#[inline]
pub fn wbuf_page_misses(h: &SiftColPageHeadC, k: &SiftCWbufKeysC) -> bool {
    let leaf = (h.lane.flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT;
    if (h.lane.flags & SIFT_WBUFPAGE_KEYUNK) != 0 {
        return false;
    }
    if leaf == 0 {
        return h.lane.nrecs == 0;
    }
    if i32::from(leaf) != k.leaf + 1 {
        return false;
    }
    (h.lane.flags & SIFT_WBUFPAGE_KEYS) == 0 || h.kmax < k.lo || h.kmin > k.hi
}

#[allow(dead_code)]
unsafe extern "C" {
    pub fn r3_b_write_buffer_limit_kb(index: *mut c_void) -> u64;
    pub fn r3_b_wbuf_key_leaf_pg(index: *mut c_void) -> c_int;
    pub fn r3_b_rel_locator(index: *const c_void, loc: *mut CRelFileLocator);
    pub fn r3_b_rel_tablespace(index: *const c_void) -> u32;
    pub fn r3_b_rel_needs_wal(index: *const c_void) -> bool;
    pub fn r3_b_rel_uses_local_bufs(index: *const c_void) -> bool;
    pub fn r3_b_rel_schema_and_hint(
        index: *mut c_void,
        schema_out: *mut *const SiftColSchema,
        hint_out: *mut SiftCWbufHintC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_rel_set_hint(index: *mut c_void, hint: *const SiftCWbufHintC);
    pub fn r3_b_invalidate_plans_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_flag_overflow_try(
        index: *mut c_void,
        seg_gen: u64,
        mask: u32,
        jmask: u32,
        ovf_known: *mut u32,
        jnull_known: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_flag_ref_try(index: *mut c_void, seg_gen: u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_lane_refresh_try(
        index: *mut c_void,
        schema_hash: u32,
        hs: usize,
        format: u16,
        h: *mut SiftCWbufHintC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_lock_tail_try(
        index: *mut c_void,
        seg_gen: u64,
        tails: *const u32,
        lane_out: *mut c_int,
        buf_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_write_row_try(
        index: *mut c_void,
        h: *const SiftCWbufHintC,
        lane: c_int,
        cur_buf: c_int,
        tid: *const CItemPointerData,
        flags: u16,
        payload: *const u8,
        len: usize,
        key: *const WbufKeyC,
        limit: u32,
        tail_out: *mut u32,
        crossed_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_pend_page_room(buf: c_int) -> usize;
    pub fn r3_b_pend_write_batch_try(
        index: *mut c_void,
        buf: c_int,
        hs: usize,
        tids: *const CItemPointerData,
        flags: *const u16,
        payloads: *const *const u8,
        lens: *const usize,
        keys: *const WbufKeyC,
        has_keys: bool,
        n: c_int,
        tail_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_iter_init_try(
        it: *mut SiftLaneIterC,
        index: *mut c_void,
        entry: *const SiftSegEntryC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_iter_next_try(
        it: *mut SiftLaneIterC,
        page: *mut u8,
        hs: usize,
        has_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_def_has_kinds(def: *const crate::am_table_ffi::col_api::SiftColDef) -> bool;
    pub fn r3_b_col_tag_valid(v: *const SiftColValueC) -> bool;
    pub fn r3_b_ref_fetch_try(
        r: *mut SiftCWbufReaderC,
        ord: *const *mut RefRowC,
        n: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_ref_rebuild_gate_try(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn wbuf_xst_of(xmin: u32) -> u8;
    pub fn r3_b_tuplesort_begin_try(
        budget_kb: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_tuplesort_put_try(
        ts: *mut c_void,
        rec: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_tuplesort_sort_try(ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_tuplesort_get_try(
        ts: *mut c_void,
        ptr_out: *mut *mut u8,
        len_out: *mut usize,
        got_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_tuplesort_rescan_try(ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_tuplesort_end_try(ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_cbatch_create_try(
        cx: *mut HostMemCtx,
        schema: *const SiftColSchema,
        out: *mut *mut SiftColBatchC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_cbatch_reset_try(
        b: *mut SiftColBatchC,
        sb: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_cbatch_add_try(
        b: *mut SiftColBatchC,
        row: *const crate::flip2_f1::batch::SiftColRowC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_cbatch_mark_dead_try(
        b: *mut SiftColBatchC,
        keys: *const u64,
        n: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_cache_create_context_try(
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_cache_register_lookup();
    pub fn r3_b_cache_register_sets();
    pub fn r3_b_cache_commit_try(out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_allocset_cache_try(
        parent: *mut HostMemCtx,
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_gen_context_create_try(
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_mcxt_set_parent(child: *mut HostMemCtx, parent: *mut HostMemCtx);
    pub fn r3_b_mcxt_mem_allocated(cx: *mut HostMemCtx) -> i64;
    pub fn r3_b_lane_bulkdelete_try(
        index: *mut c_void,
        entry: *const SiftSegEntryC,
        hs: usize,
        recsize0: usize,
        cb: *const c_void,
        cbstate: *mut c_void,
        stats: *mut c_void,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_extents_try(
        index: *mut c_void,
        entry: *const SiftSegEntryC,
        n: *mut c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_npages_try(
        index: *mut c_void,
        entry: *const SiftSegEntryC,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_verify_try(
        index: *mut c_void,
        entry: *const SiftSegEntryC,
        hs: usize,
        schema: *const SiftColSchema,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_historic_snapshot_active() -> bool;
    pub fn r3_b_relid_by_filenumber_try(
        spc: u32,
        relnum: u32,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_reloid_exists_try(oid: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_pend_check_slots_try(
        index: *mut c_void,
        rows: *const u8,
        total: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_seal_limit_try(
        index: *mut c_void,
        limit_pages: u32,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_seal_try(
        index: *mut c_void,
        force: bool,
        hs: usize,
        format: u16,
        limit: u32,
        quarter: bool,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_rotate_try(
        index: *mut c_void,
        hs: usize,
        format: u16,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_lane_flag_sealed_try(
        index: *mut c_void,
        entry: *const SiftSegEntryC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_page_lsn(page: *const u8) -> u64;
    pub fn r3_b_read_wbuf_page_try(
        index: *mut c_void,
        blk: u32,
        seg_gen: u64,
        page_copy: *mut u8,
        lsn_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // Arena PG shm / spinlock / CV hooks
    pub fn r3_b_arena_get_try(out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_arena_seg_map_try(
        idx: c_int,
        out: *mut *mut u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_arena_seg_unmap(idx: c_int);
    pub fn r3_b_arena_spin_acquire(a: *mut c_void);
    pub fn r3_b_arena_spin_release(a: *mut c_void);
    pub fn r3_b_arena_cv_prepare(a: *mut c_void);
    pub fn r3_b_arena_cv_sleep_try(a: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_arena_cv_cancel();
    pub fn r3_b_arena_cv_broadcast(a: *mut c_void);
    pub fn r3_b_arena_register_exit();
    pub fn r3_b_my_proc_number() -> c_int;
    pub fn r3_b_my_database_id() -> u32;
    pub fn r3_b_now_ts() -> i64;
    pub fn r3_b_stmt_start_ts() -> i64;
    pub fn r3_b_ts_diff_exceeds(start: i64, stop: i64, ms: i64) -> bool;
    pub fn r3_b_shm_log_grow_refused();
    pub fn r3_b_arena_slot_alive_try(
        indexoid: u32,
        relnum: u32,
        seg_gen: u64,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_b_db_exists_try(db: u32, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_b_arena_gc_seal_try(indexoid: u32, err: *mut SiftErrBuf) -> SiftStatus;
}

/// Direct Rust calls replacing former `src/col/f1/wbuf/pg.c` pure C bounces.
///
/// # Safety
/// Caller must pass valid pointers matching the C-ABI contract.
#[inline]
pub unsafe fn r3_b_wbuf_xst_forget() {
    crate::flip2_f1::misc_state::wbuf_xst_forget();
}
/// # Safety
/// Caller upholds `sift_xwait_note` pointer contracts.
#[inline]
pub unsafe fn r3_b_xwait_note(w: *mut c_void, xmin: u32) -> bool {
    // SAFETY: caller upholds `sift_xwait_note` contract.
    unsafe { crate::flip2_f1::xstamp::sift_xwait_note(w.cast(), xmin) }
}
/// # Safety
/// Caller upholds `sift_cbatch_kinds_exact` pointer contracts.
#[inline]
pub unsafe fn r3_b_cbatch_kinds_exact(b: *const SiftColBatchC) -> bool {
    // SAFETY: caller upholds `sift_cbatch_kinds_exact` contract.
    unsafe { crate::flip2_f1::batch_copy::sift_cbatch_kinds_exact(b.cast()) }
}
/// # Safety
/// Calls `sift_cache_tick` directly.
#[inline]
pub unsafe fn r3_b_cache_tick() -> u64 {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_tick()
}
/// # Safety
/// Calls `sift_cpoint_hash` directly.
#[inline]
pub unsafe fn r3_b_cpoint_hash(v: i64) -> u64 {
    crate::am_table_ffi::f1_point::sift_cpoint_hash(v)
}
/// # Safety
/// Caller upholds `sift_cwbuf_decoded_note` pointer contracts.
#[inline]
pub unsafe fn r3_b_cwbuf_decoded_note(index: *mut c_void, seg_gen: u64, nrows: u64) {
    // SAFETY: caller upholds `sift_cwbuf_decoded_note` contract.
    unsafe { crate::r3_core_ffi::reads::sift_cwbuf_decoded_note(index, seg_gen, nrows) }
}
/// # Safety
/// Calls `sift_dsm_why` directly.
#[inline]
pub unsafe fn r3_b_dsm_why() -> *const c_char {
    crate::r3_csys_ffi::shm_dsmreg::sift_dsm_why()
}

#[inline]
pub unsafe fn r3_b_rel_indrelid(index: *const c_void) -> u32 {
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_rel_indrelid(index.cast_mut()) }
}
