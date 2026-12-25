//! Live Rust FFI implementation replacing `src/col/f2/scope/bridge_skip.c`.

use core::ffi::c_void;
use core::ptr;
use std::cell::RefCell;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::host_palloc;
use crate::ffi_guard;

/// Exact C ABI layout of `SiftBridgeUnnamed` (328 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBridgeUnnamed {
    pub desc: [u8; 312],
    pub part_id: u64,
    pub dead: *const c_void,
}

#[derive(Default)]
struct U64HashSet {
    keys: Vec<u64>,
    mask: usize,
    count: usize,
}

impl U64HashSet {
    #[inline]
    fn slot(key: u64, mask: usize) -> usize {
        ((key.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 32) as usize & mask
    }

    fn has(&self, key: u64) -> bool {
        if self.keys.is_empty() || key == 0 {
            return false;
        }
        let mut at = Self::slot(key, self.mask);
        while self.keys[at] != 0 {
            // SAFETY: increments optional testing probe counter.
            unsafe { sift_f2b_hook_meta_probe_step() };
            if self.keys[at] == key {
                return true;
            }
            at = (at + 1) & self.mask;
        }
        // SAFETY: increments optional testing probe counter.
        unsafe { sift_f2b_hook_meta_probe_step() };
        false
    }

    fn add(&mut self, key: u64) -> bool {
        if key == 0 {
            return false;
        }
        if self.keys.is_empty() || (self.count + 1) * 2 > self.mask + 1 {
            let old_cap = if self.keys.is_empty() {
                0
            } else {
                self.mask + 1
            };
            let new_cap = if old_cap == 0 { 16 } else { old_cap * 2 };
            let old_keys = core::mem::replace(&mut self.keys, vec![0u64; new_cap]);
            self.mask = new_cap - 1;
            for k in old_keys {
                if k != 0 {
                    let mut s = Self::slot(k, self.mask);
                    while self.keys[s] != 0 {
                        // SAFETY: increments optional testing probe counter.
                        unsafe { sift_f2b_hook_meta_probe_step() };
                        s = (s + 1) & self.mask;
                    }
                    // SAFETY: increments optional testing probe counter.
                    unsafe { sift_f2b_hook_meta_probe_step() };
                    self.keys[s] = k;
                }
            }
        }
        let mut at = Self::slot(key, self.mask);
        // SAFETY: increments optional testing probe counter.
        unsafe { sift_f2b_hook_meta_probe_step() };
        while self.keys[at] != 0 {
            // SAFETY: increments optional testing probe counter.
            unsafe { sift_f2b_hook_meta_probe_step() };
            if self.keys[at] == key {
                return false;
            }
            at = (at + 1) & self.mask;
        }
        self.keys[at] = key;
        self.count += 1;
        true
    }
}

struct BridgeSkipEntry {
    owner: usize,
    pinned: bool,
    pin_subxid: u32,
    pin_lock_rel: u64,
    repl_set: U64HashSet,
    unnamed_set: U64HashSet,
    unnamed: Vec<CSiftBridgeUnnamed>,
}

thread_local! {
    static SKIP_LIST: RefCell<Vec<BridgeSkipEntry>> = const { RefCell::new(Vec::new()) };
    static SKIP_CBS_REG: RefCell<bool> = const { RefCell::new(false) };
}

use super::dj_rt::sift_pg_bridge_pin_rel as sift_f2b_hook_bridge_pin_rel;
use super::dj_rt::sift_pg_bridge_register_cbs as sift_f2b_hook_bridge_register_cbs;
use super::dj_rt::sift_pg_bridge_register_mcxt as sift_f2b_hook_bridge_register_mcxt;
use super::dj_rt::sift_pg_bridge_unpin_lockrel as sift_f2b_hook_bridge_unpin_lockrel;
use super::dj_rt::sift_pg_meta_probe_step as sift_f2b_hook_meta_probe_step;

/// Called from PG XactCallback when a transaction ends.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_bridge_xact_end() {
    crate::ffi_catch_or!((), {
        SKIP_LIST.with(|cell| {
            if let Ok(mut list) = cell.try_borrow_mut() {
                for it in list.iter_mut() {
                    it.pinned = false;
                }
            }
        });
    });
}

