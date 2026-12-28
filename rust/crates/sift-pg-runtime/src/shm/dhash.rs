use crate::abi::consts::SIFT_DHASH_SHARDS;
pub(crate) use crate::crt::host::shm::{
    sift_shm_host_dhash_ctrl_view, sift_shm_host_dhash_shard_view, sift_shm_host_dsa_detach,
    sift_shm_host_mcxt_delete,
};
use crate::pg::externs::{
    sift_shm_host_dsa_addr, sift_shm_host_dsa_alloc_zero_nooom, sift_shm_host_dsa_free,
    sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel,
};
use crate::shm::quar_qset::INVALID_DSA_POINTER;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::align::align_up;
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
pub use sift_pg_f2_storage::host::CDHashPin;
pub use sift_pg_table::types::CDHashLocal;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDHashShardView {
    pub lock: *mut c_void,
    pub buckets_dp: *mut u64,
    pub nbuckets: *mut u32,
    pub entries: *mut u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
pub(crate) use sift_pg_table::types::{MatchFn, MutateFn, VisitFn};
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
    unsafe { n.cast::<u8>().add(key_off(cv.maxalign)) }
}
#[inline]
unsafe fn node_val(cv: &CDHashCtrlView, n: *mut DHashNode) -> *mut u8 {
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
    let mut cv = CDHashCtrlView::default();
    unsafe {
        sift_shm_host_dhash_ctrl_view(ctrl, &raw mut cv);
        cv
    }
}
unsafe fn shard_view(ctrl: *mut c_void, s: usize) -> CDHashShardView {
    let mut sv = CDHashShardView::default();
    unsafe {
        sift_shm_host_dhash_shard_view(ctrl, s as u32, &raw mut sv);
        sv
    }
}
unsafe fn node_decref(area: *mut c_void, dp: u64, n: &mut DHashNode) {
    unsafe {
        if n.refcount.fetch_sub(1, Ordering::AcqRel) == 1 {
            sift_shm_host_dsa_free(area.cast(), dp);
        }
    }
}
struct DsaAddrCache {
    #[cfg(target_pointer_width = "64")]
    seg: u64,
    #[cfg(target_pointer_width = "64")]
    base: *mut u8,
}
impl DsaAddrCache {
    #[inline(always)]
    fn new() -> Self {
        Self {
            #[cfg(target_pointer_width = "64")]
            seg: u64::MAX,
            #[cfg(target_pointer_width = "64")]
            base: ptr::null_mut(),
        }
    }
    #[inline(always)]
    unsafe fn resolve(&mut self, area: *mut c_void, dp: u64) -> *mut u8 {
        // SAFETY: caller holds the shard LWLock and does not free any node while
        // reusing this cache, so every live allocation's DSA segment stays mapped at
        // the same base address in this backend. On 64-bit PG (`SIZEOF_DSA_POINTER == 8`),
        // `dp = (seg << 40) | off` and `dsa_get_address(area, dp) == seg_base + off`.
        #[cfg(target_pointer_width = "64")]
        unsafe {
            const DSA_OFFSET_WIDTH: u32 = 40;
            const DSA_OFFSET_MASK: u64 = (1u64 << DSA_OFFSET_WIDTH) - 1;
            let seg = dp >> DSA_OFFSET_WIDTH;
            let off = (dp & DSA_OFFSET_MASK) as usize;
            if seg == self.seg {
                return self.base.add(off);
            }
            let addr = sift_shm_host_dsa_addr(area.cast(), dp).cast::<u8>();
            if !addr.is_null() {
                self.seg = seg;
                self.base = addr.sub(off);
            }
            addr
        }
        #[cfg(not(target_pointer_width = "64"))]
        unsafe {
            sift_shm_host_dsa_addr(area.cast(), dp).cast::<u8>()
        }
    }
}
unsafe fn ensure_buckets(area: *mut c_void, sh: &CDHashShardView) -> bool {
    unsafe {
        let (cur_dp, cur_nb) = (*sh.buckets_dp, *sh.nbuckets);
        let new_nb = if cur_dp != INVALID_DSA_POINTER {
            if *sh.entries < cur_nb * 2 || cur_nb >= SIFT_DHASH_MAX_BUCKETS {
                return true;
            }
            (cur_nb * 2).min(SIFT_DHASH_MAX_BUCKETS)
        } else {
            SIFT_DHASH_INIT_BUCKETS
        };
        let new_dp =
            sift_shm_host_dsa_alloc_zero_nooom(area.cast(), (new_nb as usize) * size_of::<u64>());
        if new_dp == INVALID_DSA_POINTER {
            return cur_dp != INVALID_DSA_POINTER;
        }
        let mut cache = DsaAddrCache::new();
        let new_b = cache.resolve(area, new_dp).cast::<u64>();
        if cur_dp != INVALID_DSA_POINTER {
            let old_b = cache.resolve(area, cur_dp).cast::<u64>();
            for i in 0..(cur_nb as usize) {
                let mut dp = *old_b.add(i);
                while dp != INVALID_DSA_POINTER {
                    let n = cache.resolve(area, dp).cast::<DHashNode>();
                    let next = (*n).next_dp;
                    let nb = bucket_idx((*n).hash, new_nb);
                    (*n).next_dp = *new_b.add(nb);
                    *new_b.add(nb) = dp;
                    dp = next;
                }
            }
            sift_shm_host_dsa_free(area.cast(), cur_dp);
        }
        *sh.buckets_dp = new_dp;
        *sh.nbuckets = new_nb;
        true
    }
}
unsafe fn key_equal(nkey: *const u8, key: *const u8, ks: usize) -> bool {
    unsafe {
        match ks {
            8 => nkey.cast::<u64>().read_unaligned() == key.cast::<u64>().read_unaligned(),
            12 => {
                nkey.cast::<u64>().read_unaligned() == key.cast::<u64>().read_unaligned()
                    && nkey.add(8).cast::<u32>().read_unaligned()
                        == key.add(8).cast::<u32>().read_unaligned()
            }
            16 => nkey.cast::<u128>().read_unaligned() == key.cast::<u128>().read_unaligned(),
            24 => {
                nkey.cast::<u128>().read_unaligned() == key.cast::<u128>().read_unaligned()
                    && nkey.add(16).cast::<u64>().read_unaligned()
                        == key.add(16).cast::<u64>().read_unaligned()
            }
            32 => {
                nkey.cast::<[u128; 2]>().read_unaligned()
                    == key.cast::<[u128; 2]>().read_unaligned()
            }
            40 => {
                nkey.cast::<[u128; 2]>().read_unaligned()
                    == key.cast::<[u128; 2]>().read_unaligned()
                    && nkey.add(32).cast::<u64>().read_unaligned()
                        == key.add(32).cast::<u64>().read_unaligned()
            }
            _ => {
                let mut i = 0usize;
                while i + 8 <= ks {
                    if nkey.add(i).cast::<u64>().read_unaligned()
                        != key.add(i).cast::<u64>().read_unaligned()
                    {
                        return false;
                    }
                    i += 8;
                }
                if i < ks {
                    core::slice::from_raw_parts(nkey.add(i), ks - i)
                        == core::slice::from_raw_parts(key.add(i), ks - i)
                } else {
                    true
                }
            }
        }
    }
}
#[inline(always)]
unsafe fn find_locked(
    area: *mut c_void,
    cv: &CDHashCtrlView,
    sh: &CDHashShardView,
    key: *const c_void,
    hash: u64,
) -> *mut DHashNode {
    unsafe {
        let (bdp, nb) = (*sh.buckets_dp, *sh.nbuckets);
        if bdp == INVALID_DSA_POINTER || nb == 0 {
            return ptr::null_mut();
        }
        let mut cache = DsaAddrCache::new();
        let buckets = cache.resolve(area, bdp).cast::<u64>();
        let mut dp = *buckets.add(bucket_idx(hash, nb));
        let ks = cv.key_size as usize;
        let key = key.cast::<u8>();
        while dp != INVALID_DSA_POINTER {
            let n = cache.resolve(area, dp).cast::<DHashNode>();
            if (*n).hash == hash && key_equal(node_key(cv, n), key, ks) {
                return n;
            }
            dp = (*n).next_dp;
        }
        ptr::null_mut()
    }
}
unsafe fn evict_one(area: *mut c_void, sh: &CDHashShardView, b: usize) {
    unsafe {
        let nb = *sh.nbuckets as usize;
        let buckets = sift_shm_host_dsa_addr(area.cast(), *sh.buckets_dp).cast::<u64>();
        for i in 0..nb {
            let link = buckets.add((b + i) % nb);
            if *link != INVALID_DSA_POINTER {
                let victim = *link;
                let n = sift_shm_host_dsa_addr(area.cast(), victim).cast::<DHashNode>();
                *link = (*n).next_dp;
                (*n).next_dp = INVALID_DSA_POINTER;
                *sh.entries -= 1;
                node_decref(area, victim, &mut *(n));
                return;
            }
        }
    }
}
pub unsafe fn sift_shm_dhash_lookup_copy(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    out_val: *mut c_void,
) -> bool {
    unsafe {
        let Some((area, cv, sh)) = open_shard_locked(loc, hash, false) else {
            return false;
        };
        let n = find_locked(area, &cv, &sh, key, hash);
        let found = !n.is_null();
        if found && !out_val.is_null() && cv.val_size > 0 {
            ptr::copy_nonoverlapping(node_val(&cv, n), out_val.cast::<u8>(), cv.val_size as usize);
        }
        sift_shm_host_lwlock_rel(sh.lock);
        found
    }
}
pub unsafe fn sift_shm_dhash_visit(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    visit_fn: VisitFn,
    arg: *mut c_void,
) -> bool {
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
struct MutateImplArgs {
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    insert_if_missing: bool,
    shard_cap: u32,
    mutate_fn: MutateFn,
    arg: *mut c_void,
    created: *mut bool,
}
unsafe fn mutate_impl(
    MutateImplArgs {
        loc,
        key,
        hash,
        insert_if_missing,
        shard_cap,
        mutate_fn,
        arg,
        created,
    }: MutateImplArgs,
) -> bool {
    unsafe {
        sift_pg_base::guard::write_opt(created, false);
        let Some((area, cv, sh)) = open_shard_locked(loc, hash, true) else {
            return false;
        };
        let (l, _) = (&*loc, area);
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
            let dp = sift_shm_host_dsa_alloc_zero_nooom(l.area.cast(), node_bytes(&cv));
            if dp == INVALID_DSA_POINTER {
                sift_shm_host_lwlock_rel(sh.lock);
                return false;
            }
            node = sift_shm_host_dsa_addr(l.area.cast(), dp).cast::<DHashNode>();
            (*node).self_dp = dp;
            (*node).hash = hash;
            (*node).refcount.store(1, Ordering::Relaxed);
            ptr::copy_nonoverlapping(key.cast::<u8>(), node_key(&cv, node), cv.key_size as usize);
            let buckets = sift_shm_host_dsa_addr(l.area.cast(), *sh.buckets_dp).cast::<u64>();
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
        sift_pg_base::guard::write_opt(created, is_new);
        true
    }
}
pub unsafe fn sift_shm_dhash_mutate(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    insert_if_missing: bool,
    mutate_fn: MutateFn,
    arg: *mut c_void,
    created: *mut bool,
) -> bool {
    unsafe {
        mutate_impl(MutateImplArgs {
            loc,
            key,
            hash,
            insert_if_missing,
            shard_cap: 0,
            mutate_fn,
            arg,
            created,
        })
    }
}
pub unsafe fn sift_shm_dhash_insert_capped(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    shard_cap: u32,
    mutate_fn: MutateFn,
    arg: *mut c_void,
) -> bool {
    unsafe {
        mutate_impl(MutateImplArgs {
            loc,
            key,
            hash,
            insert_if_missing: true,
            shard_cap,
            mutate_fn,
            arg,
            created: ptr::null_mut(),
        })
    }
}
pub(crate) unsafe fn sift_shm_dhash_take(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    out_val: *mut c_void,
) -> bool {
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
            let mut cache = DsaAddrCache::new();
            let buckets = cache.resolve(l.area, *sh.buckets_dp).cast::<u64>();
            let mut link = buckets.add(bucket_idx(hash, *sh.nbuckets));
            let ks = cv.key_size as usize;
            let key = key.cast::<u8>();
            while *link != INVALID_DSA_POINTER {
                let victim = *link;
                let n = cache.resolve(l.area, victim).cast::<DHashNode>();
                if (*n).hash == hash && key_equal(node_key(&cv, n), key, ks) {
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
                    node_decref(l.area, victim, &mut *(n));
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
pub unsafe fn sift_shm_dhash_pin_or_insert(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    init_fn: InitValFn,
    init_arg: *mut c_void,
    pin: *mut CDHashPin,
    created: *mut bool,
) -> bool {
    unsafe {
        *pin = CDHashPin {
            node_dp: INVALID_DSA_POINTER,
            val: ptr::null_mut(),
        };
        sift_pg_base::guard::write_opt(created, false);
        let Some((area, cv, sh)) = open_shard_locked(loc, hash, false) else {
            return false;
        };
        let (l, _) = (&*loc, area);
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
        let dp = sift_shm_host_dsa_alloc_zero_nooom(l.area.cast(), node_bytes(&cv));
        if dp == INVALID_DSA_POINTER {
            sift_shm_host_lwlock_rel(sh.lock);
            return false;
        }
        let n = sift_shm_host_dsa_addr(l.area.cast(), dp).cast::<DHashNode>();
        (*n).self_dp = dp;
        (*n).hash = hash;
        (*n).refcount.store(2, Ordering::Relaxed);
        ptr::copy_nonoverlapping(key.cast::<u8>(), node_key(&cv, n), cv.key_size as usize);
        let val = node_val(&cv, n).cast::<c_void>();
        if let Some(inf) = init_fn {
            inf(val, init_arg);
        }
        let buckets = sift_shm_host_dsa_addr(l.area.cast(), *sh.buckets_dp).cast::<u64>();
        let b = bucket_idx(hash, *sh.nbuckets);
        (*n).next_dp = *buckets.add(b);
        *buckets.add(b) = dp;
        *sh.entries += 1;
        (*pin).node_dp = dp;
        (*pin).val = val;
        sift_shm_host_lwlock_rel(sh.lock);
        sift_pg_base::guard::write_opt(created, true);
        true
    }
}
pub unsafe fn sift_shm_dhash_unpin(loc: *mut CDHashLocal, pin: *mut CDHashPin) {
    if pin.is_null() {
        return;
    }
    unsafe {
        let p = &mut *pin;
        if p.node_dp == INVALID_DSA_POINTER {
            return;
        }
        let dp = p.node_dp;
        p.node_dp = INVALID_DSA_POINTER;
        p.val = ptr::null_mut();
        if !loc.is_null() && !(*loc).area.is_null() {
            let n = sift_shm_host_dsa_addr((*loc).area.cast(), dp).cast::<DHashNode>();
            node_decref((*loc).area, dp, &mut *(n));
        }
    }
}
pub unsafe fn sift_shm_dhash_delete(loc: *mut CDHashLocal, key: *const c_void, hash: u64) -> bool {
    unsafe { sift_shm_dhash_take(loc, key, hash, ptr::null_mut()) }
}
pub unsafe fn sift_shm_dhash_delete_if(
    loc: *mut CDHashLocal,
    match_fn: MatchFn,
    arg: *mut c_void,
) -> u64 {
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
                let buckets = sift_shm_host_dsa_addr(l.area.cast(), *sh.buckets_dp).cast::<u64>();
                let nb = *sh.nbuckets as usize;
                for i in 0..nb {
                    let mut link = buckets.add(i);
                    while *link != INVALID_DSA_POINTER {
                        let victim = *link;
                        let n = sift_shm_host_dsa_addr(l.area.cast(), victim).cast::<DHashNode>();
                        if match_fn(
                            node_key(&cv, n).cast::<c_void>(),
                            node_val(&cv, n).cast::<c_void>(),
                            arg,
                        ) {
                            *link = (*n).next_dp;
                            (*n).next_dp = INVALID_DSA_POINTER;
                            *sh.entries -= 1;
                            node_decref(l.area, victim, &mut *(n));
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
pub unsafe fn sift_shm_dhash_detach(loc: *mut CDHashLocal) {
    unsafe {
        let l = &mut *loc;
        if l.area.is_null() || l.ctrl.is_null() {
            return;
        }
        let cv = ctrl_view(l.ctrl);
        sift_shm_host_lwlock_acq(cv.dsa_lock, true);
        if *cv.dsa_users > 1 || *cv.dsa_pinned {
            *cv.dsa_users -= 1;
            sift_shm_host_dsa_detach(l.area.cast());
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
                    let buckets =
                        sift_shm_host_dsa_addr(l.area.cast(), *sh.buckets_dp).cast::<u64>();
                    let nb = *sh.nbuckets as usize;
                    for i in 0..nb {
                        let mut dp = *buckets.add(i);
                        while dp != INVALID_DSA_POINTER {
                            let n = sift_shm_host_dsa_addr(l.area.cast(), dp).cast::<DHashNode>();
                            let next = (*n).next_dp;
                            sift_shm_host_dsa_free(l.area.cast(), dp);
                            dp = next;
                        }
                    }
                    sift_shm_host_dsa_free(l.area.cast(), *sh.buckets_dp);
                    *sh.buckets_dp = INVALID_DSA_POINTER;
                    *sh.nbuckets = 0;
                    *sh.entries = 0;
                }
            }
            *cv.dsa_handle = DSA_HANDLE_INVALID;
        }
        sift_shm_host_dsa_detach(l.area.cast());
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
