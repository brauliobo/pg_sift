//! Live C-ABI cutover for Format-2 `SiftQSet` orchestration from `src/core/quarantine/quarantine.c`.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_shm::RelFileLocator;

use crate::core_runtime::qset::{
    sift_rs_qset_hash_add, sift_rs_qset_hash_rebuild, sift_rs_qset_hash_remove,
    sift_rs_qset_inline_find, sift_rs_qset_mirror_count, sift_rs_qset_mirror_gen,
    sift_rs_qset_mirror_has, sift_rs_qset_mirror_replace,
};

const QSET_INLINE: usize = 256;
pub(crate) const INVALID_DSA_POINTER: u64 = 0;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CQSetView {
    pub raw: *mut c_void,
    pub spin_lock: *mut c_void,
    pub generation: *mut AtomicU64,
    pub dsa_state: *mut AtomicU32,
    pub n: *mut u32,
    pub cap: *mut u32,
    pub hcap: *mut u32,
    pub dsa_lock: *mut c_void,
    pub rel_dp: *mut u64,
    pub at_dp: *mut u64,
    pub inline_rel: *mut RelFileLocator,
}

unsafe fn qset_view() -> CQSetView {
    let mut v = core::mem::MaybeUninit::<CQSetView>::zeroed();
    // SAFETY: `sift_quar_host_qset_view` initializes all pointer fields.
    unsafe {
        sift_quar_host_qset_view(v.as_mut_ptr());
        v.assume_init()
    }
}

unsafe fn dsa_grow(v: &CQSetView, a: *mut c_void, need: u32) -> bool {
    // SAFETY: caller holds `dsa_lock` exclusively.
    unsafe {
        let mut new_cap = if *v.cap != 0 {
            *v.cap
        } else {
            (QSET_INLINE * 2) as u32
        };
        while new_cap < need {
            new_cap *= 2;
        }
        let new_hcap = new_cap * 2;
        let new_rel_dp = sift_shm_host_dsa_alloc_nooom(
            a,
            (new_cap as usize) * core::mem::size_of::<RelFileLocator>(),
        );
        if new_rel_dp == INVALID_DSA_POINTER {
            return false;
        }
        let new_at_dp = sift_shm_host_dsa_alloc_zero_nooom(
            a,
            (new_hcap as usize) * core::mem::size_of::<u32>(),
        );
        if new_at_dp == INVALID_DSA_POINTER {
            sift_shm_host_dsa_free(a, new_rel_dp);
            return false;
        }
        let new_rel = sift_shm_host_dsa_addr(a, new_rel_dp).cast::<RelFileLocator>();
        let new_at = sift_shm_host_dsa_addr(a, new_at_dp).cast::<u32>();
        let cur_n = *v.n;
        if *v.rel_dp != INVALID_DSA_POINTER {
            if cur_n > 0 {
                let old_rel = sift_shm_host_dsa_addr(a, *v.rel_dp).cast::<RelFileLocator>();
                ptr::copy_nonoverlapping(old_rel, new_rel, cur_n as usize);
            }
            sift_shm_host_dsa_free(a, *v.rel_dp);
            if *v.at_dp != INVALID_DSA_POINTER {
                sift_shm_host_dsa_free(a, *v.at_dp);
            }
        } else {
            sift_shm_host_spin_lock(v.spin_lock);
            sift_shm_host_spin_unlock(v.spin_lock);
            if cur_n > 0 {
                ptr::copy_nonoverlapping(v.inline_rel, new_rel, cur_n as usize);
            }
        }
        sift_rs_qset_hash_rebuild(new_rel, cur_n, new_at, new_hcap);
        *v.rel_dp = new_rel_dp;
        *v.at_dp = new_at_dp;
        *v.cap = new_cap;
        *v.hcap = new_hcap;
        true
    }
}

