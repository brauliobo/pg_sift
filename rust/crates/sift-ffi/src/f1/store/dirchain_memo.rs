//! Live C-ABI cutover for `src/core/f1/dirchain/memo.c` (deleted).
//!
//! Per-backend LRU memo of whole directory chains, registered with PG's `sift_cache_*` budget.

use crate::f1::store::shims::{sift_f1c_dirchain_cache_register, sift_f1c_rel_locator};
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use std::collections::{HashMap, VecDeque};

use crate::f1::store::types::CSiftChainRef;
use crate::f1::store::types::CSiftDirInner;
use crate::f1::store::types::CSiftSegEntry;
use sift_abi::ffi::CRelFileLocator;

use crate::r3_core_ffi::cachebudget_evict::sift_cache_tick;

fn sift_cache_room(bytes: usize) -> bool {
    let mut ok = false;
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    // SAFETY: `ok` and `eb` are valid stack locals.
    let st = unsafe {
        crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_room(bytes, &mut ok, &mut eb)
    };
    st == sift_abi::SiftStatus::Ok && ok
}

pub(crate) struct MemoEntry {
    pub root: u32,
    pub version: u64,
    pub used: u64,
    pub segs: Vec<CSiftSegEntry>,
    pub nall: u32,
    pub inner: Vec<CSiftDirInner>,
    pub leaf: Vec<CSiftChainRef>,
    pub blocks: Vec<u32>,
}

#[derive(Default)]
struct DirChainMemoCache {
    registered: bool,
    map: HashMap<CRelFileLocator, MemoEntry>,
    lru: VecDeque<CRelFileLocator>,
}

thread_local! {
    static CHAIN_MEMO: RefCell<DirChainMemoCache> = RefCell::new(DirChainMemoCache::default());
}

pub(crate) fn rel_locator(index: *mut c_void) -> CRelFileLocator {
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `index->rd_locator`.
    unsafe { sift_f1c_rel_locator(index, &mut loc) };
    loc
}

fn memo_bytes(segs_len: usize, leaf_len: usize, inner_len: usize, blocks_len: usize) -> usize {
    segs_len * size_of::<CSiftSegEntry>()
        + leaf_len * size_of::<CSiftChainRef>()
        + inner_len * size_of::<CSiftDirInner>()
        + blocks_len * size_of::<u32>()
}

/// Callback for PG `SiftCacheKind.oldest` (`core_dirchain`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_dirchain_memo_oldest() -> u64 {
    CHAIN_MEMO.with(|cell| {
        let c = cell.borrow();
        c.lru
            .front()
            .and_then(|k| c.map.get(k))
            .map_or(u64::MAX, |e| e.used)
    })
}

/// Callback for PG `SiftCacheKind.evict` (`core_dirchain`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_dirchain_memo_evict() -> bool {
    CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        while let Some(k) = c.lru.pop_front() {
            if c.map.remove(&k).is_some() {
                return true;
            }
        }
        false
    })
}

/// Direct C export: `sift_dirchain_memo_drop`.
///
/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirchain_memo_drop(index: *mut c_void) {
    let loc = rel_locator(index);
    CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        if c.map.remove(&loc).is_some()
            && let Some(pos) = c.lru.iter().position(|k| *k == loc)
        {
            c.lru.remove(pos);
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn memo_keep(
    index: *mut c_void,
    root: u32,
    version: u64,
    segs: Vec<CSiftSegEntry>,
    nall: u32,
    inner: Vec<CSiftDirInner>,
    leaf: Vec<CSiftChainRef>,
    blocks: Vec<u32>,
) -> bool {
    let loc = rel_locator(index);
    // SAFETY: drops existing entry for `index`.
    unsafe { sift_dirchain_memo_drop(index) };
    let bytes = memo_bytes(segs.len(), leaf.len(), inner.len(), blocks.len());
    // SAFETY: checks backend cache room.
    if !sift_cache_room(bytes) {
        return false;
    }
    // SAFETY: reads backend cache tick.
    let tick = sift_cache_tick();
    let need_reg = CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        let first = !c.registered;
        c.registered = true;
        c.map.insert(
            loc,
            MemoEntry {
                root,
                version,
                used: tick,
                segs,
                nall,
                inner,
                leaf,
                blocks,
            },
        );
        c.lru.push_back(loc);
        first
    });
    if need_reg {
        // SAFETY: registers `core_dirchain` cache kind with PG cache budget.
        unsafe { sift_f1c_dirchain_cache_register() };
    }
    true
}

fn memo_lookup<T>(
    index: *mut c_void,
    root: u32,
    version: u64,
    project: impl FnOnce(&MemoEntry) -> T,
) -> Option<T> {
    let loc = rel_locator(index);
    CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        let res = {
            let e = c.map.get_mut(&loc)?;
            if e.root != root || e.version != version {
                return None;
            }
            // SAFETY: reads backend cache tick.
            e.used = sift_cache_tick();
            project(e)
        };
        if let Some(pos) = c.lru.iter().position(|k| *k == loc) {
            c.lru.remove(pos);
        }
        c.lru.push_back(loc);
        Some(res)
    })
}

pub(crate) fn memo_find_ptrs(
    index: *mut c_void,
    root: u32,
    version: u64,
) -> Option<(*const CSiftSegEntry, i32, *const u32, i32)> {
    memo_lookup(index, root, version, |e| {
        (
            e.segs.as_ptr(),
            e.segs.len() as i32,
            e.blocks.as_ptr(),
            e.blocks.len() as i32,
        )
    })
}

#[allow(clippy::type_complexity)]
pub(crate) fn memo_find_clone(
    index: *mut c_void,
    root: u32,
    version: u64,
) -> Option<(
    Vec<CSiftSegEntry>,
    u32,
    Vec<CSiftDirInner>,
    Vec<CSiftChainRef>,
    Vec<u32>,
)> {
    memo_lookup(index, root, version, |e| {
        (
            e.segs.clone(),
            e.nall,
            e.inner.clone(),
            e.leaf.clone(),
            e.blocks.clone(),
        )
    })
}
