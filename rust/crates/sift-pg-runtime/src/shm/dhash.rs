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
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_shm::slot_math::{DHashLayout, dhash_bucket_idx, dhash_next_nbuckets, dhash_shard_idx};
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
fn layout_of(cv: &CDHashCtrlView) -> DHashLayout {
    DHashLayout::new(
        size_of::<DHashNode>(),
        cv.key_size as usize,
        cv.val_size as usize,
        cv.maxalign,
    )
}
#[inline]
fn node_bytes(cv: &CDHashCtrlView) -> usize {
    layout_of(cv).node_bytes()
}
#[inline]
unsafe fn node_key(cv: &CDHashCtrlView, n: *mut DHashNode) -> *mut u8 {
    unsafe { n.cast::<u8>().add(layout_of(cv).key_off()) }
}
#[inline]
unsafe fn node_val(cv: &CDHashCtrlView, n: *mut DHashNode) -> *mut u8 {
    unsafe { n.cast::<u8>().add(layout_of(cv).val_off()) }
}
#[inline]
fn shard_idx(hash: u64) -> usize {
    dhash_shard_idx(hash, SIFT_DHASH_SHARDS)
}
#[inline]
fn bucket_idx(hash: u64, nbuckets: u32) -> usize {
    dhash_bucket_idx(hash, nbuckets)
}
unsafe fn ctrl_view(ctrl: *mut c_void) -> CDHashCtrlView {
    let mut cv = CDHashCtrlView::default();
    unsafe {
        sift_shm_host_dhash_ctrl_view(ctrl.cast(), &raw mut cv);
        cv
    }
}
unsafe fn shard_view(ctrl: *mut c_void, s: usize) -> CDHashShardView {
    let mut sv = CDHashShardView::default();
    unsafe {
        sift_shm_host_dhash_shard_view(ctrl.cast(), s as u32, &raw mut sv);
        sv
    }
}
unsafe fn node_decref(area: *mut sift_abi::PgDsaArea, dp: u64, n: &mut DHashNode) {
    unsafe {
        if n.refcount.fetch_sub(1, Ordering::AcqRel) == 1 {
            sift_shm_host_dsa_free(area, dp);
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
    unsafe fn resolve(&mut self, area: *mut sift_abi::PgDsaArea, dp: u64) -> *mut u8 {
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
            let addr = sift_shm_host_dsa_addr(area, dp).cast::<u8>();
            if !addr.is_null() {
                self.seg = seg;
                self.base = addr.sub(off);
            }
            addr
        }
        #[cfg(not(target_pointer_width = "64"))]
        unsafe {
            sift_shm_host_dsa_addr(area, dp).cast::<u8>()
        }
    }
}
unsafe fn ensure_buckets(area: *mut sift_abi::PgDsaArea, sh: &CDHashShardView) -> bool {
    unsafe {
        let (cur_dp, cur_nb) = (*sh.buckets_dp, *sh.nbuckets);
        let Some(new_nb) = dhash_next_nbuckets(cur_dp != INVALID_DSA_POINTER, *sh.entries, cur_nb)
        else {
            return true;
        };
        let new_dp = sift_shm_host_dsa_alloc_zero_nooom(area, (new_nb as usize) * size_of::<u64>());
        if new_dp == INVALID_DSA_POINTER {
            return cur_dp != INVALID_DSA_POINTER;
        }
        let mut cache = DsaAddrCache::new();
        let new_ptr: *mut u64 = cache.resolve(area, new_dp).cast();
        let new_b = opt_slice_mut(new_ptr, new_nb as usize);
        if cur_dp != INVALID_DSA_POINTER {
            let old_ptr: *const u64 = cache.resolve(area, cur_dp).cast();
            let old_b = opt_slice(old_ptr, cur_nb as usize);
            for &bucket_head in old_b {
                let mut dp = bucket_head;
                while dp != INVALID_DSA_POINTER {
                    let node = &mut *cache.resolve(area, dp).cast::<DHashNode>();
                    let next = node.next_dp;
                    let nb = bucket_idx(node.hash, new_nb);
                    node.next_dp = new_b[nb];
                    new_b[nb] = dp;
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
                    sift_pg_base::guard::opt_slice(nkey.add(i), ks - i)
                        == sift_pg_base::guard::opt_slice(key.add(i), ks - i)
                } else {
                    true
                }
            }
        }
    }
}
#[inline(always)]
unsafe fn find_locked(
    area: *mut sift_abi::PgDsaArea,
    cv: &CDHashCtrlView,
    sh: &CDHashShardView,
    key: *const u8,
    hash: u64,
) -> *mut DHashNode {
    unsafe {
        let (bdp, nb) = (*sh.buckets_dp, *sh.nbuckets);
        if bdp == INVALID_DSA_POINTER || nb == 0 {
            return ptr::null_mut();
        }
        let mut cache = DsaAddrCache::new();
        let bptr: *const u64 = cache.resolve(area, bdp).cast();
        let buckets = opt_slice(bptr, nb as usize);
        let mut dp = buckets[bucket_idx(hash, nb)];
        let ks = cv.key_size as usize;
        let key = key.cast::<u8>();
        while dp != INVALID_DSA_POINTER {
            let n = cache.resolve(area, dp).cast::<DHashNode>();
            let node = &*n;
            if node.hash == hash && key_equal(node_key(cv, n), key, ks) {
                return n;
            }
            dp = node.next_dp;
        }
        ptr::null_mut()
    }
}
unsafe fn evict_one(area: *mut sift_abi::PgDsaArea, sh: &CDHashShardView, b: usize) {
    unsafe {
        let nb = *sh.nbuckets as usize;
        let bptr: *mut u64 = sift_shm_host_dsa_addr(area, *sh.buckets_dp).cast();
        let buckets = opt_slice_mut(bptr, nb);
        for i in 0..nb {
            let link = &mut buckets[(b + i) % nb];
            if *link != INVALID_DSA_POINTER {
                let victim = *link;
                let node = &mut *sift_shm_host_dsa_addr(area, victim).cast::<DHashNode>();
                *link = node.next_dp;
                node.next_dp = INVALID_DSA_POINTER;
                *sh.entries -= 1;
                node_decref(area, victim, node);
                return;
            }
        }
    }
}
pub unsafe fn sift_shm_dhash_lookup_copy(
    loc: *mut CDHashLocal,
    key: *const u8,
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
            sift_pg_base::guard::copy_opt(
                node_val(&cv, n),
                out_val.cast::<u8>(),
                cv.val_size as usize,
            );
        }
        sift_shm_host_lwlock_rel(sh.lock.cast());
        found
    }
}
pub unsafe fn sift_shm_dhash_visit(
    loc: *mut CDHashLocal,
    key: *const u8,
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
            vf(node_val(&cv, n).cast(), arg);
        }
        sift_shm_host_lwlock_rel(sh.lock.cast());
        !n.is_null()
    }
}
unsafe fn open_shard_locked(
    loc: *mut CDHashLocal,
    hash: u64,
    exclusive: bool,
) -> Option<(*mut sift_abi::PgDsaArea, CDHashCtrlView, CDHashShardView)> {
    unsafe {
        let l = &*loc;
        if l.area.is_null() || l.ctrl.is_null() {
            return None;
        }
        let cv = ctrl_view(l.ctrl);
        let sh = shard_view(l.ctrl, shard_idx(hash));
        sift_shm_host_lwlock_acq(sh.lock.cast(), exclusive);
        Some((l.area.cast(), cv, sh))
    }
}

