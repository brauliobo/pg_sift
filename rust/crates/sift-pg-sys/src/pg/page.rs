use super::{
    BLCKSZ, BlockIdData, BlockNumber, Buffer, BufferBlocks, FirstOffsetNumber, ItemId, ItemIdData, ItemPointerData,
    LocalBufferBlockPointers, OffsetNumber, Page, PageHeaderData,
};
use core::ffi::{c_char, c_void};
use core::mem::offset_of;
use sift_abi::ffi::CItemPointerData;

pub const SizeOfPageHeaderData: usize = offset_of!(PageHeaderData, pd_linp);

#[inline(always)]
const fn BufferIsLocal(buffer: Buffer) -> bool {
    buffer < 0
}

/// # Safety
/// `buffer` must be a pinned buffer of this backend.
#[inline(always)]
pub unsafe fn BufferGetPage(buffer: Buffer) -> Page {
    // SAFETY: a pinned buffer number indexes the shared pool, or the local pool when it is negative.
    unsafe {
        if BufferIsLocal(buffer) {
            LocalBufferBlockPointers.add((-buffer - 1) as usize).read().cast()
        } else {
            BufferBlocks.add((buffer - 1) as usize * BLCKSZ as usize).cast()
        }
    }
}

/// Read streams batch their reads only since 18.
#[cfg(feature = "pg17")]
pub const READ_STREAM_USE_BATCHING: i32 = 0;

/// The lock modes of a buffer, which are an enum of the server only since 19.
#[cfg(not(feature = "pg19"))]
#[repr(transparent)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BufferLockMode(pub i32);

#[cfg(not(feature = "pg19"))]
impl BufferLockMode {
    pub const BUFFER_LOCK_UNLOCK: Self = Self(super::BUFFER_LOCK_UNLOCK);
    pub const BUFFER_LOCK_SHARE: Self = Self(super::BUFFER_LOCK_SHARE);
    pub const BUFFER_LOCK_EXCLUSIVE: Self = Self(super::BUFFER_LOCK_EXCLUSIVE);
}

#[cfg(feature = "pg19")]
/// # Safety
/// `buffer` must be pinned by this backend. Can raise an error.
#[inline(always)]
pub unsafe fn LockBuffer(buffer: Buffer, mode: super::BufferLockMode) {
    // SAFETY: the caller pinned the buffer.
    unsafe {
        if mode == super::BufferLockMode::BUFFER_LOCK_UNLOCK {
            super::UnlockBuffer(buffer);
        } else {
            super::LockBufferInternal(buffer, mode);
        }
    }
}

/// # Safety
/// `relation` must be open. Can raise an error.
#[inline(always)]
pub unsafe fn RelationGetNumberOfBlocks(relation: super::Relation) -> BlockNumber {
    // SAFETY: the caller holds the relation open.
    unsafe { super::RelationGetNumberOfBlocksInFork(relation, super::ForkNumber::MAIN_FORKNUM) }
}

#[inline(always)]
const fn BlockIdSet(id: &mut BlockIdData, block: BlockNumber) {
    id.bi_hi = (block >> 16) as u16;
    id.bi_lo = block as u16;
}

impl From<ItemPointerData> for CItemPointerData {
    #[inline]
    fn from(tid: ItemPointerData) -> Self {
        Self { bi_hi: tid.ip_blkid.bi_hi, bi_lo: tid.ip_blkid.bi_lo, ip_posid: tid.ip_posid }
    }
}

impl From<CItemPointerData> for ItemPointerData {
    #[inline]
    fn from(tid: CItemPointerData) -> Self {
        Self { ip_blkid: BlockIdData { bi_hi: tid.bi_hi, bi_lo: tid.bi_lo }, ip_posid: tid.ip_posid }
    }
}

#[inline(always)]
pub const fn ItemPointerSet(tid: &mut ItemPointerData, block: BlockNumber, offset: OffsetNumber) {
    BlockIdSet(&mut tid.ip_blkid, block);
    tid.ip_posid = offset;
}

macro_rules! page_reads {
    ($($name:ident -> $ty:ty: $page:ident => $value:expr;)*) => { $(
        /// # Safety
        /// The page must be readable for its whole header.
        #[inline(always)]
        pub unsafe fn $name(page: *const c_char) -> $ty {
            // SAFETY: the caller passes a readable page.
            let $page = unsafe { &*page.cast::<PageHeaderData>() };
            $value
        }
    )* };
}

page_reads! {
    PageGetMaxOffsetNumber -> OffsetNumber: page =>
        (usize::from(page.pd_lower).saturating_sub(SizeOfPageHeaderData) / size_of::<ItemIdData>()) as OffsetNumber;
}

/// # Safety
/// `offset` must be a line pointer inside the page.
#[inline(always)]
pub unsafe fn PageGetItemId(page: *mut c_char, offset: OffsetNumber) -> ItemId {
    // SAFETY: the line pointers follow the page header.
    unsafe {
        page.byte_add(SizeOfPageHeaderData)
            .cast::<ItemIdData>()
            .add(usize::from(offset - FirstOffsetNumber as OffsetNumber))
    }
}

/// # Safety
/// `item` must be a line pointer of this page with storage.
#[inline(always)]
pub unsafe fn PageGetItem(page: *mut c_char, item: *const ItemIdData) -> *mut c_void {
    // SAFETY: the line pointer holds an offset inside the page.
    unsafe { page.add((*item).lp_off() as usize).cast() }
}

macro_rules! item_reads {
    ($($name:ident -> $ty:ty: $item:ident => $value:expr;)*) => { $(
        #[inline(always)]
        pub fn $name($item: &ItemIdData) -> $ty { $value }
    )* };
}

item_reads! {
    ItemIdGetLength -> u32: item => item.lp_len();
    ItemIdIsNormal -> bool: item => item.lp_flags() == super::LP_NORMAL as u32;
}

unsafe extern "C-unwind" {
    pub fn pg_advisory_lock_int8(fcinfo: super::FunctionCallInfo) -> super::Datum;
    pub fn pg_advisory_unlock_int8(fcinfo: super::FunctionCallInfo) -> super::Datum;
}
