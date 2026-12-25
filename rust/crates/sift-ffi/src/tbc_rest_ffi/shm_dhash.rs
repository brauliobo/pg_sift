//! Live C-ABI cutover for `src/core/shm/dhash.c` (deleted).

pub(crate) use crate::r3_core_ffi::crt::shm_host::{
    sift_shm_host_dhash_ctrl_view, sift_shm_host_dhash_shard_view, sift_shm_host_dsa_detach,
    sift_shm_host_mcxt_delete,
};
use crate::tbc_rest_ffi::quar_qset::INVALID_DSA_POINTER;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::align::align_up;

const SIFT_DHASH_SHARDS: usize = 64;
const SIFT_DHASH_INIT_BUCKETS: u32 = 64;
const SIFT_DHASH_MAX_BUCKETS: u32 = 65536;
const DSA_HANDLE_INVALID: u32 = 0;

#[repr(C)]
struct DHashNode {
    self_dp: u64,
    next_dp: u64,
    hash: u64,
    refcount: AtomicU32,
    pad: u32,
}

const _: () = assert!(size_of::<DHashNode>() == 32);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDHashLocal {
    pub ctrl: *mut c_void,
    pub area: *mut c_void,
    pub area_cx: *mut c_void,
    pub exit_registered: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDHashPin {
    pub node_dp: u64,
    pub val: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDHashShardView {
    pub lock: *mut c_void,
    pub buckets_dp: *mut u64,
    pub nbuckets: *mut u32,
    pub entries: *mut u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDHashCtrlView {
    pub key_size: u32,
    pub val_size: u32,
    pub dsa_lock: *mut c_void,
    pub dsa_users: *mut u32,
    pub dsa_pinned: *mut bool,
    pub dsa_handle: *mut u32,
    pub maxalign: usize,
}

type InitValFn = Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;
type MutateFn = Option<unsafe extern "C" fn(*mut c_void, bool, *mut c_void)>;
type VisitFn = Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;
type MatchFn = unsafe extern "C" fn(*const c_void, *const c_void, *mut c_void) -> bool;

#[inline]
fn key_off(maxalign: usize) -> usize {
    align_up(size_of::<DHashNode>(), maxalign)
}

#[inline]
fn val_off(cv: &CDHashCtrlView) -> usize {
    key_off(cv.maxalign) + align_up(cv.key_size as usize, cv.maxalign)
}

#[inline]
fn node_bytes(cv: &CDHashCtrlView) -> usize {
    val_off(cv) + align_up(cv.val_size as usize, cv.maxalign)
}

#[inline]
unsafe fn node_key(cv: &CDHashCtrlView, n: *mut DHashNode) -> *mut u8 {
    // SAFETY: node allocation includes `key_off + key_size`.
    unsafe { n.cast::<u8>().add(key_off(cv.maxalign)) }
}

#[inline]
unsafe fn node_val(cv: &CDHashCtrlView, n: *mut DHashNode) -> *mut u8 {
    // SAFETY: node allocation includes `val_off + val_size`.
    unsafe { n.cast::<u8>().add(val_off(cv)) }
}

#[inline]
fn shard_idx(hash: u64) -> usize {
    (hash as usize) & (SIFT_DHASH_SHARDS - 1)
}

#[inline]
fn bucket_idx(hash: u64, nbuckets: u32) -> usize {
    ((hash >> 6) as usize) & ((nbuckets as usize) - 1)
}

unsafe fn ctrl_view(ctrl: *mut c_void) -> CDHashCtrlView {
    let mut cv = core::mem::MaybeUninit::<CDHashCtrlView>::zeroed();
    // SAFETY: `sift_shm_host_dhash_ctrl_view` fills all fields.
    unsafe {
        sift_shm_host_dhash_ctrl_view(ctrl, cv.as_mut_ptr());
        cv.assume_init()
    }
}

unsafe fn shard_view(ctrl: *mut c_void, s: usize) -> CDHashShardView {
    let mut sv = core::mem::MaybeUninit::<CDHashShardView>::zeroed();
    // SAFETY: `s < SIFT_DHASH_SHARDS`.
    unsafe {
        sift_shm_host_dhash_shard_view(ctrl, s as u32, sv.as_mut_ptr());
        sv.assume_init()
    }
}

unsafe fn node_decref(area: *mut c_void, dp: u64, n: *mut DHashNode) {
    // SAFETY: `n` is a live `DHashNode` in `area`.
    unsafe {
        if (*n).refcount.fetch_sub(1, Ordering::AcqRel) == 1 {
            sift_shm_host_dsa_free(area, dp);
        }
    }
}

unsafe fn ensure_buckets(area: *mut c_void, sh: &CDHashShardView) -> bool {
    // SAFETY: caller holds shard lock exclusively.
    unsafe {
        let cur_dp = *sh.buckets_dp;
        let cur_nb = *sh.nbuckets;
        let new_nb = if cur_dp != INVALID_DSA_POINTER {
            if *sh.entries < cur_nb * 2 || cur_nb >= SIFT_DHASH_MAX_BUCKETS {
                return true;
            }
            (cur_nb * 2).min(SIFT_DHASH_MAX_BUCKETS)
        } else {
            SIFT_DHASH_INIT_BUCKETS
        };
        let new_dp = sift_shm_host_dsa_alloc_zero_nooom(area, (new_nb as usize) * size_of::<u64>());
        if new_dp == INVALID_DSA_POINTER {
            return cur_dp != INVALID_DSA_POINTER;
        }
        let new_b = sift_shm_host_dsa_addr(area, new_dp).cast::<u64>();
        if cur_dp != INVALID_DSA_POINTER {
            let old_b = sift_shm_host_dsa_addr(area, cur_dp).cast::<u64>();
            for i in 0..(cur_nb as usize) {
                let mut dp = *old_b.add(i);
                while dp != INVALID_DSA_POINTER {
                    let n = sift_shm_host_dsa_addr(area, dp).cast::<DHashNode>();
                    let next = (*n).next_dp;
                    let nb = bucket_idx((*n).hash, new_nb);
                    (*n).next_dp = *new_b.add(nb);
                    *new_b.add(nb) = dp;
                    dp = next;
                }
            }
            sift_shm_host_dsa_free(area, cur_dp);
        }
        *sh.buckets_dp = new_dp;
        *sh.nbuckets = new_nb;
        true
    }
}

unsafe fn find_locked(
    area: *mut c_void,
    cv: &CDHashCtrlView,
    sh: &CDHashShardView,
    key: *const c_void,
    hash: u64,
) -> *mut DHashNode {
    // SAFETY: caller holds shard lock (shared or exclusive).
    unsafe {
        let bdp = *sh.buckets_dp;
        let nb = *sh.nbuckets;
        if bdp == INVALID_DSA_POINTER || nb == 0 {
            return ptr::null_mut();
        }
        let buckets = sift_shm_host_dsa_addr(area, bdp).cast::<u64>();
        let mut dp = *buckets.add(bucket_idx(hash, nb));
        let ks = cv.key_size as usize;
        let kslice = core::slice::from_raw_parts(key.cast::<u8>(), ks);
        while dp != INVALID_DSA_POINTER {
            let n = sift_shm_host_dsa_addr(area, dp).cast::<DHashNode>();
            if (*n).hash == hash {
                let nkey = core::slice::from_raw_parts(node_key(cv, n), ks);
                if nkey == kslice {
                    return n;
                }
            }
            dp = (*n).next_dp;
        }
        ptr::null_mut()
    }
}

unsafe fn evict_one(area: *mut c_void, sh: &CDHashShardView, b: usize) {
    // SAFETY: caller holds shard lock exclusively and `buckets_dp` is valid.
    unsafe {
        let nb = *sh.nbuckets as usize;
        let buckets = sift_shm_host_dsa_addr(area, *sh.buckets_dp).cast::<u64>();
        for i in 0..nb {
            let link = buckets.add((b + i) % nb);
            if *link != INVALID_DSA_POINTER {
                let victim = *link;
                let n = sift_shm_host_dsa_addr(area, victim).cast::<DHashNode>();
                *link = (*n).next_dp;
                (*n).next_dp = INVALID_DSA_POINTER;
                *sh.entries -= 1;
                node_decref(area, victim, n);
                return;
            }
        }
    }
}

/// # Safety
/// `loc` and `key` must be valid; `out_val` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_lookup_copy(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    out_val: *mut c_void,
) -> bool {
    // SAFETY: acquires shared shard lock.
    unsafe {
        let l = &*loc;
        if l.area.is_null() || l.ctrl.is_null() {
            return false;
        }
        let cv = ctrl_view(l.ctrl);
        let sh = shard_view(l.ctrl, shard_idx(hash));
        sift_shm_host_lwlock_acq(sh.lock, false);
        let n = find_locked(l.area, &cv, &sh, key, hash);
        let found = !n.is_null();
        if found && !out_val.is_null() && cv.val_size > 0 {
            ptr::copy_nonoverlapping(node_val(&cv, n), out_val.cast::<u8>(), cv.val_size as usize);
        }
        sift_shm_host_lwlock_rel(sh.lock);
        found
    }
}

/// # Safety
/// `loc` and `key` must be valid; `visit_fn` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_visit(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    visit_fn: VisitFn,
    arg: *mut c_void,
) -> bool {
    // SAFETY: acquires shared shard lock.
    unsafe {
        let Some((area, cv, sh)) = open_shard_locked(loc, hash, false) else {
            return false;
        };
        let n = find_locked(area, &cv, &sh, key, hash);
        if !n.is_null()
            && let Some(vf) = visit_fn
        {
            vf(node_val(&cv, n).cast::<c_void>(), arg);
        }
        sift_shm_host_lwlock_rel(sh.lock);
        !n.is_null()
    }
}

unsafe fn open_shard_locked(
    loc: *mut CDHashLocal,
    hash: u64,
    exclusive: bool,
) -> Option<(*mut c_void, CDHashCtrlView, CDHashShardView)> {
    // SAFETY: caller guarantees valid `loc`.
    unsafe {
        let l = &*loc;
        if l.area.is_null() || l.ctrl.is_null() {
            return None;
        }
        let cv = ctrl_view(l.ctrl);
        let sh = shard_view(l.ctrl, shard_idx(hash));
        sift_shm_host_lwlock_acq(sh.lock, exclusive);
        Some((l.area, cv, sh))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn mutate_impl(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    insert_if_missing: bool,
    shard_cap: u32,
    mutate_fn: MutateFn,
    arg: *mut c_void,
    created: *mut bool,
) -> bool {
    // SAFETY: acquires exclusive shard lock.
    unsafe {
        if !created.is_null() {
            *created = false;
        }
        let Some((area, cv, sh)) = open_shard_locked(loc, hash, true) else {
            return false;
        };
        let l = &*loc;
        let _ = area;
        let mut node = find_locked(l.area, &cv, &sh, key, hash);
        let mut is_new = false;
        if node.is_null() {
            if !insert_if_missing || !ensure_buckets(l.area, &sh) {
                sift_shm_host_lwlock_rel(sh.lock);
                return false;
            }
            if shard_cap > 0 && *sh.entries >= shard_cap {
                evict_one(l.area, &sh, bucket_idx(hash, *sh.nbuckets));
            }
            let dp = sift_shm_host_dsa_alloc_zero_nooom(l.area, node_bytes(&cv));
            if dp == INVALID_DSA_POINTER {
                sift_shm_host_lwlock_rel(sh.lock);
                return false;
            }
            node = sift_shm_host_dsa_addr(l.area, dp).cast::<DHashNode>();
            (*node).self_dp = dp;
            (*node).hash = hash;
            (*node).refcount.store(1, Ordering::Relaxed);
            ptr::copy_nonoverlapping(key.cast::<u8>(), node_key(&cv, node), cv.key_size as usize);
            let buckets = sift_shm_host_dsa_addr(l.area, *sh.buckets_dp).cast::<u64>();
            let b = bucket_idx(hash, *sh.nbuckets);
            (*node).next_dp = *buckets.add(b);
            *buckets.add(b) = dp;
            *sh.entries += 1;
            is_new = true;
        }
        if let Some(mf) = mutate_fn {
            mf(node_val(&cv, node).cast::<c_void>(), is_new, arg);
        }
        sift_shm_host_lwlock_rel(sh.lock);
        if !created.is_null() {
            *created = is_new;
        }
        true
    }
}

/// # Safety
/// `loc` and `key` must be valid; `mutate_fn` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_mutate(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    insert_if_missing: bool,
    mutate_fn: MutateFn,
    arg: *mut c_void,
    created: *mut bool,
) -> bool {
    // SAFETY: forwards to `mutate_impl`.
    unsafe {
        mutate_impl(
            loc,
            key,
            hash,
            insert_if_missing,
            0,
            mutate_fn,
            arg,
            created,
        )
    }
}

/// # Safety
/// `loc` and `key` must be valid; `mutate_fn` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_insert_capped(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    shard_cap: u32,
    mutate_fn: MutateFn,
    arg: *mut c_void,
) -> bool {
    // SAFETY: forwards to `mutate_impl`.
    unsafe {
        mutate_impl(
            loc,
            key,
            hash,
            true,
            shard_cap,
            mutate_fn,
            arg,
            ptr::null_mut(),
        )
    }
}

/// # Safety
/// `loc` and `key` must be valid; `out_val` may be null.
pub(crate) unsafe extern "C" fn sift_shm_dhash_take(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    out_val: *mut c_void,
) -> bool {
    // SAFETY: acquires exclusive shard lock.
    unsafe {
        let l = &*loc;
        if l.area.is_null() || l.ctrl.is_null() {
            return false;
        }
        let cv = ctrl_view(l.ctrl);
        let sh = shard_view(l.ctrl, shard_idx(hash));
        let mut removed = false;
        sift_shm_host_lwlock_acq(sh.lock, true);
        if *sh.buckets_dp != INVALID_DSA_POINTER && *sh.nbuckets > 0 {
            let buckets = sift_shm_host_dsa_addr(l.area, *sh.buckets_dp).cast::<u64>();
            let mut link = buckets.add(bucket_idx(hash, *sh.nbuckets));
            let ks = cv.key_size as usize;
            let kslice = core::slice::from_raw_parts(key.cast::<u8>(), ks);
            while *link != INVALID_DSA_POINTER {
                let victim = *link;
                let n = sift_shm_host_dsa_addr(l.area, victim).cast::<DHashNode>();
                if (*n).hash == hash && core::slice::from_raw_parts(node_key(&cv, n), ks) == kslice
                {
                    if !out_val.is_null() && cv.val_size > 0 {
                        ptr::copy_nonoverlapping(
                            node_val(&cv, n),
                            out_val.cast::<u8>(),
                            cv.val_size as usize,
                        );
                    }
                    *link = (*n).next_dp;
                    (*n).next_dp = INVALID_DSA_POINTER;
                    *sh.entries -= 1;
                    node_decref(l.area, victim, n);
                    removed = true;
                    break;
                }
                link = &mut (*n).next_dp;
            }
        }
        sift_shm_host_lwlock_rel(sh.lock);
        removed
    }
}

/// # Safety
/// `loc`, `key`, and `pin` must be valid; `init_fn` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_pin_or_insert(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    init_fn: InitValFn,
    init_arg: *mut c_void,
    pin: *mut CDHashPin,
    created: *mut bool,
) -> bool {
    // SAFETY: shared fast-path lookup then exclusive insert.
    unsafe {
        *pin = CDHashPin {
            node_dp: INVALID_DSA_POINTER,
            val: ptr::null_mut(),
        };
        if !created.is_null() {
            *created = false;
        }
        let Some((area, cv, sh)) = open_shard_locked(loc, hash, false) else {
            return false;
        };
        let l = &*loc;
        let _ = area;
        let node = find_locked(l.area, &cv, &sh, key, hash);
        if !node.is_null() {
            (*node).refcount.fetch_add(1, Ordering::Relaxed);
            (*pin).node_dp = (*node).self_dp;
            (*pin).val = node_val(&cv, node).cast::<c_void>();
            sift_shm_host_lwlock_rel(sh.lock);
            return true;
        }
        sift_shm_host_lwlock_rel(sh.lock);

        sift_shm_host_lwlock_acq(sh.lock, true);
        if !ensure_buckets(l.area, &sh) {
            sift_shm_host_lwlock_rel(sh.lock);
            return false;
        }
        let node2 = find_locked(l.area, &cv, &sh, key, hash);
        if !node2.is_null() {
            (*node2).refcount.fetch_add(1, Ordering::Relaxed);
            (*pin).node_dp = (*node2).self_dp;
            (*pin).val = node_val(&cv, node2).cast::<c_void>();
            sift_shm_host_lwlock_rel(sh.lock);
            return true;
        }
        let dp = sift_shm_host_dsa_alloc_zero_nooom(l.area, node_bytes(&cv));
        if dp == INVALID_DSA_POINTER {
            sift_shm_host_lwlock_rel(sh.lock);
            return false;
        }
        let n = sift_shm_host_dsa_addr(l.area, dp).cast::<DHashNode>();
        (*n).self_dp = dp;
        (*n).hash = hash;
        (*n).refcount.store(2, Ordering::Relaxed);
        ptr::copy_nonoverlapping(key.cast::<u8>(), node_key(&cv, n), cv.key_size as usize);
        let val = node_val(&cv, n).cast::<c_void>();
        if let Some(inf) = init_fn {
            inf(val, init_arg);
        }
        let buckets = sift_shm_host_dsa_addr(l.area, *sh.buckets_dp).cast::<u64>();
        let b = bucket_idx(hash, *sh.nbuckets);
        (*n).next_dp = *buckets.add(b);
        *buckets.add(b) = dp;
        *sh.entries += 1;
        (*pin).node_dp = dp;
        (*pin).val = val;
        sift_shm_host_lwlock_rel(sh.lock);
        if !created.is_null() {
            *created = true;
        }
        true
    }
}

