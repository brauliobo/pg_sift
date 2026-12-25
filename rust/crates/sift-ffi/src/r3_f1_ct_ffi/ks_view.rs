//! Live C-ABI cutover for `src/col/keystore/view.c` (deleted).
//!
//! Manages per-backend `KeyStoreView` run pinning and LRU cache eviction
//! integrated with PostgreSQL's `sift_cache_*` budget manager.

pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_cache_adopt;
use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use std::collections::{HashMap, VecDeque};

use sift_abi::HostMemCtx;
use sift_keystore::view::RunKey;

use crate::r3_f1_ct_ffi::CSiftSegEntry;

use crate::r3_core_ffi::cachebudget_evict::sift_cache_tick;

fn sift_cache_commit() -> bool {
    let mut ok = false;
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    // SAFETY: `ok` and `eb` are valid stack locals.
    let st =
        unsafe { crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_commit(&mut ok, &mut eb) };
    st == sift_abi::SiftStatus::Ok && ok
}

unsafe fn sift_cache_adopt_in(mcxt: *mut HostMemCtx, parent: *mut HostMemCtx) {
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    // SAFETY: caller upholds `sift_rs_r3_cache_adopt_in` pointer contract.
    let _ = unsafe {
        crate::r3_core_ffi::cachebudget_ops::sift_rs_r3_cache_adopt_in(
            mcxt.cast(),
            parent.cast(),
            &mut eb,
        )
    };
}

#[inline]
unsafe fn sift_cache_delete_context(mcxt: *mut HostMemCtx) {
    unsafe { crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context(mcxt.cast()) }
}

unsafe extern "C" {
    fn sift_ks_cache_register();
    fn sift_ks_visit(which: i32);
}

pub(crate) const KS_VISIT_KVIEW_PUT: i32 = 0;
pub(crate) const KS_VISIT_REFRESH_RUNS: i32 = 1;
pub(crate) const KS_VISIT_MERGE_CURRENT: i32 = 2;
pub(crate) const KS_VISIT_MERGE_RUNS: i32 = 3;
pub(crate) const KS_VISIT_WORD_CODES: i32 = 4;

/// Backend-cached decoded run (`SiftCDict *`) plus optional member-hash table.
#[derive(Debug)]
pub(crate) struct CachedRunEntry {
    pub dict: *mut c_void,
    pub dict_mcxt: *mut HostMemCtx,
    pub words: *mut u32,
    pub bits: i32,
    pub pins: i32,
    pub used: u64,
}

#[derive(Default)]
struct GlobalRunCache {
    registered: bool,
    entries: HashMap<RunKey, CachedRunEntry>,
    idle: VecDeque<RunKey>,
}

thread_local! {
    static RUN_CACHE: RefCell<GlobalRunCache> = RefCell::new(GlobalRunCache::default());
}

/// Live per-handle keystore view (`SiftKeyStore` backing state).
#[derive(Debug)]
pub struct RsKeyStore {
    pub rel: *mut c_void,
    pub view_cx: *mut HostMemCtx,
    pub epoch: u64,
    pub runs: Vec<CSiftSegEntry>,
    pub has_runs: bool,
    pub version: u32,
    pub total: u64,
    pub pin: Option<RunKey>,
    pub local_dict: *mut c_void,
    pub local_mcxt: *mut HostMemCtx,
    pub local_gen: u64,
    pub closed: bool,
}

impl RsKeyStore {
    pub fn new(rel: *mut c_void, view_cx: *mut HostMemCtx, epoch: u64) -> Self {
        Self {
            rel,
            view_cx,
            epoch,
            runs: Vec::new(),
            has_runs: false,
            version: 0,
            total: 0,
            pin: None,
            local_dict: ptr::null_mut(),
            local_mcxt: ptr::null_mut(),
            local_gen: 0,
            closed: false,
        }
    }

