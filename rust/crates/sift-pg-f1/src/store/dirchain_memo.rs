use crate::host::sift_cache_tick;
use crate::store::shims::{sift_f1c_dirchain_cache_register, sift_f1c_rel_locator};
use crate::store::types::{CSiftChainRef, CSiftDirInner, CSiftSegEntry};
use core::cell::RefCell;
use core::mem::size_of;
use sift_abi::ffi::CRelFileLocator;
use std::collections::{HashMap, VecDeque};
fn sift_cache_room(bytes: usize) -> bool {
    let mut ok = false;
    let mut eb = sift_abi::SiftErrBuf::default();
    let st = unsafe { crate::host::sift_rs_r3_cache_room(bytes, &mut ok, &mut eb) };
    st == sift_abi::SiftStatus::Ok && ok
}
pub(crate) struct DirMemoEntry {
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
    map: HashMap<CRelFileLocator, DirMemoEntry>,
    lru: VecDeque<CRelFileLocator>,
}
sift_pg_base::pg_backend_local! {
    static CHAIN_MEMO: RefCell<DirChainMemoCache> = RefCell::new(DirChainMemoCache::default());
}
pub fn rel_locator(index: *mut sift_abi::HostRel) -> CRelFileLocator {
    let mut loc = CRelFileLocator::default();
    sift_f1c_rel_locator(index, &mut loc);
    loc
}
fn memo_bytes(segs_len: usize, leaf_len: usize, inner_len: usize, blocks_len: usize) -> usize {
    segs_len * size_of::<CSiftSegEntry>()
        + leaf_len * size_of::<CSiftChainRef>()
        + inner_len * size_of::<CSiftDirInner>()
        + blocks_len * size_of::<u32>()
}
pub extern "C" fn sift_rs_f1_dirchain_memo_oldest() -> u64 {
    CHAIN_MEMO.with(|cell| {
        let c = cell.borrow();
        c.lru
            .front()
            .and_then(|k| c.map.get(k))
            .map_or(u64::MAX, |e| e.used)
    })
}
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
pub fn sift_dirchain_memo_drop(index: *mut sift_abi::HostRel) {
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
pub(crate) struct MemoKeepArgs {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) root: u32,
    pub(crate) version: u64,
    pub(crate) segs: Vec<CSiftSegEntry>,
    pub(crate) nall: u32,
    pub(crate) inner: Vec<CSiftDirInner>,
    pub(crate) leaf: Vec<CSiftChainRef>,
    pub(crate) blocks: Vec<u32>,
}
pub(crate) fn memo_keep(
    MemoKeepArgs {
        index,
        root,
        version,
        segs,
        nall,
        inner,
        leaf,
        blocks,
    }: MemoKeepArgs,
) -> bool {
    let loc = rel_locator(index);
    sift_dirchain_memo_drop(index);
    let bytes = memo_bytes(segs.len(), leaf.len(), inner.len(), blocks.len());
    if !sift_cache_room(bytes) {
        return false;
    }
    let tick = sift_cache_tick();
    let need_reg = CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        let first = !c.registered;
        c.registered = true;
        c.map.insert(
            loc,
            DirMemoEntry {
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
        sift_f1c_dirchain_cache_register();
    }
    true
}
fn memo_lookup<T>(
    index: *mut sift_abi::HostRel,
    root: u32,
    version: u64,
    project: impl FnOnce(&DirMemoEntry) -> T,
) -> Option<T> {
    let loc = rel_locator(index);
    CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        let res = {
            let e = c.map.get_mut(&loc)?;
            if e.root != root || e.version != version {
                return None;
            }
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
    index: *mut sift_abi::HostRel,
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
pub(crate) fn memo_find_clone(
    index: *mut sift_abi::HostRel,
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
