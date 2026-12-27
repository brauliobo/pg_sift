//! Live C-ABI cutover for `src/col/f1/wbuf/*` (`wbuf.c`, `read.c`,
//! `ref.c`, `stream.c`, `lookup.c`, `pending.c`, `batches.c`, `arena.c`).

use core::ffi::{c_int, c_void};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_XID;

use sift_abi::{HostMemCtx, HostRel};

use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftColValueC;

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

pub use crate::abi::consts::{SIFT_LANES, SIFT_PAGE_DATA_OFFSET};
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;

pub use crate::consts::SIFT_COL_FORMAT_KINDS;
pub const SIFT_COL_FORMAT_REFBUF: u16 = 44;
pub(crate) use crate::store::store_ops::SIFT_COL_FORMAT_WBUFKEY;

pub const SIFT_COLR_DELETED: u16 = 0x0001;
pub const SIFT_COLR_CONT: u16 = 0x0002;
pub const SIFT_COLR_XMIN: u16 = 0x0004;
pub const SIFT_COLR_REF: u16 = 0x0008;

pub const COLV_NULL: u8 = 0x01;
pub const COLV_OVERFLOW: u8 = 0x02;
pub const COLV_TAG_SHIFT: u32 = 4;

pub const SIFT_COL_MAX_VALUE: u64 = 1_073_741_823;
pub(crate) use crate::dml::scan_reader::SIFT_COL_UNIT_MAX_ROWS;

pub(crate) use crate::bm25::consts::SIFT_WBUFPAGE_SPANS;
pub const SIFT_WBUFPAGE_KEYS: u16 = 8;
pub const SIFT_WBUFPAGE_KEYUNK: u16 = 16;
pub const SIFT_WBUFPAGE_LEAF_MASK: u16 = 0xFF00;
pub const SIFT_WBUFPAGE_LEAF_SHIFT: u32 = 8;

pub use crate::abi::consts_shared::SIFT_SEG_WBUF_OPEN;
pub(crate) use crate::bm25::consts::SIFT_SEG_WBUF_SEALED;

pub use crate::consts::{XST_ABORTED, XST_COMMITTED, XST_NONE, XST_OPEN};

pub const ARENA_NOT_STORED: c_int = 0;
pub const ARENA_STORED: c_int = 1;
pub const ARENA_FULL: c_int = 2;

pub const ARENA_REBUILD_OWN: c_int = 0;
pub const ARENA_REBUILD_WAITED: c_int = 1;
pub const ARENA_REBUILD_NO_SLOT: c_int = 2;
pub const ARENA_GONE: usize = u32::MAX as usize;

#[inline]
pub const fn wbuf_hs(format: u16) -> usize {
    if format >= SIFT_COL_FORMAT_WBUFKEY as u16 {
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

pub use sift_pg_col::host::types::{SiftCWbufHintC, SiftWbufSetStatsC};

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
    pub index: *mut HostRel,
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

pub use crate::table::col::live::SiftSegEntryC;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLaneIterC {
    pub index: *mut HostRel,
    pub entry: *const SiftSegEntryC,
    pub head: [u32; SIFT_LANES],
    pub lane: c_int,
    pub nextblk: u32,
    pub blk: u32,
    pub skip: Option<unsafe extern "C" fn(arg: *mut c_void, src: *mut u8) -> bool>,
    pub skip_arg: *mut c_void,
    pub skipped: bool,
}

pub use crate::table::col::gorder::StringInfoDataC;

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

pub use crate::store::eng_tbl::wbuf_xst_of;

pub(crate) use crate::leaf::write_buffer_hooks::{
    allocset_cache_try, arena_cv_broadcast, arena_cv_prepare, arena_cv_sleep_try,
    arena_gc_seal_try, arena_get_try, arena_register_exit, arena_seg_map_try, arena_seg_unmap,
    arena_slot_alive_try, arena_spin_acquire, arena_spin_release, cache_commit_try,
    cache_create_context_try, cache_register_lookup, cache_register_sets, cbatch_add_try,
    cbatch_create_try, cbatch_mark_dead_try, cbatch_reset_try, col_tag_valid, db_exists_try,
    def_has_kinds, flag_overflow_try, flag_ref_try, gen_context_create_try, invalidate_plans_try,
    lane_bulkdelete_try, lane_extents_try, lane_flag_sealed_try, lane_lock_tail_try,
    lane_npages_try, lane_refresh_try, lane_rotate_try, lane_seal_try, lane_verify_try,
    mcxt_mem_allocated, my_database_id, my_proc_number, page_lsn, pend_check_slots_try,
    pend_page_room, pend_write_batch_try, read_wbuf_page_try, ref_fetch_try, ref_rebuild_gate_try,
    rel_locator, rel_needs_wal, rel_schema_and_hint, rel_set_hint, rel_tablespace,
    rel_uses_local_bufs, relid_by_filenumber_try, reloid_exists_try, seal_limit_try,
    shm_log_grow_refused, ts_diff_exceeds, tuplesort_begin_try, tuplesort_end_try,
    tuplesort_get_try, tuplesort_put_try, tuplesort_rescan_try, tuplesort_sort_try,
    wbuf_key_leaf_pg, write_buffer_limit_kb, write_row_try,
};
