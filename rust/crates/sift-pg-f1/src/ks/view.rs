pub(crate) use crate::host::sift_cache_adopt;
use crate::host::sift_cache_tick;
use crate::store::types::CSiftSegEntry;
use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_keystore::view::RunKey;
use std::collections::{HashMap, VecDeque};
fn sift_cache_commit() -> bool {
    let mut ok = false;
    let mut eb = sift_abi::SiftErrBuf::default();
    let st = unsafe { crate::host::sift_rs_r3_cache_commit(&mut ok, &mut eb) };
    st == sift_abi::SiftStatus::Ok && ok
}
unsafe fn sift_cache_adopt_in(mcxt: *mut HostMemCtx, parent: *mut HostMemCtx) {
    let mut eb = sift_abi::SiftErrBuf::default();
    let _ = unsafe { crate::host::sift_rs_r3_cache_adopt_in(mcxt, parent, &mut eb) };
}
use crate::col::ks::{sift_ks_cache_register, sift_ks_visit};
use crate::host::sift_cache_delete_context;
pub(crate) const KS_VISIT_KVIEW_PUT: i32 = 0;
pub(crate) const KS_VISIT_REFRESH_RUNS: i32 = 1;
pub(crate) const KS_VISIT_MERGE_CURRENT: i32 = 2;
pub(crate) const KS_VISIT_MERGE_RUNS: i32 = 3;
pub(crate) const KS_VISIT_WORD_CODES: i32 = 4;
#[derive(Debug)]
struct CachedRunEntry {
    dict: *mut c_void,
    dict_mcxt: *mut HostMemCtx,
    words: *mut u32,
    bits: i32,
    pins: i32,
    used: u64,
}
#[derive(Default)]
struct GlobalRunCache {
    registered: bool,
    entries: HashMap<RunKey, CachedRunEntry>,
    idle: VecDeque<RunKey>,
}
sift_pg_base::pg_backend_local! {
    static RUN_CACHE: RefCell<GlobalRunCache> = RefCell::new(GlobalRunCache::default());
}
#[derive(Debug)]
pub(crate) struct RsKeyStore {
    rel: *mut HostRel,
    view_cx: *mut HostMemCtx,
    pub(super) epoch: u64,
    pub(super) runs: Vec<CSiftSegEntry>,
    pub(super) has_runs: bool,
    pub(super) version: u32,
    pub(super) total: u64,
    pin: Option<RunKey>,
    local_dict: *mut c_void,
    local_mcxt: *mut HostMemCtx,
    local_gen: u64,
}
impl RsKeyStore {
    /// Creates a keystore handle for an open relation and its view memory context.
    ///
    /// # Safety
    /// `rel` and `view_cx` must be non-null and remain alive for the lifetime of the `RsKeyStore`.
    pub(super) unsafe fn new(rel: &HostRel, view_cx: *mut HostMemCtx, epoch: u64) -> Self {
        Self {
            rel: rel.as_ptr(),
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
        }
    }
    #[inline]
    pub(super) fn rel(&self) -> &HostRel {
        // SAFETY: `RsKeyStore::new` guarantees `self.rel` is a live open relation.
        unsafe { &*self.rel }
    }
    #[inline]
    pub(super) fn view_cx(&self) -> *mut HostMemCtx {
        self.view_cx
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
            return RUN_CACHE.with(|cell| cell.borrow().entries.get(&key).map_or(ptr::null_mut(), |e| e.dict));
        }
        self.unpin();
        if !self.local_dict.is_null() {
            if self.local_gen == key.generation {
                return self.local_dict;
            }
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
    pub(crate) unsafe fn put_cached(&mut self, key: RunKey, dict: *mut c_void, dict_mcxt: &HostMemCtx, admitted: bool) {
        unsafe {
            sift_ks_visit(KS_VISIT_KVIEW_PUT);
            if admitted {
                let need_register = RUN_CACHE.with(|cell| {
                    let mut cache = cell.borrow_mut();
                    let first = !cache.registered;
                    cache.registered = true;
                    cache.entries.insert(
                        key,
                        CachedRunEntry {
                            dict,
                            dict_mcxt: dict_mcxt.as_ptr(),
                            words: ptr::null_mut(),
                            bits: 0,
                            pins: 1,
                            used: 0,
                        },
                    );
                    first
                });
                if need_register {
                    sift_ks_cache_register();
                }
                self.pin = Some(key);
                sift_cache_adopt(dict_mcxt.as_ptr());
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
                sift_cache_adopt_in(dict_mcxt.as_ptr(), self.view_cx);
            }
            self.local_dict = dict;
            self.local_mcxt = dict_mcxt.as_ptr();
            self.local_gen = key.generation;
        }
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
pub extern "C" fn sift_rs_ks_cache_oldest() -> u64 {
    RUN_CACHE.with(|cell| {
        let cache = cell.borrow();
        cache.idle.front().and_then(|k| cache.entries.get(k)).map_or(u64::MAX, |e| e.used)
    })
}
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
        unsafe { sift_cache_delete_context(mcxt) };
        true
    } else {
        false
    }
}
pub(crate) unsafe extern "C" fn sift_rs_ks_view_drop(ptr: *mut c_void) {
    let Some(mut ks) = (unsafe { sift_pg_base::guard::take_raw_box(ptr.cast::<RsKeyStore>()) }) else {
        return;
    };
    ks.unpin();
}
