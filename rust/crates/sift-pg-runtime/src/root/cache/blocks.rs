use super::lru::*;
use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::col::compress::decode_zstd;
use crate::crt::cachebudget::CCacheKind;
use crate::crt::host::cache_prog::{sift_cache_commit, sift_cache_free, sift_cache_room};
use crate::crt::memtrack::sift_mem_raw_bytes;
use crate::root::host_alloc_in;
use core::cell::{Cell, UnsafeCell};
use core::ffi::c_void;
use core::mem::offset_of;
use core::{ptr, slice};
use sift_simd::agg::crc32c;

#[repr(C)]
struct BlockKey {
    crc: u64,
    compressed: usize,
    raw: usize,
}

#[repr(C)]
struct Block {
    key: BlockKey,
    node: SiftCacheLruNode,
    data: *mut u8,
}

unsafe extern "C" fn drop_block(entry: *mut c_void) {
    // SAFETY: the LRU owns one allocation per block.
    unsafe {
        let block = &*entry.cast::<Block>();
        BYTES.set(BYTES.get() - block.key.bytes());
        sift_cache_free(block.data.cast());
    }
}

impl BlockKey {
    fn bytes(&self) -> usize {
        size_of::<Block>() + self.compressed + self.raw
    }
}

thread_local! {
    static BYTES: Cell<usize> = const { Cell::new(0) };
    static BLOCKS: UnsafeCell<SiftCacheLru> = const { UnsafeCell::new(SiftCacheLru {
        name: c"sift cache zstd blocks".as_ptr(),
        htab_name: ptr::null(),
        keysize: size_of::<BlockKey>(),
        entrysize: size_of::<Block>(),
        node_off: offset_of!(Block, node),
        drop_fn: Some(drop_block),
        hold_in_xact: false,
        kind: ptr::null(),
        cx: ptr::null_mut(),
        htab: ptr::null_mut(),
        lru: DListHead { head: DListNode { prev: ptr::null_mut(), next: ptr::null_mut() } },
    }) };
    static KIND: CCacheKind = CCacheKind {
        name: c"zstd_blocks".as_ptr(),
        oldest: Some(sift_cache_lru_oldest),
        evict_one: Some(sift_cache_lru_evict),
        evict_all: Some(sift_cache_lru_clear),
        counts: ptr::null_mut(),
        bytes: None,
        ctx: BLOCKS.with(|blocks| blocks.get().cast()),
    };
}

/// # Safety
/// Called on the backend thread with a live decoder and writable raw destination.
pub unsafe fn decode_zstd_block(dctx: *mut c_void, src: &[u8], dst: *mut u8, len: usize) -> bool {
    if len == 0
        || !crate::crt::host::cache_prog::pg_cache_ready()
        || unsafe { sift_pg_base::pg::externs::sift_in_vacuum() }
    {
        return unsafe { decode_zstd(dctx, src, dst, len) };
    }
    let key = BlockKey {
        crc: u64::from(crc32c(src)),
        compressed: src.len(),
        raw: len,
    };
    let lru = BLOCKS.with(UnsafeCell::get);
    // SAFETY: keys include both lengths. A hit owns the compressed bytes followed by the raw block.
    unsafe {
        let hit = sift_cache_lru_find(lru, (&raw const key).cast()).cast::<Block>();
        if !hit.is_null() && slice::from_raw_parts((*hit).data, src.len()) == src {
            ptr::copy_nonoverlapping((*hit).data.add(src.len()), dst, len);
            sift_cache_lru_touch(lru, hit.cast());
            return true;
        }
        if !decode_zstd(dctx, src, dst, len) {
            return false;
        }
        let bytes = src.len() + len;
        let budget = sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM);
        if key.bytes() > budget {
            return true;
        }
        while BYTES.get() + key.bytes() > budget {
            sift_cache_lru_evict(lru.cast());
        }
        if !sift_cache_room(key.bytes()) {
            return true;
        }
        if (*lru).kind.is_null() {
            (*lru).kind = KIND.with(|kind| ptr::from_ref(kind).cast());
        }
        let cx = sift_cache_lru_context(lru);
        if cx.is_null() {
            return true;
        }
        let data = host_alloc_in(cx, bytes, 8, false).cast::<u8>();
        if data.is_null() {
            return true;
        }
        let entry = sift_cache_lru_enter(lru, (&raw const key).cast()).cast::<Block>();
        if entry.is_null() {
            sift_cache_free(data.cast());
            return true;
        }
        ptr::copy_nonoverlapping(src.as_ptr(), data, src.len());
        ptr::copy_nonoverlapping(dst, data.add(src.len()), len);
        (*entry).data = data;
        BYTES.set(BYTES.get() + key.bytes());
        if !sift_cache_commit() {
            sift_cache_lru_remove(lru, entry.cast());
        } else {
            // Admit scans at the cold end. Only a second access promotes a block.
            let node = &raw mut (*entry).node.lru;
            dlist_delete(node);
            let head = &raw mut (*lru).lru.head;
            (*node).next = (*head).next;
            (*node).prev = head;
            (*(*head).next).prev = node;
            (*head).next = node;
            (*entry).node.used = 0;
        }
    }
    true
}