/// Called from PG SubXactCallback on subtransaction abort/commit.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_bridge_subxact_end(
    is_abort: bool,
    is_commit: bool,
    my_subid: u32,
    parent_subid: u32,
) {
    crate::ffi_catch_or!((), {
        SKIP_LIST.with(|cell| {
            if let Ok(mut list) = cell.try_borrow_mut() {
                for it in list.iter_mut() {
                    if it.pinned && it.pin_subxid == my_subid {
                        if is_abort {
                            it.pinned = false;
                        } else if is_commit {
                            it.pin_subxid = parent_subid;
                        }
                    }
                }
            }
        });
    });
}

/// Called from PG MemoryContextCallback when an owner's context resets/deletes.
///
/// # Safety
/// `owner` is the opaque pointer originally registered.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_bridge_unlink(owner: *const c_void) {
    crate::ffi_catch_or!((), {
        let key = owner as usize;
        let unpin_lock = SKIP_LIST.with(|cell| {
            let Ok(mut list) = cell.try_borrow_mut() else {
                return None;
            };
            if let Some(pos) = list.iter().position(|e| e.owner == key) {
                let e = list.swap_remove(pos);
                if e.pinned { Some(e.pin_lock_rel) } else { None }
            } else {
                None
            }
        });
        if let Some(lr) = unpin_lock {
            // SAFETY: releases the vacuum read pin on `lr`.
            unsafe { sift_f2b_hook_bridge_unpin_lockrel(lr) };
        }
    });
}

fn ensure_entry(owner: *const c_void, cx: *mut c_void) -> Result<(), sift_host::SiftError> {
    let key = owner as usize;
    let exists = SKIP_LIST.with(|cell| cell.borrow().iter().any(|e| e.owner == key));
    if exists {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: registers PG MemoryContextCallback inside `SIFT_HOST_TRY`.
        unsafe { sift_f2b_hook_bridge_register_mcxt(cx, owner, eb) }
    })?;
    SKIP_LIST.with(|cell| {
        cell.borrow_mut().push(BridgeSkipEntry {
            owner: key,
            pinned: false,
            pin_subxid: 0,
            pin_lock_rel: 0,
            repl_set: U64HashSet::default(),
            unnamed_set: U64HashSet::default(),
            unnamed: Vec::new(),
        });
    });
    Ok(())
}

/// Replaces `sift_f2s_bridge_pin` (`src/col/f2/scope/bridge_skip.c`).
///
/// # Safety
/// `owner`, `cx`, `rel`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_bridge_pin(
    owner: *const c_void,
    cx: *mut c_void,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        ensure_entry(owner, cx)?;
        let key = owner as usize;
        let already = SKIP_LIST.with(|cell| {
            cell.borrow()
                .iter()
                .find(|e| e.owner == key)
                .is_some_and(|e| e.pinned)
        });
        if already {
            return Ok(());
        }
        let need_reg = SKIP_CBS_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            if !*r {
                *r = true;
                true
            } else {
                false
            }
        });
        if need_reg {
            // SAFETY: registers PG xact/subxact callbacks once per backend with `RefCell` unborrowed.
            unsafe { sift_f2b_hook_bridge_register_cbs() };
        }
        let mut lock_rel = 0u64;
        let mut subxid = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: touches xact and pins vacuum horizon inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_bridge_pin_rel(rel, &mut lock_rel, &mut subxid, eb) }
        })?;
        SKIP_LIST.with(|cell| {
            if let Some(e) = cell.borrow_mut().iter_mut().find(|e| e.owner == key) {
                e.pin_lock_rel = lock_rel;
                e.pin_subxid = subxid;
                e.pinned = true;
            }
        });
        Ok(())
    })
}

