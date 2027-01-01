use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftColValueC;
use core::ffi::c_int;
use core::ptr::{self, NonNull};
use sift_abi::bytes::PageBytes;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{BLCKSZ, INVALID_XID};
use sift_abi::varint::get_varint_upto;
use sift_abi::{HostMemCtx, HostRel};
use sift_f1_store::lane::LaneCursor;
use sift_host::SiftError;
use sift_page::page::page_used;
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
pub use crate::consts::SIFT_COL_FORMAT_KINDS;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub const SIFT_COL_FORMAT_REFBUF: u16 = 44;
pub(crate) use crate::store::ops::SIFT_COL_FORMAT_WBUFKEY;
pub const SIFT_COLR_DELETED: u16 = 0x0001;
pub const SIFT_COLR_CONT: u16 = 0x0002;
pub const SIFT_COLR_XMIN: u16 = 0x0004;
pub const SIFT_COLR_REF: u16 = 0x0008;
pub const COLV_NULL: u8 = 0x01;
pub const COLV_OVERFLOW: u8 = 0x02;
pub const COLV_TAG_SHIFT: u32 = 4;
pub const SIFT_COL_MAX_VALUE: u64 = 1_073_741_823;
pub(crate) use crate::bm25::consts::SIFT_WBUFPAGE_SPANS;
pub(crate) use crate::dml::scan::reader::SIFT_COL_UNIT_MAX_ROWS;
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
    (if xmin != INVALID_XID { SIFT_COLR_XMIN } else { 0 }) | (if is_ref { SIFT_COLR_REF } else { 0 })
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
    blk >> crate::seg::SIFT_SB_SHIFT
}
#[inline]
pub const fn tid_valid(tid: CItemPointerData) -> bool {
    tid.ip_posid != 0
}
#[inline]
pub const fn tid_cmp(a: CItemPointerData, b: CItemPointerData) -> core::cmp::Ordering {
    let (ka, kb) = (key_from_tid(a), key_from_tid(b));
    if ka < kb {
        core::cmp::Ordering::Less
    } else if ka > kb {
        core::cmp::Ordering::Greater
    } else {
        core::cmp::Ordering::Equal
    }
}
#[inline]
pub const fn xid_advance(x: u32) -> u32 {
    let next = x.wrapping_add(1);
    if next < 3 { 3 } else { next }
}
pub use sift_abi::varint::unzigzag;
#[inline]
pub fn get_varint_slice(buf: &[u8]) -> Option<(&[u8], u64)> {
    get_varint_upto(buf, u64::BITS).map(|(x, n)| (&buf[n..], x))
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
#[derive(Copy, Clone, Debug, Default, Eq, Hash, PartialEq)]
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
const _: () = assert!(size_of::<SiftColRecHeadC>() == 12);
const _: () = assert!(size_of::<SiftLanePageHeadC>() == 8);
const _: () = assert!(size_of::<SiftColPageHeadC>() == 24);
const _: () = assert!(core::mem::offset_of!(SiftColPageHeadC, kmin) == 8);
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
pub use crate::table::col::gorder::StringInfoDataC;
pub use crate::table::col::live::SiftSegEntryC;
/// Safe cursor over the record payload region of one write-buffer page.
pub(crate) struct PageCursor<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) pos: usize,
}
impl<'a> PageCursor<'a> {
    pub(crate) fn new(page: &'a PageBytes, hs: usize) -> Self {
        let used = page_used(page).saturating_sub(hs);
        let start = SIFT_PAGE_DATA_OFFSET + hs;
        let end = (start + used).min(BLCKSZ);
        Self { bytes: &page[start..end], pos: 0 }
    }
    #[inline]
    pub(crate) fn used(&self) -> usize {
        self.bytes.len()
    }
    pub(crate) fn next_rec(&mut self) -> Result<(SiftColRecHeadC, &'a [u8], usize), SiftError> {
        let hsz = size_of::<SiftColRecHeadC>();
        if self.pos + hsz > self.bytes.len() {
            return Err(SiftError::corrupt_index(format!(
                "A record header at byte {} overruns the {} used bytes of a write buffer page.",
                self.pos,
                self.bytes.len()
            )));
        }
        let h = unsafe { ptr::read_unaligned(self.bytes.as_ptr().add(self.pos).cast::<SiftColRecHeadC>()) };
        let rlen = h.len as usize;
        let sz = recsize(rlen);
        if self.pos + sz > self.bytes.len() {
            return Err(SiftError::corrupt_index(format!(
                "A record of {sz} bytes at byte {} overruns the {} used bytes of a write buffer page.",
                self.pos,
                self.bytes.len()
            )));
        }
        let payload = &self.bytes[self.pos + hsz..self.pos + hsz + rlen];
        let at = self.pos;
        self.pos += sz;
        Ok((h, payload, at))
    }
}
/// Encapsulated write-buffer reader owning its page, decode, join, and ref buffers.
#[derive(Debug)]
pub struct SiftCWbufReaderC {
    pub(crate) index: NonNull<HostRel>,
    pub(crate) entry: SiftSegEntryC,
    schema: NonNull<SiftColSchema>,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) hs: usize,
    pub(crate) keys: Option<SiftCWbufKeysC>,
    pub(crate) prev_spans: bool,
    pub(crate) page_recs: u64,
    pub(crate) read_recs: u64,
    pub(crate) it: LaneCursor,
    pub(crate) skipped: bool,
    pub(crate) page: Box<PageBytes>,
    pub(crate) pos: usize,
    pub(crate) used: usize,
    pub(crate) pflags: u16,
    pub(crate) torn: bool,
    pub(crate) ref_rows: Vec<RefRowC>,
    pub(crate) refnext: usize,
    pub(crate) refready: bool,
    pub(crate) refpay: StringInfoDataC,
    pub(crate) joined: Vec<u8>,
    pub(crate) val: Vec<SiftColValueC>,
    pub(crate) elem: Vec<*mut SiftColValueC>,
    pub(crate) evals: Vec<SiftColValueC>,
}
impl Drop for SiftCWbufReaderC {
    fn drop(&mut self) {
        if !self.refpay.data.is_null() {
            unsafe { crate::common::pg_free(self.refpay.data) };
            self.refpay.data = ptr::null_mut();
        }
    }
}
impl SiftCWbufReaderC {
    #[inline]
    pub(crate) fn index(&self) -> &HostRel {
        unsafe { self.index.as_ref() }
    }
    #[inline]
    pub(crate) fn schema(&self) -> &SiftColSchema {
        unsafe { self.schema.as_ref() }
    }
    #[inline]
    pub(crate) fn new_boxed(
        index: &HostRel,
        entry: SiftSegEntryC,
        schema: &SiftColSchema,
        mcxt: Option<&HostMemCtx>,
    ) -> Box<Self> {
        let ncols = schema.ncols().max(1);
        Box::new(Self {
            index: NonNull::from(index),
            entry,
            schema: NonNull::from(schema),
            mcxt: mcxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr),
            hs: wbuf_hs(u16::from(entry.format)),
            keys: None,
            prev_spans: false,
            page_recs: 0,
            read_recs: 0,
            it: LaneCursor::new([sift_abi::pg::INVALID_BLOCK_NUMBER; SIFT_LANES]),
            skipped: false,
            page: Box::new([0u8; BLCKSZ]),
            pos: 0,
            used: 0,
            pflags: 0,
            torn: false,
            ref_rows: Vec::new(),
            refnext: 0,
            refready: false,
            refpay: StringInfoDataC { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0 },
            joined: Vec::new(),
            val: vec![sift_pg_base::zero::FromZeros::new_zeroed(); ncols],
            elem: vec![ptr::null_mut(); ncols],
            evals: Vec::new(),
        })
    }
}
/// Decoded raw record header paired with its borrowed payload slice.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct RawRec<'a> {
    pub(crate) tid: CItemPointerData,
    pub(crate) xmin: u32,
    pub(crate) payload: &'a [u8],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct WbufLaneC {
    pub blk: u32,
    pub pos: usize,
}
#[inline]
pub(crate) fn lane_page_head(page: &PageBytes) -> SiftLanePageHeadC {
    unsafe { ptr::read_unaligned(page[SIFT_PAGE_DATA_OFFSET..].as_ptr().cast::<SiftLanePageHeadC>()) }
}
#[inline]
pub(crate) fn col_page_head(page: &PageBytes) -> SiftColPageHeadC {
    unsafe { ptr::read_unaligned(page[SIFT_PAGE_DATA_OFFSET..].as_ptr().cast::<SiftColPageHeadC>()) }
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
pub(crate) use crate::leaf::write_buffer_hooks::{
    allocset_cache_try, arena_cv_broadcast, arena_cv_prepare, arena_cv_sleep_try, arena_gc_seal_try, arena_get_try,
    arena_register_exit, arena_seg_map_try, arena_seg_unmap, arena_slot_alive_try, arena_spin_acquire,
    arena_spin_release, cache_commit_try, cache_create_context_try, cache_register_lookup, cache_register_sets,
    cbatch_add_try, cbatch_create_try, cbatch_mark_dead_try, cbatch_reset_try, col_tag_valid, db_exists_try,
    def_has_kinds, flag_overflow_try, flag_ref_try, gen_context_create_try, invalidate_plans_try, lane_bulkdelete_try,
    lane_extents_try, lane_flag_sealed_try, lane_lock_tail_try, lane_npages_try, lane_refresh_try, lane_rotate_try,
    lane_seal_try, lane_verify_try, mcxt_mem_allocated, my_database_id, my_proc_number, page_lsn, pend_check_slots_try,
    pend_page_room, pend_write_batch_try, read_wbuf_page_try, ref_fetch_try, ref_rebuild_gate_try, rel_locator,
    rel_needs_wal, rel_schema_and_hint, rel_set_hint, rel_tablespace, rel_uses_local_bufs, relid_by_filenumber_try,
    reloid_exists_try, seal_limit_try, shm_log_grow_refused, ts_diff_exceeds, tuplesort_begin_try, tuplesort_end_try,
    tuplesort_get_try, tuplesort_put_try, tuplesort_rescan_try, tuplesort_sort_try, wbuf_key_leaf_pg, write_row_try,
};
pub use crate::store::eng_tbl::wbuf_xst_of;