/// # Safety
/// `loc` and `pin` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_unpin(loc: *mut CDHashLocal, pin: *mut CDHashPin) {
    if pin.is_null() {
        return;
    }
    // SAFETY: clears pin and decrefs node if area attached.
    unsafe {
        let p = &mut *pin;
        if p.node_dp == INVALID_DSA_POINTER {
            return;
        }
        let dp = p.node_dp;
        p.node_dp = INVALID_DSA_POINTER;
        p.val = ptr::null_mut();
        if !loc.is_null() && !(*loc).area.is_null() {
            let n = sift_shm_host_dsa_addr((*loc).area, dp).cast::<DHashNode>();
            node_decref((*loc).area, dp, n);
        }
    }
}

/// # Safety
/// `loc` and `key` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_delete(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
) -> bool {
    // SAFETY: delegates to `sift_shm_dhash_take`.
    unsafe { sift_shm_dhash_take(loc, key, hash, ptr::null_mut()) }
}

/// # Safety
/// `loc` must be valid and `match_fn` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_delete_if(
    loc: *mut CDHashLocal,
    match_fn: MatchFn,
    arg: *mut c_void,
) -> u64 {
    // SAFETY: walks all 64 shards under exclusive shard locks.
    unsafe {
        let l = &*loc;
        if l.area.is_null() || l.ctrl.is_null() {
            return 0;
        }
        let cv = ctrl_view(l.ctrl);
        let mut removed = 0u64;
        for s in 0..SIFT_DHASH_SHARDS {
            let sh = shard_view(l.ctrl, s);
            sift_shm_host_lwlock_acq(sh.lock, true);
            if *sh.buckets_dp != INVALID_DSA_POINTER && *sh.entries > 0 {
                let buckets = sift_shm_host_dsa_addr(l.area, *sh.buckets_dp).cast::<u64>();
                let nb = *sh.nbuckets as usize;
                for i in 0..nb {
                    let mut link = buckets.add(i);
                    while *link != INVALID_DSA_POINTER {
                        let victim = *link;
                        let n = sift_shm_host_dsa_addr(l.area, victim).cast::<DHashNode>();
                        if match_fn(
                            node_key(&cv, n).cast::<c_void>(),
                            node_val(&cv, n).cast::<c_void>(),
                            arg,
                        ) {
                            *link = (*n).next_dp;
                            (*n).next_dp = INVALID_DSA_POINTER;
                            *sh.entries -= 1;
                            node_decref(l.area, victim, n);
                            removed += 1;
                        } else {
                            link = &mut (*n).next_dp;
                        }
                    }
                }
            }
            sift_shm_host_lwlock_rel(sh.lock);
        }
        removed
    }
}