/// Returns `false` only on DSA OOM (caller raises OOM error on C side, zero longjmp across Rust).
///
/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_qset_add(loc: *const RelFileLocator) -> bool {
    // SAFETY: inline spinlock fast path, else DSA LWLock path.
    unsafe {
        let v = qset_view();
        if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
            sift_shm_host_spin_lock(v.spin_lock);
            if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
                if sift_rs_qset_inline_find(v.inline_rel, *v.n, loc) >= 0 {
                    sift_shm_host_spin_unlock(v.spin_lock);
                    return true;
                }
                if (*v.n as usize) < QSET_INLINE {
                    *v.inline_rel.add(*v.n as usize) = *loc;
                    *v.n += 1;
                    (*v.generation).fetch_add(1, Ordering::Relaxed);
                    sift_shm_host_spin_unlock(v.spin_lock);
                    return true;
                }
            }
            sift_shm_host_spin_unlock(v.spin_lock);
        }
        let a = sift_quar_host_qset_lock(v.raw, true, true);
        if (*v.rel_dp == INVALID_DSA_POINTER || *v.n >= *v.cap) && !dsa_grow(&v, a, *v.n + 1) {
            sift_shm_host_lwlock_rel(v.dsa_lock);
            return false;
        }
        let rel_ptr = sift_shm_host_dsa_addr(a, *v.rel_dp).cast::<RelFileLocator>();
        let at_ptr = sift_shm_host_dsa_addr(a, *v.at_dp).cast::<u32>();
        if sift_rs_qset_hash_add(rel_ptr, at_ptr, v.n, *v.hcap, loc) {
            (*v.generation).fetch_add(1, Ordering::Relaxed);
        }
        sift_shm_host_lwlock_rel(v.dsa_lock);
        true
    }
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_qset_remove(loc: *const RelFileLocator) {
    // SAFETY: inline spinlock fast path, else DSA LWLock path.
    unsafe {
        let v = qset_view();
        if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
            sift_shm_host_spin_lock(v.spin_lock);
            if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
                let at = sift_rs_qset_inline_find(v.inline_rel, *v.n, loc);
                if at >= 0 {
                    *v.n -= 1;
                    *v.inline_rel.add(at as usize) = *v.inline_rel.add(*v.n as usize);
                    (*v.generation).fetch_add(1, Ordering::Relaxed);
                }
                sift_shm_host_spin_unlock(v.spin_lock);
                return;
            }
            sift_shm_host_spin_unlock(v.spin_lock);
        }
        let a = sift_quar_host_qset_lock(v.raw, true, false);
        if *v.rel_dp == INVALID_DSA_POINTER {
            sift_shm_host_spin_lock(v.spin_lock);
            sift_shm_host_spin_unlock(v.spin_lock);
            let at = sift_rs_qset_inline_find(v.inline_rel, *v.n, loc);
            if at >= 0 {
                *v.n -= 1;
                *v.inline_rel.add(at as usize) = *v.inline_rel.add(*v.n as usize);
                (*v.generation).fetch_add(1, Ordering::Relaxed);
            }
        } else if !a.is_null() {
            let rel_ptr = sift_shm_host_dsa_addr(a, *v.rel_dp).cast::<RelFileLocator>();
            let at_ptr = sift_shm_host_dsa_addr(a, *v.at_dp).cast::<u32>();
            if sift_rs_qset_hash_remove(rel_ptr, at_ptr, v.n, *v.hcap, loc) {
                (*v.generation).fetch_add(1, Ordering::Relaxed);
            }
        }
        sift_shm_host_lwlock_rel(v.dsa_lock);
    }
}

unsafe fn qset_refresh(v: &CQSetView) {
    // SAFETY: copies current quarantine set into process-local mirror.
    unsafe {
        if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
            let mut tmp = [RelFileLocator::default(); QSET_INLINE];
            let mut generation = 0u64;
            let mut n = 0u32;
            let mut was_inline = false;
            sift_shm_host_spin_lock(v.spin_lock);
            if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
                generation = (*v.generation).load(Ordering::Relaxed);
                n = *v.n;
                if n > 0 {
                    ptr::copy_nonoverlapping(v.inline_rel, tmp.as_mut_ptr(), n as usize);
                }
                was_inline = true;
            }
            sift_shm_host_spin_unlock(v.spin_lock);
            if was_inline {
                sift_rs_qset_mirror_replace(generation, tmp.as_ptr(), n);
                return;
            }
        }
        let a = sift_quar_host_qset_lock(v.raw, false, false);
        let src = if *v.rel_dp == INVALID_DSA_POINTER {
            sift_shm_host_spin_lock(v.spin_lock);
            sift_shm_host_spin_unlock(v.spin_lock);
            v.inline_rel.cast_const()
        } else {
            sift_shm_host_dsa_addr(a, *v.rel_dp).cast::<RelFileLocator>()
        };
        let generation = (*v.generation).load(Ordering::Relaxed);
        let n = *v.n;
        sift_rs_qset_mirror_replace(generation, src, n);
        sift_shm_host_lwlock_rel(v.dsa_lock);
    }
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_qset_has(loc: *const RelFileLocator) -> bool {
    // SAFETY: refreshes mirror if generation changed, then queries mirror.
    unsafe {
        let v = qset_view();
        if (*v.generation).load(Ordering::Relaxed) != sift_rs_qset_mirror_gen() {
            qset_refresh(&v);
        }
        sift_rs_qset_mirror_has(loc)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_qset_generation() -> u64 {
    // SAFETY: reads shared generation atomic.
    unsafe { (*qset_view().generation).load(Ordering::Relaxed) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_qset_count() -> i32 {
    // SAFETY: refreshes mirror and returns count.
    unsafe {
        let v = qset_view();
        qset_refresh(&v);
        sift_rs_qset_mirror_count()
    }
}

use crate::r3_ajsp_ffi::quar_pg_entry::{
    quar_host_qset_lock as sift_quar_host_qset_lock,
    quar_host_qset_view as sift_quar_host_qset_view,
};

unsafe extern "C" {
    fn sift_shm_host_spin_lock(lock: *mut c_void);
    fn sift_shm_host_spin_unlock(lock: *mut c_void);
    fn sift_shm_host_lwlock_rel(lock: *mut c_void);
    fn sift_shm_host_dsa_alloc_nooom(area: *mut c_void, bytes: usize) -> u64;
    fn sift_shm_host_dsa_alloc_zero_nooom(area: *mut c_void, bytes: usize) -> u64;
    fn sift_shm_host_dsa_free(area: *mut c_void, dp: u64);
    fn sift_shm_host_dsa_addr(area: *mut c_void, dp: u64) -> *mut c_void;
}
