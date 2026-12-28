use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::ffi::CRelFileLocator;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
/// C-ABI mirror of `SiftWideMemo` in `src/bm25/wmemo.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftWideMemo {
    pub df_blend: f64,
    pub nterms: u64,
    pub theta: f32,
    pub k: i64,
}
struct MemoEntry {
    used: u64,
    bytes: usize,
    memo: SiftWideMemo,
    all_mb: Box<[u8]>,
    name: Box<[u8]>,
}
struct MemoCache {
    by_hash: HashMap<u64, MemoEntry>,
    total_bytes: usize,
}
impl MemoCache {
    fn new() -> Self {
        Self {
            by_hash: HashMap::new(),
            total_bytes: 0,
        }
    }
    fn oldest_tick(&self) -> u64 {
        self.by_hash
            .values()
            .map(|e| e.used)
            .min()
            .unwrap_or(u64::MAX)
    }
    fn evict_one(&mut self) -> bool {
        let Some((&victim, _)) = self.by_hash.iter().min_by_key(|(_, e)| e.used) else {
            return false;
        };
        if let Some(removed) = self.by_hash.remove(&victim) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            true
        } else {
            false
        }
    }
    fn evict_all(&mut self) {
        self.by_hash.clear();
        self.total_bytes = 0;
    }
    fn ensure_room(&mut self, limit_bytes: usize, need: usize, stress: bool) -> bool {
        if limit_bytes == 0 || need > limit_bytes {
            return false;
        }
        if stress {
            self.evict_all();
        }
        while self.total_bytes.saturating_add(need) > limit_bytes {
            if !self.evict_one() {
                return false;
            }
        }
        true
    }
}
static WMEMO: LazyLock<Mutex<MemoCache>> = LazyLock::new(|| Mutex::new(MemoCache::new()));
#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}
pub extern "C" fn sift_rs_wmemo_oldest(_ctx: *mut c_void) -> u64 {
    match WMEMO.lock() {
        Ok(g) => g.oldest_tick(),
        Err(e) => e.into_inner().oldest_tick(),
    }
}
pub extern "C" fn sift_rs_wmemo_evict_one(_ctx: *mut c_void) -> bool {
    match WMEMO.lock() {
        Ok(mut g) => g.evict_one(),
        Err(e) => e.into_inner().evict_one(),
    }
}
pub extern "C" fn sift_rs_wmemo_evict_all(_ctx: *mut c_void) {
    match WMEMO.lock() {
        Ok(mut g) => g.evict_all(),
        Err(e) => e.into_inner().evict_all(),
    }
}
pub extern "C" fn sift_rs_wmemo_bytes(_ctx: *mut c_void) -> usize {
    match WMEMO.lock() {
        Ok(g) => g.total_bytes,
        Err(e) => e.into_inner().total_bytes,
    }
}
pub unsafe fn sift_rs_wmemo_find(
    name: &[u8],

    nsegs: usize,
    out: *mut SiftWideMemo,
    all_mb: *mut u8,
    tick: u64,
) -> bool {
    unsafe {
        let key = name;
        let h = fnv1a_64(key);
        let mut cache = match WMEMO.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let Some(e) = cache.by_hash.get_mut(&h) else {
            return false;
        };
        if e.name.as_ref() != key || e.all_mb.len() != nsegs {
            return false;
        }
        e.used = tick;
        *out = e.memo;
        if nsegs > 0 {
            ptr::copy_nonoverlapping(e.all_mb.as_ptr(), all_mb, nsegs);
        }
        true
    }
}
pub fn sift_rs_wmemo_check(name: &[u8], lim: u64) -> bool {
    let key = name;
    let h = fnv1a_64(key);
    let cache = match WMEMO.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    cache
        .by_hash
        .get(&h)
        .is_some_and(|e| e.name.as_ref() == key && e.memo.nterms > lim)
}
#[derive(Debug)]
pub struct SiftRsWmemoStoreArgs {
    pub name: *const u8,
    pub len: usize,
    pub df_blend: f64,
    pub all_mb: *const u8,
    pub nsegs: usize,
    pub nterms: u64,
    pub limit_bytes: usize,
    pub tick: u64,
    pub stress: bool,
}
pub unsafe fn sift_rs_wmemo_store(
    SiftRsWmemoStoreArgs {
        name,
        len,
        df_blend,
        all_mb,
        nsegs,
        nterms,
        limit_bytes,
        tick,
        stress,
    }: SiftRsWmemoStoreArgs,
) {
    let (key, mb) = unsafe {
        (
            slice::from_raw_parts(name, len),
            slice::from_raw_parts(all_mb, nsegs),
        )
    };
    let h = fnv1a_64(key);
    let entry_bytes = core::mem::size_of::<MemoEntry>() + nsegs + len;
    let mut cache = match WMEMO.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some(old) = cache.by_hash.remove(&h) {
        cache.total_bytes = cache.total_bytes.saturating_sub(old.bytes);
    }
    if !cache.ensure_room(limit_bytes, entry_bytes, stress) {
        return;
    }
    cache.by_hash.insert(
        h,
        MemoEntry {
            used: tick,
            bytes: entry_bytes,
            memo: SiftWideMemo {
                df_blend,
                nterms,
                theta: f32::NEG_INFINITY,
                k: 0,
            },
            all_mb: mb.to_vec().into_boxed_slice(),
            name: key.to_vec().into_boxed_slice(),
        },
    );
    cache.total_bytes += entry_bytes;
}
pub fn sift_rs_wmemo_hint(name: &[u8], k: i64, theta: f32) {
    let key = name;
    let h = fnv1a_64(key);
    let mut cache = match WMEMO.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some(e) = cache.by_hash.get_mut(&h)
        && e.name.as_ref() == key
    {
        e.memo.k = k;
        e.memo.theta = theta;
    }
}
pub unsafe fn sift_wide_memo_drop_file(loc: *const CRelFileLocator) {
    let loc_val = unsafe { *loc };
    let loc_bytes: [u8; 12] = [
        loc_val.spc_oid.to_ne_bytes()[0],
        loc_val.spc_oid.to_ne_bytes()[1],
        loc_val.spc_oid.to_ne_bytes()[2],
        loc_val.spc_oid.to_ne_bytes()[3],
        loc_val.db_oid.to_ne_bytes()[0],
        loc_val.db_oid.to_ne_bytes()[1],
        loc_val.db_oid.to_ne_bytes()[2],
        loc_val.db_oid.to_ne_bytes()[3],
        loc_val.rel_number.to_ne_bytes()[0],
        loc_val.rel_number.to_ne_bytes()[1],
        loc_val.rel_number.to_ne_bytes()[2],
        loc_val.rel_number.to_ne_bytes()[3],
    ];
    let mut cache = match WMEMO.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let mut freed = 0usize;
    cache.by_hash.retain(|_, v| {
        if v.name.len() >= 12 && v.name[..12] == loc_bytes {
            freed += v.bytes;
            false
        } else {
            true
        }
    });
    cache.total_bytes = cache.total_bytes.saturating_sub(freed);
}