/// # Safety
/// `loc` must point to a valid `SiftShmDHashLocal`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_dhash_detach(loc: *mut CDHashLocal) {
    // SAFETY: coordinates last-user teardown across `dsa.lock` and all 64 shards.
    unsafe {
        let l = &mut *loc;
        if l.area.is_null() || l.ctrl.is_null() {
            return;
        }
        let cv = ctrl_view(l.ctrl);
        sift_shm_host_lwlock_acq(cv.dsa_lock, true);
        if *cv.dsa_users > 1 || *cv.dsa_pinned {
            *cv.dsa_users -= 1;
            sift_shm_host_dsa_detach(l.area);
            l.area = ptr::null_mut();
            if !l.area_cx.is_null() {
                sift_shm_host_mcxt_delete(l.area_cx);
                l.area_cx = ptr::null_mut();
            }
            sift_shm_host_lwlock_rel(cv.dsa_lock);
            return;
        }
        sift_shm_host_lwlock_rel(cv.dsa_lock);

        for s in 0..SIFT_DHASH_SHARDS {
            let sh = shard_view(l.ctrl, s);
            sift_shm_host_lwlock_acq(sh.lock, true);
        }
        sift_shm_host_lwlock_acq(cv.dsa_lock, true);
        *cv.dsa_users -= 1;
        if *cv.dsa_users == 0 && !*cv.dsa_pinned {
            for s in 0..SIFT_DHASH_SHARDS {
                let sh = shard_view(l.ctrl, s);
                if *sh.buckets_dp != INVALID_DSA_POINTER {
                    let buckets = sift_shm_host_dsa_addr(l.area, *sh.buckets_dp).cast::<u64>();
                    let nb = *sh.nbuckets as usize;
                    for i in 0..nb {
                        let mut dp = *buckets.add(i);
                        while dp != INVALID_DSA_POINTER {
                            let n = sift_shm_host_dsa_addr(l.area, dp).cast::<DHashNode>();
                            let next = (*n).next_dp;
                            sift_shm_host_dsa_free(l.area, dp);
                            dp = next;
                        }
                    }
                    sift_shm_host_dsa_free(l.area, *sh.buckets_dp);
                    *sh.buckets_dp = INVALID_DSA_POINTER;
                    *sh.nbuckets = 0;
                    *sh.entries = 0;
                }
            }
            *cv.dsa_handle = DSA_HANDLE_INVALID;
        }
        sift_shm_host_dsa_detach(l.area);
        l.area = ptr::null_mut();
        if !l.area_cx.is_null() {
            sift_shm_host_mcxt_delete(l.area_cx);
            l.area_cx = ptr::null_mut();
        }
        sift_shm_host_lwlock_rel(cv.dsa_lock);
        for s in (0..SIFT_DHASH_SHARDS).rev() {
            let sh = shard_view(l.ctrl, s);
            sift_shm_host_lwlock_rel(sh.lock);
        }
    }
}

unsafe extern "C" {
    fn sift_shm_host_lwlock_acq(lock: *mut c_void, exclusive: bool);
    fn sift_shm_host_lwlock_rel(lock: *mut c_void);
    fn sift_shm_host_dsa_alloc_zero_nooom(area: *mut c_void, bytes: usize) -> u64;
    fn sift_shm_host_dsa_free(area: *mut c_void, dp: u64);
    fn sift_shm_host_dsa_addr(area: *mut c_void, dp: u64) -> *mut c_void;
}
