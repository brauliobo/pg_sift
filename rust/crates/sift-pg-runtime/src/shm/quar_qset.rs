use crate::runtime::qset::{
    sift_rs_qset_hash_add, sift_rs_qset_hash_rebuild, sift_rs_qset_hash_remove,
    sift_rs_qset_inline_find, sift_rs_qset_mirror_count, sift_rs_qset_mirror_gen,
    sift_rs_qset_mirror_has, sift_rs_qset_mirror_replace,
};
use core::ffi::c_void;
use core::sync::atomic::Ordering;
pub use sift_pg_agg_abi::sys::shm_quar_qset::CQSetView;
use sift_pg_base::guard::opt_slice;
use sift_shm::RelFileLocator;
const QSET_INLINE: usize = 256;
pub(crate) use crate::abi::consts::INVALID_DSA_POINTER;
fn qset_view() -> CQSetView {
    let mut v = CQSetView::default();
    unsafe {
        sift_quar_host_qset_view(&raw mut v);
        v
    }
}
unsafe fn dsa_grow(v: &CQSetView, a: *mut c_void, need: u32) -> bool {
    unsafe {
        let new_cap = if *v.cap != 0 {
            *v.cap
        } else {
            (QSET_INLINE * 2) as u32
        };
        let new_cap = if new_cap < need {
            let Some(p2) = need.checked_next_power_of_two() else {
                return false;
            };
            p2
        } else {
            new_cap
        };
        let Some(new_hcap) = new_cap.checked_mul(2) else {
            return false;
        };
        let Some(rel_bytes) =
            (new_cap as usize).checked_mul(core::mem::size_of::<RelFileLocator>())
        else {
            return false;
        };
        let Some(at_bytes) = (new_hcap as usize).checked_mul(core::mem::size_of::<u32>()) else {
            return false;
        };
        let new_rel_dp = sift_shm_host_dsa_alloc_nooom(a.cast(), rel_bytes);
        if new_rel_dp == INVALID_DSA_POINTER {
            return false;
        }
        let new_at_dp = sift_shm_host_dsa_alloc_zero_nooom(a.cast(), at_bytes);
        if new_at_dp == INVALID_DSA_POINTER {
            sift_shm_host_dsa_free(a.cast(), new_rel_dp);
            return false;
        }
        let new_rel = sift_shm_host_dsa_addr(a.cast(), new_rel_dp).cast::<RelFileLocator>();
        let new_at = sift_shm_host_dsa_addr(a.cast(), new_at_dp).cast::<u32>();
        let cur_n = *v.n;
        if *v.rel_dp != INVALID_DSA_POINTER {
            if cur_n > 0 {
                let old_rel = sift_shm_host_dsa_addr(a.cast(), *v.rel_dp).cast::<RelFileLocator>();
                sift_pg_base::guard::copy_opt(old_rel, new_rel, cur_n as usize);
            }
            sift_shm_host_dsa_free(a.cast(), *v.rel_dp);
            if *v.at_dp != INVALID_DSA_POINTER {
                sift_shm_host_dsa_free(a.cast(), *v.at_dp);
            }
        } else {
            sift_shm_host_spin_lock(v.spin_lock.cast());
            sift_shm_host_spin_unlock(v.spin_lock.cast());
            if cur_n > 0 {
                sift_pg_base::guard::copy_opt(v.inline_rel, new_rel, cur_n as usize);
            }
        }
        sift_rs_qset_hash_rebuild(opt_slice(new_rel, cur_n as usize), cur_n, new_at, new_hcap);
        *v.rel_dp = new_rel_dp;
        *v.at_dp = new_at_dp;
        *v.cap = new_cap;
        *v.hcap = new_hcap;
        true
    }
}
pub unsafe fn sift_rs_qset_add(loc: *const RelFileLocator) -> bool {
    unsafe {
        let v = qset_view();
        if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
            sift_shm_host_spin_lock(v.spin_lock.cast());
            if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
                if sift_rs_qset_inline_find(opt_slice(v.inline_rel, (*v.n) as usize), *v.n, loc)
                    >= 0
                {
                    sift_shm_host_spin_unlock(v.spin_lock.cast());
                    return true;
                }
                if (*v.n as usize) < QSET_INLINE {
                    *v.inline_rel.add(*v.n as usize) = *loc;
                    *v.n += 1;
                    (*v.generation).fetch_add(1, Ordering::Relaxed);
                    sift_shm_host_spin_unlock(v.spin_lock.cast());
                    return true;
                }
            }
            sift_shm_host_spin_unlock(v.spin_lock.cast());
        }
        let a = sift_quar_host_qset_lock(v.raw.cast(), true, true);
        if (*v.rel_dp == INVALID_DSA_POINTER || *v.n >= *v.cap) && !dsa_grow(&v, a.cast(), *v.n + 1)
        {
            sift_shm_host_lwlock_rel(v.dsa_lock.cast());
            return false;
        }
        let rel_ptr = sift_shm_host_dsa_addr(a.cast(), *v.rel_dp).cast::<RelFileLocator>();
        let at_ptr = sift_shm_host_dsa_addr(a.cast(), *v.at_dp).cast::<u32>();
        if sift_rs_qset_hash_add(rel_ptr, at_ptr, v.n, *v.hcap, loc) {
            (*v.generation).fetch_add(1, Ordering::Relaxed);
        }
        sift_shm_host_lwlock_rel(v.dsa_lock.cast());
        true
    }
}
pub unsafe fn sift_qset_remove(loc: *const RelFileLocator) {
    unsafe {
        let v = qset_view();
        if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
            sift_shm_host_spin_lock(v.spin_lock.cast());
            if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
                let at =
                    sift_rs_qset_inline_find(opt_slice(v.inline_rel, (*v.n) as usize), *v.n, loc);
                if at >= 0 {
                    *v.n -= 1;
                    *v.inline_rel.add(at as usize) = *v.inline_rel.add(*v.n as usize);
                    (*v.generation).fetch_add(1, Ordering::Relaxed);
                }
                sift_shm_host_spin_unlock(v.spin_lock.cast());
                return;
            }
            sift_shm_host_spin_unlock(v.spin_lock.cast());
        }
        let a = sift_quar_host_qset_lock(v.raw.cast(), true, false);
        if *v.rel_dp == INVALID_DSA_POINTER {
            sift_shm_host_spin_lock(v.spin_lock.cast());
            sift_shm_host_spin_unlock(v.spin_lock.cast());
            let at = sift_rs_qset_inline_find(opt_slice(v.inline_rel, (*v.n) as usize), *v.n, loc);
            if at >= 0 {
                *v.n -= 1;
                *v.inline_rel.add(at as usize) = *v.inline_rel.add(*v.n as usize);
                (*v.generation).fetch_add(1, Ordering::Relaxed);
            }
        } else if !a.is_null() {
            let rel_ptr = sift_shm_host_dsa_addr(a.cast(), *v.rel_dp).cast::<RelFileLocator>();
            let at_ptr = sift_shm_host_dsa_addr(a.cast(), *v.at_dp).cast::<u32>();
            if sift_rs_qset_hash_remove(rel_ptr, at_ptr, v.n, *v.hcap, loc) {
                (*v.generation).fetch_add(1, Ordering::Relaxed);
            }
        }
        sift_shm_host_lwlock_rel(v.dsa_lock.cast());
    }
}
fn qset_refresh(v: &CQSetView) {
    unsafe {
        if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
            let mut tmp = [RelFileLocator::default(); QSET_INLINE];
            let mut generation = 0u64;
            let mut n = 0u32;
            let mut was_inline = false;
            sift_shm_host_spin_lock(v.spin_lock.cast());
            if (*v.dsa_state).load(Ordering::Relaxed) == 0 {
                generation = (*v.generation).load(Ordering::Relaxed);
                n = *v.n;
                if n > 0 {
                    sift_pg_base::guard::copy_opt(v.inline_rel, tmp.as_mut_ptr(), n as usize);
                }
                was_inline = true;
            }
            sift_shm_host_spin_unlock(v.spin_lock.cast());
            if was_inline {
                sift_rs_qset_mirror_replace(generation, opt_slice(tmp.as_ptr(), n as usize));
                return;
            }
        }
        let a = sift_quar_host_qset_lock(v.raw.cast(), false, false);
        let src = if *v.rel_dp == INVALID_DSA_POINTER {
            sift_shm_host_spin_lock(v.spin_lock.cast());
            sift_shm_host_spin_unlock(v.spin_lock.cast());
            v.inline_rel.cast_const()
        } else {
            sift_shm_host_dsa_addr(a.cast(), *v.rel_dp).cast::<RelFileLocator>()
        };
        let generation = (*v.generation).load(Ordering::Relaxed);
        let n = *v.n;
        sift_rs_qset_mirror_replace(generation, opt_slice(src, n as usize));
        sift_shm_host_lwlock_rel(v.dsa_lock.cast());
    }
}
pub unsafe fn sift_qset_has(loc: *const RelFileLocator) -> bool {
    unsafe {
        let v = qset_view();
        if (*v.generation).load(Ordering::Relaxed) != sift_rs_qset_mirror_gen() {
            qset_refresh(&v);
        }
        sift_rs_qset_mirror_has(loc)
    }
}
pub fn sift_qset_generation() -> u64 {
    unsafe { (*qset_view().generation).load(Ordering::Relaxed) }
}
pub fn sift_qset_count() -> i32 {
    {
        let v = qset_view();
        qset_refresh(&v);
        sift_rs_qset_mirror_count()
    }
}
use crate::pg::externs::{
    sift_shm_host_dsa_addr, sift_shm_host_dsa_alloc_nooom, sift_shm_host_dsa_alloc_zero_nooom,
    sift_shm_host_dsa_free, sift_shm_host_lwlock_rel, sift_shm_host_spin_lock,
    sift_shm_host_spin_unlock,
};
use sift_pg_agg_plan_cold::plan::quarantine::pg_entry::{
    quar_host_qset_lock as sift_quar_host_qset_lock,
    quar_host_qset_view as sift_quar_host_qset_view,
};