/// Replaces `sift_f2s_bridge_unpin` (`src/col/f2/scope/bridge_skip.c`).
///
/// # Safety
/// `owner` is an opaque owner pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_unpin(owner: *const c_void) {
    let key = owner as usize;
    let lock_rel = SKIP_LIST.with(|cell| {
        let mut list = cell.borrow_mut();
        if let Some(e) = list.iter_mut().find(|e| e.owner == key)
            && e.pinned
        {
            e.pinned = false;
            return Some(e.pin_lock_rel);
        }
        None
    });
    if let Some(lr) = lock_rel {
        // SAFETY: releases the vacuum read pin on `lr`.
        unsafe { sift_f2b_hook_bridge_unpin_lockrel(lr) };
    }
}

/// Replaces `sift_f2s_bridge_mark_replacements` (`src/col/f2/scope/bridge_skip.c`).
///
/// # Safety
/// `owner`, `cx`, `new_gens` (`nnew` items), and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_bridge_mark_replacements(
    owner: *const c_void,
    cx: *mut c_void,
    new_gens: *const u64,
    nnew: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nnew == 0 || new_gens.is_null() {
            return Ok(());
        }
        ensure_entry(owner, cx)?;
        let key = owner as usize;
        // SAFETY: `new_gens` holds `nnew` entries.
        let gens = unsafe { core::slice::from_raw_parts(new_gens, nnew as usize) };
        SKIP_LIST.with(|cell| {
            if let Some(e) = cell.borrow_mut().iter_mut().find(|e| e.owner == key) {
                for &g in gens {
                    let _ = e.repl_set.add(g);
                }
            }
        });
        Ok(())
    })
}

/// Replaces `sift_f2s_bridge_is_replacement` (`src/col/f2/scope/bridge_skip.c`).
///
/// # Safety
/// `owner` is an opaque owner pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_is_replacement(
    owner: *const c_void,
    part_gen: u64,
) -> bool {
    let key = owner as usize;
    SKIP_LIST.with(|cell| {
        cell.borrow()
            .iter()
            .find(|e| e.owner == key)
            .is_some_and(|e| e.repl_set.has(part_gen))
    })
}

/// Replaces `sift_f2s_bridge_mark_unnamed` (`src/col/f2/scope/bridge_skip.c`).
///
/// # Safety
/// `owner`, `cx`, `desc` (312 bytes), and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_bridge_mark_unnamed(
    owner: *const c_void,
    cx: *mut c_void,
    desc: *const u8,
    part_gen: u64,
    part_id: u64,
    dead: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        ensure_entry(owner, cx)?;
        let key = owner as usize;
        let mut desc_copy = [0u8; 312];
        // SAFETY: `desc` points to a valid `SiftPartDesc` (312 bytes).
        unsafe { ptr::copy_nonoverlapping(desc, desc_copy.as_mut_ptr(), 312) };
        SKIP_LIST.with(|cell| {
            if let Some(e) = cell.borrow_mut().iter_mut().find(|e| e.owner == key)
                && e.unnamed_set.add(part_gen)
            {
                e.unnamed.push(CSiftBridgeUnnamed {
                    desc: desc_copy,
                    part_id,
                    dead,
                });
            }
        });
        let _ = host_palloc;
        Ok(())
    })
}

/// Replaces `sift_f2s_bridge_unnamed` (`src/col/f2/scope/bridge_skip.c`).
///
/// # Safety
/// `n` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_unnamed(
    owner: *const c_void,
    n: *mut u32,
) -> *const CSiftBridgeUnnamed {
    let key = owner as usize;
    SKIP_LIST.with(|cell| {
        let list = cell.borrow();
        if let Some(e) = list.iter().find(|e| e.owner == key) {
            // SAFETY: `n` is writable.
            unsafe { *n = e.unnamed.len() as u32 };
            if e.unnamed.is_empty() {
                ptr::null()
            } else {
                e.unnamed.as_ptr()
            }
        } else {
            // SAFETY: `n` is writable.
            unsafe { *n = 0 };
            ptr::null()
        }
    })
}
