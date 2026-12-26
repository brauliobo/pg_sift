//! C-ABI FFI replacement for `src/bm25/wmemo.c` (per-backend LRU cache of wide-leaf
//! blended df, max bounds, and warm-start K-th score hints).

use sift_abi::ffi::CRelFileLocator;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use core::ffi::c_void;
use core::ptr;
use core::slice;

/// C-ABI mirror of `SiftWideMemo` in `src/bm25/wmemo.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// Cache-budget callback: returns oldest tick across wide-memo entries.
pub extern "C" fn sift_rs_wmemo_oldest(_ctx: *mut c_void) -> u64 {
    match WMEMO.lock() {
        Ok(g) => g.oldest_tick(),
        Err(e) => e.into_inner().oldest_tick(),
    }
}

/// Cache-budget callback: evicts least recently used wide-memo entry.
pub extern "C" fn sift_rs_wmemo_evict_one(_ctx: *mut c_void) -> bool {
    match WMEMO.lock() {
        Ok(mut g) => g.evict_one(),
        Err(e) => e.into_inner().evict_one(),
    }
}

/// Cache-budget callback: evicts all wide-memo entries.
pub extern "C" fn sift_rs_wmemo_evict_all(_ctx: *mut c_void) {
    match WMEMO.lock() {
        Ok(mut g) => g.evict_all(),
        Err(e) => e.into_inner().evict_all(),
    }
}

/// Cache-budget callback: reports tracked bytes in wide-memo cache.
pub extern "C" fn sift_rs_wmemo_bytes(_ctx: *mut c_void) -> usize {
    match WMEMO.lock() {
        Ok(g) => g.total_bytes,
        Err(e) => e.into_inner().total_bytes,
    }
}

/// Looks up a wide-memo entry by serialized `name[..len]`, copying `memo` and `all_mb[..nsegs]`.
///
/// # Safety
/// `name[..len]` must be readable; `out` and `all_mb[..nsegs]` must be writable.
pub unsafe extern "C" fn sift_rs_wmemo_find(
    name: *const u8,
    len: usize,
    nsegs: usize,
    out: *mut SiftWideMemo,
    all_mb: *mut u8,
    tick: u64,
) -> bool {
    // SAFETY: `name[..len]` is readable.
    let key = unsafe { slice::from_raw_parts(name, len) };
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
    // SAFETY: `out` and `all_mb[..nsegs]` are writable.
    unsafe {
        *out = e.memo;
        if nsegs > 0 {
            ptr::copy_nonoverlapping(e.all_mb.as_ptr(), all_mb, nsegs);
        }
    }
    true
}

/// Checks if a wide-memo entry exists with `nterms > lim`.
///
/// # Safety
/// `name[..len]` must be readable.
pub unsafe extern "C" fn sift_rs_wmemo_check(name: *const u8, len: usize, lim: u64) -> bool {
    // SAFETY: `name[..len]` is readable.
    let key = unsafe { slice::from_raw_parts(name, len) };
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

/// Inserts or replaces a wide-memo entry.
///
/// # Safety
/// `name[..len]` and `all_mb[..nsegs]` must be readable.
pub unsafe extern "C" fn sift_rs_wmemo_store(
    name: *const u8,
    len: usize,
    df_blend: f64,
    all_mb: *const u8,
    nsegs: usize,
    nterms: u64,
    limit_bytes: usize,
    tick: u64,
    stress: bool,
) {
    // SAFETY: `name[..len]` and `all_mb[..nsegs]` are readable.
    let key = unsafe { slice::from_raw_parts(name, len) };
    // SAFETY: `all_mb[..nsegs]` is readable.
    let mb = unsafe { slice::from_raw_parts(all_mb, nsegs) };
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

/// Updates `(k, theta)` hint on an existing wide-memo entry.
///
/// # Safety
/// `name[..len]` must be readable.
pub unsafe extern "C" fn sift_rs_wmemo_hint(name: *const u8, len: usize, k: i64, theta: f32) {
    // SAFETY: `name[..len]` is readable.
    let key = unsafe { slice::from_raw_parts(name, len) };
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

/// Drops all wide-memo entries belonging to index file `loc`.
///
/// # Safety
/// `loc` must point to a valid `CRelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_memo_drop_file(loc: *const CRelFileLocator) {
    // SAFETY: `loc` is valid.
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
