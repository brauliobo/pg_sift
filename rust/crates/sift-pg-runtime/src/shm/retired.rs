//! Live C-ABI cutover for `src/core/shm/lease_retired.c` (deleted).

pub(crate) use crate::crt::host::shm::sift_shm_host_loc_hash;
pub(crate) use crate::crt::host::shm::sift_shm_host_retired_ovf_attach;
pub(crate) use crate::crt::host::shm::sift_shm_host_retired_shard;
pub(crate) use crate::crt::host::shm::sift_shm_host_retired_view;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_shm::{RelFileLocator, fmix64, fold64};

use crate::abi::consts::SIFT_RETIRED_SHARDS;
use crate::pg::externs::{sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel};
use crate::shm::dhash::sift_shm_dhash_delete;
use crate::shm::dhash::sift_shm_dhash_delete_if;
use crate::shm::dhash::sift_shm_dhash_mutate;
use crate::shm::dhash::sift_shm_dhash_take;

pub const SIFT_LEASE_PAGES: usize = 32;
const SIFT_RETIRED_SLOTS: usize = 1024;
const SIFT_RETIRED_PER_SHARD: usize = SIFT_RETIRED_SLOTS / SIFT_RETIRED_SHARDS;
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
#[derive(Copy, Clone, Debug)]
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

#[repr(C)]
struct CRetiredOvfPutCtx {
    overflow_count: *mut AtomicU32,
    pages: *const u32,
    n: i32,
    discarded_self: bool,
}