    pub fn unpin(&mut self) {
        if let Some(key) = self.pin.take() {
            RUN_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                if let Some(entry) = cache.entries.get_mut(&key) {
                    entry.pins -= 1;
                    if entry.pins == 0 {
                        entry.used = sift_cache_tick();
                        cache.idle.push_back(key);
                    }
                }
            });
        }
    }

    pub fn get_cached(&mut self, key: RunKey) -> *mut c_void {
        if self.pin == Some(key) {
            return RUN_CACHE.with(|cell| {
                cell.borrow()
                    .entries
                    .get(&key)
                    .map_or(ptr::null_mut(), |e| e.dict)
            });
        }
        self.unpin();
        if !self.local_dict.is_null() {
            if self.local_gen == key.generation {
                return self.local_dict;
            }
            // SAFETY: deletes previous uncached local run context.
            unsafe { sift_cache_delete_context(self.local_mcxt) };
            self.local_dict = ptr::null_mut();
            self.local_mcxt = ptr::null_mut();
        }
        let dict = RUN_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            let entry = cache.entries.get_mut(&key)?;
            let was_idle = entry.pins == 0;
            entry.pins += 1;
            let d = entry.dict;
            if was_idle && let Some(pos) = cache.idle.iter().position(|k| *k == key) {
                cache.idle.remove(pos);
            }
            Some(d)
        });
        if let Some(d) = dict {
            self.pin = Some(key);
            return d;
        }
        ptr::null_mut()
    }

    /// # Safety
    /// `dict` and `dict_mcxt` must be valid PG pointers from `sift_ks_read_run_try`.
    pub(crate) unsafe fn put_cached(
        &mut self,
        key: RunKey,
        dict: *mut c_void,
        dict_mcxt: *mut HostMemCtx,
        admitted: bool,
    ) {
        // SAFETY: updates backend visit counter.
        unsafe { sift_ks_visit(KS_VISIT_KVIEW_PUT) };
        if admitted {
            let need_register = RUN_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                let first = !cache.registered;
                cache.registered = true;
                cache.entries.insert(
                    key,
                    CachedRunEntry {
                        dict,
                        dict_mcxt,
                        words: ptr::null_mut(),
                        bits: 0,
                        pins: 1,
                        used: 0,
                    },
                );
                first
            });
            if need_register {
                // SAFETY: registers the keystore view cache kind once per backend.
                unsafe { sift_ks_cache_register() };
            }
            self.pin = Some(key);
            // SAFETY: adopts `dict_mcxt` into the backend cache root and commits budget.
            unsafe { sift_cache_adopt(dict_mcxt.cast()) };
            // SAFETY: checks whether budget commit succeeded.
            if sift_cache_commit() {
                return;
            }
            self.pin = None;
            RUN_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                cache.entries.remove(&key);
                if let Some(pos) = cache.idle.iter().position(|k| *k == key) {
                    cache.idle.remove(pos);
                }
            });
            // SAFETY: falls back to owning `dict_mcxt` under the view context.
            unsafe { sift_cache_adopt_in(dict_mcxt, self.view_cx) };
        }
        self.local_dict = dict;
        self.local_mcxt = dict_mcxt;
        self.local_gen = key.generation;
    }

    pub fn pinned_words(&self) -> Option<(*mut u32, i32)> {
        let key = self.pin?;
        RUN_CACHE.with(|cell| {
            let cache = cell.borrow();
            let e = cache.entries.get(&key)?;
            Some((e.words, e.bits))
        })
    }

    pub fn set_pinned_words(&self, words: *mut u32, bits: i32) {
        if let Some(key) = self.pin {
            RUN_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                if let Some(e) = cache.entries.get_mut(&key) {
                    e.words = words;
                    e.bits = bits;
                }
            });
        }
    }
}

/// Callback invoked by PG `SiftCacheKind.oldest` to query the oldest idle cached run tick.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_ks_cache_oldest() -> u64 {
    RUN_CACHE.with(|cell| {
        let cache = cell.borrow();
        cache
            .idle
            .front()
            .and_then(|k| cache.entries.get(k))
            .map_or(u64::MAX, |e| e.used)
    })
}

/// Callback invoked by PG `SiftCacheKind.evict` to evict the oldest idle cached run.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_ks_cache_evict() -> bool {
    let victim = RUN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        while let Some(key) = cache.idle.pop_front() {
            if let Some(entry) = cache.entries.remove(&key) {
                return Some(entry.dict_mcxt);
            }
        }
        None
    });
    if let Some(mcxt) = victim {
        // SAFETY: evicts and deletes the cached run's `MemoryContext`.
        unsafe { sift_cache_delete_context(mcxt) };
        true
    } else {
        false
    }
}

/// MemoryContext reset/delete callback for `RsKeyStore` (unpins cached run and drops Box).
///
/// # Safety
/// `ptr` must be a valid `*mut RsKeyStore` registered via `sift_rs_own`.
pub(crate) unsafe extern "C" fn sift_rs_ks_view_drop(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: `ptr` was created with `Box::into_raw` and owned by the view MemoryContext.
    let mut ks = unsafe { Box::from_raw(ptr.cast::<RsKeyStore>()) };
    ks.unpin();
}
