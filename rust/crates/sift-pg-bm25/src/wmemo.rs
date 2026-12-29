use crate::lru_cache::{LruByteCache, LruEntry, lock_unpoison};
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_bm25::varint::fnv1a_64;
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
impl LruEntry for MemoEntry {
    fn used(&self) -> u64 {
        self.used
    }
    fn bytes(&self) -> usize {
        self.bytes
    }
}
type MemoCache = LruByteCache<u64, MemoEntry>;
static WMEMO: LazyLock<Mutex<MemoCache>> = LazyLock::new(|| Mutex::new(MemoCache::new()));
pub extern "C" fn sift_rs_wmemo_oldest(_ctx: *mut c_void) -> u64 {
    lock_unpoison(&WMEMO).oldest_tick()
}
pub extern "C" fn sift_rs_wmemo_evict_one(_ctx: *mut c_void) -> bool {
    lock_unpoison(&WMEMO).evict_one()
}
pub extern "C" fn sift_rs_wmemo_evict_all(_ctx: *mut c_void) {
    lock_unpoison(&WMEMO).evict_all()
}
pub extern "C" fn sift_rs_wmemo_bytes(_ctx: *mut c_void) -> usize {
    lock_unpoison(&WMEMO).total_bytes
}
pub unsafe fn sift_rs_wmemo_find(
    name: &[u8],

    nsegs: usize,
    out: *mut SiftWideMemo,
    all_mb: *mut u8,
    tick: u64,
) -> bool {
    unsafe {
        let h = fnv1a_64(name);
        let mut cache = lock_unpoison(&WMEMO);
        let Some(e) = cache.map.get_mut(&h) else {
            return false;
        };
        if e.name.as_ref() != name || e.all_mb.len() != nsegs {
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
    let h = fnv1a_64(name);
    lock_unpoison(&WMEMO)
        .map
        .get(&h)
        .is_some_and(|e| e.name.as_ref() == name && e.memo.nterms > lim)
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_wmemo_store(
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
    let (key, mb) = unsafe {
        (
            sift_pg_base::guard::opt_slice(name, len),
            sift_pg_base::guard::opt_slice(all_mb, nsegs),
        )
    };
    let h = fnv1a_64(key);
    let entry_bytes = core::mem::size_of::<MemoEntry>() + nsegs + len;
    let mut cache = lock_unpoison(&WMEMO);
    cache.remove_entry(&h);
    if !cache.ensure_room(limit_bytes, entry_bytes, stress) {
        return;
    }
    cache.map.insert(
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
    let h = fnv1a_64(name);
    let mut cache = lock_unpoison(&WMEMO);
    if let Some(e) = cache.map.get_mut(&h)
        && e.name.as_ref() == name
    {
        e.memo.k = k;
        e.memo.theta = theta;
    }
}
pub unsafe fn sift_wide_memo_drop_file(loc: *const CRelFileLocator) {
    let loc_val = unsafe { *loc };
    let mut loc_bytes = [0u8; 12];
    loc_bytes[0..4].copy_from_slice(&loc_val.spc_oid.to_ne_bytes());
    loc_bytes[4..8].copy_from_slice(&loc_val.db_oid.to_ne_bytes());
    loc_bytes[8..12].copy_from_slice(&loc_val.rel_number.to_ne_bytes());
    lock_unpoison(&WMEMO).retain_entries(|_, v| !(v.name.len() >= 12 && v.name[..12] == loc_bytes));
}
