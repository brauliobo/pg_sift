use crate::host::sift_cache_tick;
use crate::store::shims::{sift_f1c_dirchain_cache_register, sift_f1c_rel_locator};
use crate::store::types::CSiftSegEntry;
use core::cell::RefCell;
use core::mem::size_of;
use sift_abi::ffi::CRelFileLocator;
use sift_f1_store::dirchain::{Chain, ChainRef, DirInner};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
fn sift_cache_room(bytes: usize) -> bool {
    let mut ok = false;
    let mut eb = sift_abi::SiftErrBuf::default();
    let st = unsafe { crate::host::sift_rs_r3_cache_room(bytes, &mut ok, &mut eb) };
    st == sift_abi::SiftStatus::Ok && ok
}
struct DirMemoEntry {
    root: u32,
    version: u64,
    used: u64,
    chain: Rc<Chain>,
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
pub(crate) fn rel_locator_ref(index: &sift_abi::HostRel) -> CRelFileLocator {
    let mut loc = CRelFileLocator::default();
    sift_f1c_rel_locator(index, &mut loc);
    loc
}
fn memo_bytes(segs_len: usize, leaf_len: usize, inner_len: usize, blocks_len: usize) -> usize {
    segs_len * size_of::<CSiftSegEntry>()
        + leaf_len * size_of::<ChainRef>()
        + inner_len * size_of::<DirInner>()
        + blocks_len * size_of::<u32>()
}
pub extern "C" fn sift_rs_f1_dirchain_memo_oldest() -> u64 {
    CHAIN_MEMO.with(|cell| {
        let c = cell.borrow();
        c.lru.front().and_then(|k| c.map.get(k)).map_or(u64::MAX, |e| e.used)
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
pub fn sift_dirchain_memo_drop(index: &sift_abi::HostRel) {
    let loc = rel_locator_ref(index);
    CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        if c.map.remove(&loc).is_some()
            && let Some(pos) = c.lru.iter().position(|k| *k == loc)
        {
            c.lru.remove(pos);
        }
    });
}

pub(crate) fn memo_keep(index: &sift_abi::HostRel, root: u32, version: u64, chain: Rc<Chain>) {
    let loc = rel_locator_ref(index);
    sift_dirchain_memo_drop(index);
    let bytes = memo_bytes(chain.segs.len(), chain.leaves.len(), chain.inner.len(), chain.blocks.len());
    if !sift_cache_room(bytes) {
        return;
    }
    let tick = sift_cache_tick();
    let need_reg = CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        let first = !c.registered;
        c.registered = true;
        c.map.insert(loc, DirMemoEntry { root, version, used: tick, chain });
        c.lru.push_back(loc);
        first
    });
    if need_reg {
        sift_f1c_dirchain_cache_register();
    }
}
pub(crate) fn memo_lookup(index: &sift_abi::HostRel, root: u32, version: u64) -> Option<Rc<Chain>> {
    let loc = rel_locator_ref(index);
    CHAIN_MEMO.with(|cell| {
        let mut c = cell.borrow_mut();
        let res = {
            let e = c.map.get_mut(&loc)?;
            if e.root != root || e.version != version {
                return None;
            }
            e.used = sift_cache_tick();
            Rc::clone(&e.chain)
        };
        if let Some(pos) = c.lru.iter().position(|k| *k == loc) {
            c.lru.remove(pos);
        }
        c.lru.push_back(loc);
        Some(res)
    })
}