unsafe fn mutate_impl(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    insert_if_missing: bool,
    shard_cap: u32,
    mutate_fn: MutateFn,
    arg: *mut c_void,
    created: *mut bool,
) -> bool {
    unsafe {
        sift_pg_base::guard::write_opt(created, false);
        let Some((area, cv, sh)) = open_shard_locked(loc, hash, true) else {
            return false;
        };
        let mut node = find_locked(area, &cv, &sh, key, hash);
        let mut is_new = false;
        if node.is_null() {
            if !insert_if_missing || !ensure_buckets(area, &sh) {
                sift_shm_host_lwlock_rel(sh.lock.cast());
                return false;
            }
            if shard_cap > 0 && *sh.entries >= shard_cap {
                evict_one(area, &sh, bucket_idx(hash, *sh.nbuckets));
            }
            let dp = sift_shm_host_dsa_alloc_zero_nooom(area, node_bytes(&cv));
            if dp == INVALID_DSA_POINTER {
                sift_shm_host_lwlock_rel(sh.lock.cast());
                return false;
            }
            node = sift_shm_host_dsa_addr(area, dp).cast::<DHashNode>();
            let node_ref = &mut *node;
            node_ref.self_dp = dp;
            node_ref.hash = hash;
            node_ref.refcount.store(1, Ordering::Relaxed);
            sift_pg_base::guard::copy_opt(
                key.cast::<u8>(),
                node_key(&cv, node),
                cv.key_size as usize,
            );
            let nb = *sh.nbuckets;
            let bptr: *mut u64 = sift_shm_host_dsa_addr(area, *sh.buckets_dp).cast();
            let buckets = opt_slice_mut(bptr, nb as usize);
            let b = bucket_idx(hash, nb);
            node_ref.next_dp = buckets[b];
            buckets[b] = dp;
            *sh.entries += 1;
            is_new = true;
        }
        if let Some(mf) = mutate_fn {
            mf(node_val(&cv, node).cast(), is_new, arg);
        }
        sift_shm_host_lwlock_rel(sh.lock.cast());
        sift_pg_base::guard::write_opt(created, is_new);
        true
    }
}
pub unsafe fn sift_shm_dhash_mutate(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    insert_if_missing: bool,
    mutate_fn: MutateFn,
    arg: *mut c_void,
    created: *mut bool,
) -> bool {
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
pub unsafe fn sift_shm_dhash_insert_capped(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    shard_cap: u32,
    mutate_fn: MutateFn,
    arg: *mut c_void,
) -> bool {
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
pub(crate) unsafe fn sift_shm_dhash_take(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    out_val: *mut c_void,
) -> bool {
    unsafe {
        let l = &*loc;
        if l.area.is_null() || l.ctrl.is_null() {
            return false;
        }
        let area = l.area.cast();
        let cv = ctrl_view(l.ctrl);
        let sh = shard_view(l.ctrl, shard_idx(hash));
        let mut removed = false;
        sift_shm_host_lwlock_acq(sh.lock.cast(), true);
        if *sh.buckets_dp != INVALID_DSA_POINTER && *sh.nbuckets > 0 {
            let mut cache = DsaAddrCache::new();
            let buckets = cache.resolve(area, *sh.buckets_dp).cast::<u64>();
            let mut link = buckets.add(bucket_idx(hash, *sh.nbuckets));
            let ks = cv.key_size as usize;
            let key = key.cast::<u8>();
            while *link != INVALID_DSA_POINTER {
                let victim = *link;
                let n = cache.resolve(area, victim).cast::<DHashNode>();
                let node = &mut *n;
                if node.hash == hash && key_equal(node_key(&cv, n), key, ks) {
                    if !out_val.is_null() && cv.val_size > 0 {
                        sift_pg_base::guard::copy_opt(
                            node_val(&cv, n),
                            out_val.cast::<u8>(),
                            cv.val_size as usize,
                        );
                    }
                    *link = node.next_dp;
                    node.next_dp = INVALID_DSA_POINTER;
                    *sh.entries -= 1;
                    node_decref(area, victim, node);
                    removed = true;
                    break;
                }
                link = &raw mut node.next_dp;
            }
        }
        sift_shm_host_lwlock_rel(sh.lock.cast());
        removed
    }
}
pub unsafe fn sift_shm_dhash_pin_or_insert(
    loc: *mut CDHashLocal,
    key: *const u8,
    hash: u64,
    init_fn: InitValFn,
    init_arg: *mut c_void,
    pin: *mut CDHashPin,
    created: *mut bool,
) -> bool {
    unsafe {
        let pin_ref = &mut *pin;
        *pin_ref = CDHashPin {
            node_dp: INVALID_DSA_POINTER,
            val: ptr::null_mut(),
        };
        sift_pg_base::guard::write_opt(created, false);
        let Some((area, cv, sh)) = open_shard_locked(loc, hash, false) else {
            return false;
        };
        let node = find_locked(area, &cv, &sh, key, hash);
        if !node.is_null() {
            let nref = &*node;
            nref.refcount.fetch_add(1, Ordering::Relaxed);
            pin_ref.node_dp = nref.self_dp;
            pin_ref.val = node_val(&cv, node).cast();
            sift_shm_host_lwlock_rel(sh.lock.cast());
            return true;
        }
        sift_shm_host_lwlock_rel(sh.lock.cast());
        sift_shm_host_lwlock_acq(sh.lock.cast(), true);
        if !ensure_buckets(area, &sh) {
            sift_shm_host_lwlock_rel(sh.lock.cast());
            return false;
        }
        let node2 = find_locked(area, &cv, &sh, key, hash);
        if !node2.is_null() {
            let nref = &*node2;
            nref.refcount.fetch_add(1, Ordering::Relaxed);
            pin_ref.node_dp = nref.self_dp;
            pin_ref.val = node_val(&cv, node2).cast();
            sift_shm_host_lwlock_rel(sh.lock.cast());
            return true;
        }
        let dp = sift_shm_host_dsa_alloc_zero_nooom(area, node_bytes(&cv));
        if dp == INVALID_DSA_POINTER {
            sift_shm_host_lwlock_rel(sh.lock.cast());
            return false;
        }
        let n = sift_shm_host_dsa_addr(area, dp).cast::<DHashNode>();
        let nref = &mut *n;
        nref.self_dp = dp;
        nref.hash = hash;
        nref.refcount.store(2, Ordering::Relaxed);
        sift_pg_base::guard::copy_opt(key.cast::<u8>(), node_key(&cv, n), cv.key_size as usize);
        let val = node_val(&cv, n).cast();
        if let Some(inf) = init_fn {
            inf(val, init_arg);
        }
        let nb = *sh.nbuckets;
        let bptr: *mut u64 = sift_shm_host_dsa_addr(area, *sh.buckets_dp).cast();
        let buckets = opt_slice_mut(bptr, nb as usize);
        let b = bucket_idx(hash, nb);
        nref.next_dp = buckets[b];
        buckets[b] = dp;
        *sh.entries += 1;
        pin_ref.node_dp = dp;
        pin_ref.val = val;
        sift_shm_host_lwlock_rel(sh.lock.cast());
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
        if !loc.is_null() {
            let area = (&*loc).area;
            if !area.is_null() {
                let n = &mut *sift_shm_host_dsa_addr(area.cast(), dp).cast::<DHashNode>();
                node_decref(area.cast(), dp, n);
            }
        }
    }
}
pub unsafe fn sift_shm_dhash_delete(loc: *mut CDHashLocal, key: *const u8, hash: u64) -> bool {
    unsafe { sift_shm_dhash_take(loc, key.cast(), hash, ptr::null_mut()) }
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
        let area = l.area.cast();
        let cv = ctrl_view(l.ctrl);
        let mut removed = 0u64;
        for s in 0..SIFT_DHASH_SHARDS {
            let sh = shard_view(l.ctrl, s);
            sift_shm_host_lwlock_acq(sh.lock.cast(), true);
            if *sh.buckets_dp != INVALID_DSA_POINTER && *sh.entries > 0 {
                let nb = *sh.nbuckets as usize;
                let bptr: *mut u64 = sift_shm_host_dsa_addr(area, *sh.buckets_dp).cast();
                let buckets = opt_slice_mut(bptr, nb);
                for slot in buckets {
                    let mut link: *mut u64 = slot;
                    while *link != INVALID_DSA_POINTER {
                        let victim = *link;
                        let n = sift_shm_host_dsa_addr(area, victim).cast::<DHashNode>();
                        let node = &mut *n;
                        if match_fn(node_key(&cv, n).cast(), node_val(&cv, n).cast(), arg) {
                            *link = node.next_dp;
                            node.next_dp = INVALID_DSA_POINTER;
                            *sh.entries -= 1;
                            node_decref(area, victim, node);
                            removed += 1;
                        } else {
                            link = &raw mut node.next_dp;
                        }
                    }
                }
            }
            sift_shm_host_lwlock_rel(sh.lock.cast());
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
        sift_shm_host_lwlock_acq(cv.dsa_lock.cast(), true);
        if *cv.dsa_users > 1 || *cv.dsa_pinned {
            *cv.dsa_users -= 1;
            sift_shm_host_dsa_detach(l.area.cast());
            l.area = ptr::null_mut();
            if !l.area_cx.is_null() {
                sift_shm_host_mcxt_delete(l.area_cx);
                l.area_cx = ptr::null_mut();
            }
            sift_shm_host_lwlock_rel(cv.dsa_lock.cast());
            return;
        }
        sift_shm_host_lwlock_rel(cv.dsa_lock.cast());
        for s in 0..SIFT_DHASH_SHARDS {
            let sh = shard_view(l.ctrl, s);
            sift_shm_host_lwlock_acq(sh.lock.cast(), true);
        }
        sift_shm_host_lwlock_acq(cv.dsa_lock.cast(), true);
        *cv.dsa_users -= 1;
        if *cv.dsa_users == 0 && !*cv.dsa_pinned {
            for s in 0..SIFT_DHASH_SHARDS {
                let sh = shard_view(l.ctrl, s);
                if *sh.buckets_dp != INVALID_DSA_POINTER {
                    let nb = *sh.nbuckets as usize;
                    let bptr: *const u64 =
                        sift_shm_host_dsa_addr(l.area.cast(), *sh.buckets_dp).cast();
                    let buckets = opt_slice(bptr, nb);
                    for &bucket_head in buckets {
                        let mut dp = bucket_head;
                        while dp != INVALID_DSA_POINTER {
                            let next = (&*sift_shm_host_dsa_addr(l.area.cast(), dp)
                                .cast::<DHashNode>())
                                .next_dp;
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
        sift_shm_host_lwlock_rel(cv.dsa_lock.cast());
        for s in (0..SIFT_DHASH_SHARDS).rev() {
            let sh = shard_view(l.ctrl, s);
            sift_shm_host_lwlock_rel(sh.lock.cast());
        }
    }
}
