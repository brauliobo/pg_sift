use crate::abi::consts::SIFT_RETIRED_SHARDS;
pub(crate) use crate::crt::host::shm::{
    sift_shm_host_loc_hash, sift_shm_host_retired_ovf_attach, sift_shm_host_retired_shard,
    sift_shm_host_retired_view,
};
use crate::pg::externs::{sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel};
use crate::shm::dhash::{
    sift_shm_dhash_delete, sift_shm_dhash_delete_if, sift_shm_dhash_mutate, sift_shm_dhash_take,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
use sift_shm::RelFileLocator;
use sift_shm::slot_math::{
    RETIRED_LEASE_PAGES, RETIRED_SLOTS, retired_hash64, retired_shard_of as pure_retired_shard_of,
    retired_slot_index,
};
pub const SIFT_LEASE_PAGES: usize = RETIRED_LEASE_PAGES;
const SIFT_RETIRED_PER_SHARD: usize = RETIRED_SLOTS / SIFT_RETIRED_SHARDS;
const SIFT_RETIRED_PROBES: usize = 32;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRetiredPool {
    pub locator: RelFileLocator,
    pub n: i32,
    pub stamp: u32,
    pub pages: [u32; SIFT_LEASE_PAGES],
}
const _: () = assert!(size_of::<CRetiredPool>() == 148);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRetiredPoolsView {
    pub count: *mut AtomicU32,
    pub overflow_count: *mut AtomicU32,
    pub overflow_ctrl: *mut c_void,
    pub slots: *mut CRetiredPool,
}
#[repr(C)]
struct CRetiredOverflowVal {
    n: i32,
    pages: [u32; SIFT_LEASE_PAGES],
}
sift_pg_base::from_zeros!(CRetiredOverflowVal);
#[repr(C)]
struct CRetiredOvfPutCtx {
    overflow_count: *mut AtomicU32,
    pages: *const u32,
    n: i32,
    discarded_self: bool,
}
#[inline]
fn retired_shard_of(h: u32) -> usize {
    pure_retired_shard_of(h, SIFT_RETIRED_SHARDS)
}
#[inline]
unsafe fn retired_slot_at(slots: *mut CRetiredPool, h: u32, p: usize) -> *mut CRetiredPool {
    unsafe { slots.add(retired_slot_index(h, SIFT_RETIRED_SHARDS, p)) }
}
unsafe fn pools_view(pools: *mut u8) -> CRetiredPoolsView {
    let mut v = CRetiredPoolsView::default();
    unsafe {
        sift_shm_host_retired_view(pools, &raw mut v);
        v
    }
}
unsafe extern "C" fn retired_ovf_put_cb(val: *mut c_void, created: bool, arg: *mut c_void) {
    unsafe {
        let v = &mut *val.cast::<CRetiredOverflowVal>();
        let ctx = &mut *arg.cast::<CRetiredOvfPutCtx>();
        if created {
            v.n = ctx.n;
            if ctx.n > 0 {
                sift_pg_base::guard::copy_opt(ctx.pages, v.pages.as_mut_ptr(), ctx.n as usize);
            }
            (&*ctx.overflow_count).fetch_add(1, Ordering::Relaxed);
        } else {
            let keep = ctx.n.min((SIFT_LEASE_PAGES as i32) - v.n);
            if keep > 0 {
                sift_pg_base::guard::copy_opt(
                    ctx.pages,
                    v.pages.as_mut_ptr().add(v.n as usize),
                    keep as usize,
                );
            }
            v.n += keep;
            if keep < ctx.n {
                ctx.discarded_self = true;
            }
        }
    }
}
unsafe extern "C" fn retired_ovf_match_db(
    key: *const c_void,
    _val: *const c_void,
    arg: *mut c_void,
) -> bool {
    unsafe {
        (&*key.cast::<RelFileLocator>()).db_oid == core::ptr::read_unaligned(arg.cast::<u32>())
    }
}
pub(crate) unsafe fn sift_retired_pool_put(
    pools: *mut u8,
    loc: *const RelFileLocator,
    pages: *const u32,
    n: i32,
    discarded: *mut RelFileLocator,
) -> bool {
    unsafe {
        let v = pools_view(pools);
        let l = *loc;
        let h = sift_shm_host_loc_hash(loc);
        let sh = retired_shard_of(h) as u32;
        let mut sh_lock = ptr::null_mut();
        let mut sh_seq = ptr::null_mut::<u32>();
        sift_shm_host_retired_shard(pools, sh, &mut sh_lock, &mut sh_seq);
        let mut same: *mut CRetiredPool = ptr::null_mut();
        let mut empty: *mut CRetiredPool = ptr::null_mut();
        let mut zero: *mut CRetiredPool = ptr::null_mut();
        let mut zero_stamp = 0u32;
        let (mut has_discarded, mut need_overflow) = (false, false);
        sift_shm_host_lwlock_acq(sh_lock.cast(), true);
        for p in 0..SIFT_RETIRED_PROBES {
            let s_ptr = retired_slot_at(v.slots, h, p);
            let s = &*s_ptr;
            if s.n < 0 {
                if empty.is_null() {
                    empty = s_ptr;
                }
                continue;
            }
            if s.locator == l {
                same = s_ptr;
                break;
            }
            if s.n == 0 && (zero.is_null() || (s.stamp.wrapping_sub(zero_stamp) as i32) < 0) {
                zero = s_ptr;
                zero_stamp = s.stamp;
            }
        }
        if !same.is_null() {
            let slot = &mut *same;
            let keep = n.min((SIFT_LEASE_PAGES as i32) - slot.n);
            if keep > 0 {
                sift_pg_base::guard::copy_opt(
                    pages,
                    slot.pages.as_mut_ptr().add(slot.n as usize),
                    keep as usize,
                );
            }
            slot.n += keep;
            *sh_seq = (*sh_seq).wrapping_add(1);
            slot.stamp = *sh_seq;
            if keep < n {
                *discarded = l;
                has_discarded = true;
            }
        } else if !empty.is_null() {
            let slot = &mut *empty;
            slot.locator = l;
            slot.n = n;
            *sh_seq = (*sh_seq).wrapping_add(1);
            slot.stamp = *sh_seq;
            if n > 0 {
                sift_pg_base::guard::copy_opt(pages, slot.pages.as_mut_ptr(), n as usize);
            }
            (&*v.count).fetch_add(1, Ordering::Relaxed);
        } else if !zero.is_null() {
            let slot = &mut *zero;
            *discarded = slot.locator;
            has_discarded = true;
            slot.locator = l;
            slot.n = n;
            *sh_seq = (*sh_seq).wrapping_add(1);
            slot.stamp = *sh_seq;
            if n > 0 {
                sift_pg_base::guard::copy_opt(pages, slot.pages.as_mut_ptr(), n as usize);
            }
        } else {
            need_overflow = true;
        }
        sift_shm_host_lwlock_rel(sh_lock.cast());
        if need_overflow {
            let ovf_loc = sift_shm_host_retired_ovf_attach(pools, true);
            if !ovf_loc.is_null() {
                let mut ctx = CRetiredOvfPutCtx {
                    overflow_count: v.overflow_count,
                    pages,
                    n,
                    discarded_self: false,
                };
                if sift_shm_dhash_mutate(
                    ovf_loc,
                    loc.cast(),
                    retired_hash64(&l),
                    true,
                    Some(retired_ovf_put_cb),
                    (&raw mut ctx).cast::<c_void>(),
                    ptr::null_mut(),
                ) {
                    if ctx.discarded_self {
                        *discarded = l;
                        has_discarded = true;
                    }
                    return has_discarded;
                }
            }
            *discarded = l;
            has_discarded = true;
        }
        has_discarded
    }
}
pub(crate) unsafe fn sift_retired_pool_take(
    pools: *mut u8,
    loc: *const RelFileLocator,
    pages: *mut u32,
) -> i32 {
    unsafe {
        let v = pools_view(pools);
        let l = *loc;
        let n = take_inline_retired(pools, &v, loc, l, Some(pages));
        if n >= 0 {
            return n;
        }
        let ovf_count = &*v.overflow_count;
        if ovf_count.load(Ordering::Relaxed) == 0 {
            return -1;
        }
        let ovf_loc = sift_shm_host_retired_ovf_attach(pools, false);
        if ovf_loc.is_null() {
            return -1;
        }
        let mut ovf: CRetiredOverflowVal = FromZeros::new_zeroed();
        if !sift_shm_dhash_take(
            ovf_loc,
            loc.cast(),
            retired_hash64(&l),
            (&raw mut ovf).cast::<c_void>(),
        ) {
            return -1;
        }
        ovf_count.fetch_sub(1, Ordering::Relaxed);
        let ov = ovf;
        if ov.n > 0 {
            sift_pg_base::guard::copy_opt(ov.pages.as_ptr(), pages, ov.n as usize);
        }
        ov.n
    }
}
unsafe fn take_inline_retired(
    pools: *mut u8,
    v: &CRetiredPoolsView,
    loc: *const RelFileLocator,
    l: RelFileLocator,
    pages_out: Option<*mut u32>,
) -> i32 {
    unsafe {
        let count = &*v.count;
        if count.load(Ordering::Relaxed) == 0 {
            return -1;
        }
        let h = sift_shm_host_loc_hash(loc);
        let sh = retired_shard_of(h) as u32;
        let mut sh_lock = ptr::null_mut();
        let mut sh_seq = ptr::null_mut::<u32>();
        sift_shm_host_retired_shard(pools, sh, &mut sh_lock, &mut sh_seq);
        sift_shm_host_lwlock_acq(sh_lock.cast(), true);
        let mut n = -1i32;
        for p in 0..SIFT_RETIRED_PROBES {
            let s = &mut *retired_slot_at(v.slots, h, p);
            if s.n >= 0 && s.locator == l {
                n = s.n;
                if let Some(dst) = pages_out
                    && n > 0
                {
                    sift_pg_base::guard::copy_opt(s.pages.as_ptr(), dst, n as usize);
                }
                s.n = -1;
                count.fetch_sub(1, Ordering::Relaxed);
                break;
            }
        }
        sift_shm_host_lwlock_rel(sh_lock.cast());
        n
    }
}
pub(crate) unsafe fn sift_retired_pool_forget(pools: *mut u8, loc: *const RelFileLocator) {
    unsafe {
        let v = pools_view(pools);
        let l = *loc;
        let _ = take_inline_retired(pools, &v, loc, l, None);
        let ovf_count = &*v.overflow_count;
        if ovf_count.load(Ordering::Relaxed) > 0 {
            let ovf_loc = sift_shm_host_retired_ovf_attach(pools, false);
            if !ovf_loc.is_null() && sift_shm_dhash_delete(ovf_loc, loc.cast(), retired_hash64(&l))
            {
                ovf_count.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}
pub(crate) unsafe fn sift_retired_pool_forget_db(pools: *mut u8, db: u32) {
    unsafe {
        let v = pools_view(pools);
        let count = &*v.count;
        if count.load(Ordering::Relaxed) > 0 {
            let slots = opt_slice_mut(v.slots, RETIRED_SLOTS);
            for sh in 0..SIFT_RETIRED_SHARDS {
                let mut sh_lock = ptr::null_mut();
                let mut sh_seq = ptr::null_mut::<u32>();
                sift_shm_host_retired_shard(pools, sh as u32, &mut sh_lock, &mut sh_seq);
                sift_shm_host_lwlock_acq(sh_lock.cast(), true);
                let base = sh * SIFT_RETIRED_PER_SHARD;
                for s in &mut slots[base..base + SIFT_RETIRED_PER_SHARD] {
                    if s.n >= 0 && s.locator.db_oid == db {
                        s.n = -1;
                        count.fetch_sub(1, Ordering::Relaxed);
                    }
                }
                sift_shm_host_lwlock_rel(sh_lock.cast());
            }
        }
        let ovf_count = &*v.overflow_count;
        if ovf_count.load(Ordering::Relaxed) > 0 {
            let ovf_loc = sift_shm_host_retired_ovf_attach(pools, false);
            if !ovf_loc.is_null() {
                let mut db_copy = db;
                let removed = sift_shm_dhash_delete_if(
                    ovf_loc,
                    retired_ovf_match_db,
                    (&raw mut db_copy).cast::<c_void>(),
                );
                if removed > 0 {
                    ovf_count.fetch_sub(removed as u32, Ordering::Relaxed);
                }
            }
        }
    }
}