#[inline]
fn loc_eq(a: RelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

#[inline]
fn retired_hash64(loc: &RelFileLocator) -> u64 {
    let k = (u64::from(loc.db_oid) << 32) | u64::from(loc.spc_oid);
    fmix64(fold64(k, u64::from(loc.rel_number)))
}

#[inline]
fn retired_shard_of(h: u32) -> usize {
    (h as usize) & (SIFT_RETIRED_SHARDS - 1)
}

#[inline]
unsafe fn retired_slot_at(slots: *mut CRetiredPool, h: u32, p: usize) -> *mut CRetiredPool {
    let sh = retired_shard_of(h);
    let off = (((h >> 4) as usize) + p) & (SIFT_RETIRED_PER_SHARD - 1);
    // SAFETY: `sh * SIFT_RETIRED_PER_SHARD + off < SIFT_RETIRED_SLOTS`.
    unsafe { slots.add(sh * SIFT_RETIRED_PER_SHARD + off) }
}

unsafe fn pools_view(pools: *mut c_void) -> CRetiredPoolsView {
    let mut v = core::mem::MaybeUninit::<CRetiredPoolsView>::zeroed();
    // SAFETY: `sift_shm_host_retired_view` populates all pointer fields.
    unsafe {
        sift_shm_host_retired_view(pools, v.as_mut_ptr());
        v.assume_init()
    }
}

unsafe extern "C" fn retired_ovf_put_cb(val: *mut c_void, created: bool, arg: *mut c_void) {
    // SAFETY: called under dhash exclusive shard lock with valid `val` and `arg`.
    unsafe {
        let v = &mut *val.cast::<CRetiredOverflowVal>();
        let ctx = &mut *arg.cast::<CRetiredOvfPutCtx>();
        if created {
            v.n = ctx.n;
            if ctx.n > 0 {
                ptr::copy_nonoverlapping(ctx.pages, v.pages.as_mut_ptr(), ctx.n as usize);
            }
            (*ctx.overflow_count).fetch_add(1, Ordering::Relaxed);
        } else {
            let keep = ctx.n.min((SIFT_LEASE_PAGES as i32) - v.n);
            if keep > 0 {
                ptr::copy_nonoverlapping(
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
    // SAFETY: `key` is `RelFileLocator`, `arg` is `Oid` (`u32`).
    unsafe { (*key.cast::<RelFileLocator>()).db_oid == *arg.cast::<u32>() }
}

/// # Safety
/// `pools`, `loc`, `pages`, and `discarded` must be valid.
pub(crate) unsafe extern "C" fn sift_retired_pool_put(
    pools: *mut c_void,
    loc: *const RelFileLocator,
    pages: *const u32,
    n: i32,
    discarded: *mut RelFileLocator,
) -> bool {
    // SAFETY: locks target shard, updates inline slot or spills to DSA overflow.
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
        let mut has_discarded = false;
        let mut need_overflow = false;

        sift_shm_host_lwlock_acq(sh_lock, true);
        for p in 0..SIFT_RETIRED_PROBES {
            let s = retired_slot_at(v.slots, h, p);
            if (*s).n < 0 {
                if empty.is_null() {
                    empty = s;
                }
                continue;
            }
            if loc_eq((*s).locator, l) {
                same = s;
                break;
            }
            if (*s).n == 0
                && (zero.is_null() || ((*s).stamp.wrapping_sub((*zero).stamp) as i32) < 0)
            {
                zero = s;
            }
        }
        if !same.is_null() {
            let keep = n.min((SIFT_LEASE_PAGES as i32) - (*same).n);
            if keep > 0 {
                ptr::copy_nonoverlapping(
                    pages,
                    (*same).pages.as_mut_ptr().add((*same).n as usize),
                    keep as usize,
                );
            }
            (*same).n += keep;
            *sh_seq = (*sh_seq).wrapping_add(1);
            (*same).stamp = *sh_seq;
            if keep < n {
                *discarded = l;
                has_discarded = true;
            }
        } else if !empty.is_null() {
            (*empty).locator = l;
            (*empty).n = n;
            *sh_seq = (*sh_seq).wrapping_add(1);
            (*empty).stamp = *sh_seq;
            if n > 0 {
                ptr::copy_nonoverlapping(pages, (*empty).pages.as_mut_ptr(), n as usize);
            }
            (*v.count).fetch_add(1, Ordering::Relaxed);
        } else if !zero.is_null() {
            *discarded = (*zero).locator;
            has_discarded = true;
            (*zero).locator = l;
            (*zero).n = n;
            *sh_seq = (*sh_seq).wrapping_add(1);
            (*zero).stamp = *sh_seq;
            if n > 0 {
                ptr::copy_nonoverlapping(pages, (*zero).pages.as_mut_ptr(), n as usize);
            }
        } else {
            need_overflow = true;
        }
        sift_shm_host_lwlock_rel(sh_lock);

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
                    loc.cast::<c_void>(),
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

/// # Safety
/// `pools`, `loc`, and `pages` must be valid.
pub(crate) unsafe extern "C" fn sift_retired_pool_take(
    pools: *mut c_void,
    loc: *const RelFileLocator,
    pages: *mut u32,
) -> i32 {
    // SAFETY: checks inline shard then DSA overflow table.
    unsafe {
        let v = pools_view(pools);
        let l = *loc;
        let n = take_inline_retired(pools, &v, loc, l, Some(pages));
        if n >= 0 {
            return n;
        }
        if (*v.overflow_count).load(Ordering::Relaxed) == 0 {
            return -1;
        }
        let ovf_loc = sift_shm_host_retired_ovf_attach(pools, false);
        if ovf_loc.is_null() {
            return -1;
        }
        let mut ovf = core::mem::MaybeUninit::<CRetiredOverflowVal>::zeroed();
        if !sift_shm_dhash_take(
            ovf_loc,
            loc.cast::<c_void>(),
            retired_hash64(&l),
            ovf.as_mut_ptr().cast::<c_void>(),
        ) {
            return -1;
        }
        (*v.overflow_count).fetch_sub(1, Ordering::Relaxed);
        let ov = ovf.assume_init();
        if ov.n > 0 {
            ptr::copy_nonoverlapping(ov.pages.as_ptr(), pages, ov.n as usize);
        }
        ov.n
    }
}

unsafe fn take_inline_retired(
    pools: *mut c_void,
    v: &CRetiredPoolsView,
    loc: *const RelFileLocator,
    l: RelFileLocator,
    pages_out: Option<*mut u32>,
) -> i32 {
    // SAFETY: caller validates `pools` and `loc`.
    unsafe {
        if (*v.count).load(Ordering::Relaxed) == 0 {
            return -1;
        }
        let h = sift_shm_host_loc_hash(loc);
        let sh = retired_shard_of(h) as u32;
        let mut sh_lock = ptr::null_mut();
        let mut sh_seq = ptr::null_mut::<u32>();
        sift_shm_host_retired_shard(pools, sh, &mut sh_lock, &mut sh_seq);
        sift_shm_host_lwlock_acq(sh_lock, true);
        let mut n = -1i32;
        for p in 0..SIFT_RETIRED_PROBES {
            let s = retired_slot_at(v.slots, h, p);
            if (*s).n >= 0 && loc_eq((*s).locator, l) {
                n = (*s).n;
                if let Some(dst) = pages_out
                    && n > 0
                {
                    ptr::copy_nonoverlapping((*s).pages.as_ptr(), dst, n as usize);
                }
                (*s).n = -1;
                (*v.count).fetch_sub(1, Ordering::Relaxed);
                break;
            }
        }
        sift_shm_host_lwlock_rel(sh_lock);
        n
    }
}

/// # Safety
/// `pools` and `loc` must be valid.
pub(crate) unsafe extern "C" fn sift_retired_pool_forget(
    pools: *mut c_void,
    loc: *const RelFileLocator,
) {
    // SAFETY: clears matching inline and DSA overflow entries.
    unsafe {
        let v = pools_view(pools);
        let l = *loc;
        let _ = take_inline_retired(pools, &v, loc, l, None);
        if (*v.overflow_count).load(Ordering::Relaxed) > 0 {
            let ovf_loc = sift_shm_host_retired_ovf_attach(pools, false);
            if !ovf_loc.is_null()
                && sift_shm_dhash_delete(ovf_loc, loc.cast::<c_void>(), retired_hash64(&l))
            {
                (*v.overflow_count).fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

/// # Safety
/// `pools` must be valid.
pub(crate) unsafe extern "C" fn sift_retired_pool_forget_db(pools: *mut c_void, db: u32) {
    // SAFETY: scans all shards and DSA overflow for `db`.
    unsafe {
        let v = pools_view(pools);
        if (*v.count).load(Ordering::Relaxed) > 0 {
            for sh in 0..SIFT_RETIRED_SHARDS {
                let mut sh_lock = ptr::null_mut();
                let mut sh_seq = ptr::null_mut::<u32>();
                sift_shm_host_retired_shard(pools, sh as u32, &mut sh_lock, &mut sh_seq);
                sift_shm_host_lwlock_acq(sh_lock, true);
                let base = sh * SIFT_RETIRED_PER_SHARD;
                for i in base..(base + SIFT_RETIRED_PER_SHARD) {
                    let s = v.slots.add(i);
                    if (*s).n >= 0 && (*s).locator.db_oid == db {
                        (*s).n = -1;
                        (*v.count).fetch_sub(1, Ordering::Relaxed);
                    }
                }
                sift_shm_host_lwlock_rel(sh_lock);
            }
        }
        if (*v.overflow_count).load(Ordering::Relaxed) > 0 {
            let ovf_loc = sift_shm_host_retired_ovf_attach(pools, false);
            if !ovf_loc.is_null() {
                let mut db_copy = db;
                let removed = sift_shm_dhash_delete_if(
                    ovf_loc,
                    retired_ovf_match_db,
                    (&raw mut db_copy).cast::<c_void>(),
                );
                if removed > 0 {
                    (*v.overflow_count).fetch_sub(removed as u32, Ordering::Relaxed);
                }
            }
        }
    }
}
