use crate::abi::consts::{SIFT_ESC_STRIPES, SIFT_FAST_SHARDS, SIFT_LOCK_PART_ESC_SLOTS};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering, fence};
use sift_pg_table::leaf::lock::CSiftRowLockShmLayout;
pub use sift_pg_table::types::{
    CEscModes, CFastBitmap, CFastIntent, CFastLayoutView, CFastProc, CPartEscEntry,
};
pub(crate) use sift_pg_table::types::{FAST_PER_PROC, FAST_WORDS};
use sift_shm::RelFileLocator;
#[inline]
const fn lock_key(part_id: u64) -> u64 {
    if part_id == SIFT_ESC_PART_ALL {
        SIFT_ESC_PART_ALL
    } else {
        1 + (part_id % SIFT_LOCK_PART_ESC_SLOTS)
    }
}
#[inline]
fn loc_eq(a: RelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
#[inline]
unsafe fn load_loc_relaxed(p: *const RelFileLocator) -> RelFileLocator {
    unsafe {
        let a = p.cast::<AtomicU32>();
        RelFileLocator {
            spc_oid: (*a).load(Ordering::Relaxed),
            db_oid: (*a.add(1)).load(Ordering::Relaxed),
            rel_number: (*a.add(2)).load(Ordering::Relaxed),
        }
    }
}
#[inline]
unsafe fn store_loc_relaxed(p: *mut RelFileLocator, loc: RelFileLocator) {
    unsafe {
        let a = p.cast::<AtomicU32>();
        (*a).store(loc.spc_oid, Ordering::Relaxed);
        (*a.add(1)).store(loc.db_oid, Ordering::Relaxed);
        (*a.add(2)).store(loc.rel_number, Ordering::Relaxed);
    }
}
unsafe fn layout_view(s: *mut CSiftRowLockShmLayout) -> CFastLayoutView {
    let mut v = core::mem::MaybeUninit::<CFastLayoutView>::zeroed();
    unsafe {
        sift_fi_host_view(s, v.as_mut_ptr());
        v.assume_init()
    }
}
#[inline]
unsafe fn stripe_of(loc: *const RelFileLocator, part_id: u64) -> usize {
    (unsafe { sift_fi_host_stripe_of(loc, lock_key(part_id)) } as usize) & (SIFT_ESC_STRIPES - 1)
}
#[inline]
fn proc_active(p: &CFastProc) -> bool {
    p.used.iter().any(|u| u.load(Ordering::Relaxed) != 0)
}
unsafe fn slot_write(v: &CFastLayoutView, p: *mut CFastProc, j: usize, mode: u32) {
    unsafe {
        let i = &(*p).slot[j];
        let used = &(*p).used[j / 64];
        let pn = v.my_procno as usize;
        let shard = pn % SIFT_FAST_SHARDS;
        let batch = pn / (64 * SIFT_FAST_SHARDS);
        let active = &(*v.active.add(batch * SIFT_FAST_SHARDS + shard)).bits;
        let bit = 1u64 << (j % 64);
        let proc_bit = 1u64 << ((pn / SIFT_FAST_SHARDS) % 64);
        let before = i.mode.load(Ordering::Relaxed);
        let loc = load_loc_relaxed(&i.locator);
        let pid = i.part_id.load(Ordering::Relaxed);
        let st = stripe_of(&loc, pid);
        if before == 0 && mode != 0 {
            if !proc_active(&*(p)) {
                active.fetch_or(proc_bit, Ordering::AcqRel);
            }
            (*v.fast_active[shard].add(st)).fetch_add(1, Ordering::AcqRel);
            used.store(used.load(Ordering::Relaxed) | bit, Ordering::Relaxed);
        }
        i.mode.store(mode, Ordering::SeqCst);
        if before != 0 && mode == 0 {
            used.store(used.load(Ordering::Relaxed) & !bit, Ordering::Relaxed);
            (*v.fast_active[shard].add(st)).fetch_sub(1, Ordering::AcqRel);
            if !proc_active(&*(p)) {
                active.fetch_and(!proc_bit, Ordering::AcqRel);
            }
        }
    }
}
fn mine_proc(v: &CFastLayoutView) -> *mut CFastProc {
    if v.my_procno >= 0 && v.my_procno < v.nprocs {
        unsafe { v.procs.add(v.my_procno as usize) }
    } else {
        ptr::null_mut()
    }
}
fn free_slot(p: &CFastProc) -> i32 {
    {
        for (w, u) in p.used.iter().enumerate() {
            let free = !u.load(Ordering::Relaxed);
            if free != 0 {
                return (w * 64 + free.trailing_zeros() as usize) as i32;
            }
        }
    }
    -1
}
pub unsafe fn sift_fast_intent_init(s: *mut CSiftRowLockShmLayout) {
    unsafe {
        let v = layout_view(s);
        for sh in 0..SIFT_FAST_SHARDS {
            for st in 0..SIFT_ESC_STRIPES {
                (*v.fast_active[sh].add(st)).store(0, Ordering::Relaxed);
            }
        }
        for w in 0..(v.active_words as usize) {
            (*v.active.add(w)).bits.store(0, Ordering::Relaxed);
        }
        for pn in 0..(v.nprocs as usize) {
            let p = &*v.procs.add(pn);
            for u in &p.used {
                u.store(0, Ordering::Relaxed);
            }
            for sl in &p.slot {
                sl.mode.store(0, Ordering::Relaxed);
                sl.seq.store(0, Ordering::Relaxed);
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_fast_intent_set(
    s: *mut CSiftRowLockShmLayout,
    loc: *const RelFileLocator,
    part_id: u64,
    mut slot: i32,
    mode: u32,
    epoch: u32,
    top_xid: u32,
) -> i32 {
    unsafe {
        let v = layout_view(s);
        let p = mine_proc(&v);
        if p.is_null() {
            return -1;
        }
        if slot < 0 {
            slot = free_slot(&*(p));
            if slot < 0 {
                return -1;
            }
        }
        let su = slot as usize;
        let i = &mut (*p).slot[su];
        let before = i.mode.load(Ordering::Relaxed);
        if before == 0 {
            i.seq.fetch_add(1, Ordering::AcqRel);
            store_loc_relaxed(&mut i.locator, *loc);
            i.part_id.store(part_id, Ordering::Relaxed);
            i.xid.store(top_xid, Ordering::Relaxed);
            i.seq.fetch_add(1, Ordering::AcqRel);
        }
        slot_write(&v, p, su, mode + 1);
        let st = stripe_of(loc, part_id);
        if (*v.esc_coarse_active[st]).load(Ordering::Relaxed) == 0 {
            fence(Ordering::Acquire);
            if (*v.prepared_epoch).load(Ordering::Relaxed) == epoch {
                return slot;
            }
        }
        slot_write(&v, p, su, before);
        -1
    }
}
pub unsafe fn sift_fast_intent_restore(s: *mut CSiftRowLockShmLayout, slot: i32, mode: i32) {
    unsafe {
        let v = layout_view(s);
        let p = mine_proc(&v);
        if !p.is_null() && slot >= 0 && (slot as usize) < FAST_PER_PROC {
            let m = if mode < 0 { 0 } else { (mode as u32) + 1 };
            slot_write(&v, p, slot as usize, m);
        }
    }
}
pub unsafe fn sift_fast_intent_release_all(s: *mut CSiftRowLockShmLayout) {
    unsafe {
        let v = layout_view(s);
        let p = mine_proc(&v);
        if p.is_null() {
            return;
        }
        for w in 0..FAST_WORDS {
            let mut used = (*p).used[w].load(Ordering::Relaxed);
            while used != 0 {
                let bit = used.trailing_zeros() as usize;
                slot_write(&v, p, w * 64 + bit, 0);
                used &= used - 1;
            }
        }
    }
}
pub unsafe fn sift_esc_coarse_enter(
    s: *mut CSiftRowLockShmLayout,
    loc: *const RelFileLocator,
    part_id: u64,
) {
    unsafe {
        let v = layout_view(s);
        let st = stripe_of(loc, part_id);
        (*v.esc_coarse_active[st]).fetch_add(1, Ordering::AcqRel);
    }
}
pub unsafe fn sift_esc_coarse_leave(
    s: *mut CSiftRowLockShmLayout,
    loc: *const RelFileLocator,
    part_id: u64,
) {
    unsafe {
        let v = layout_view(s);
        let st = stripe_of(loc, part_id);
        (*v.esc_coarse_active[st]).fetch_sub(1, Ordering::AcqRel);
    }
}
unsafe fn slot_read(i: *const CFastIntent) -> (RelFileLocator, u32, u64, u32) {
    let mut spins = 0u32;
    unsafe {
        let sl = &*i;
        loop {
            let mut seq = sl.seq.load(Ordering::SeqCst);
            while (seq & 1) != 0 {
                sift_shm_host_backoff_no_cfi(&mut spins);
                seq = sl.seq.load(Ordering::SeqCst);
            }
            let loc = load_loc_relaxed(&sl.locator);
            let xid = sl.xid.load(Ordering::Relaxed);
            let part_id = sl.part_id.load(Ordering::Relaxed);
            let mode = sl.mode.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if sl.seq.load(Ordering::Relaxed) == seq {
                return (loc, xid, part_id, mode);
            }
            sift_shm_host_backoff_no_cfi(&mut spins);
        }
    }
}
pub unsafe fn sift_fast_intent_conflict(
    s: *mut CSiftRowLockShmLayout,
    loc: *const RelFileLocator,
    part_id: u64,
    want: CEscModes,
) -> u32 {
    unsafe {
        let v = layout_view(s);
        let st = stripe_of(loc, part_id);
        fence(Ordering::SeqCst);
        let mut any = 0u32;
        for sh in 0..SIFT_FAST_SHARDS {
            any |= (*v.fast_active[sh].add(st)).load(Ordering::Relaxed);
        }
        if any == 0 {
            return 0;
        }
        fence(Ordering::SeqCst);
        let target_loc = *loc;
        let target_lk = lock_key(part_id);
        for w in 0..(v.active_words as usize) {
            let base = (w / SIFT_FAST_SHARDS) * 64 * SIFT_FAST_SHARDS + (w % SIFT_FAST_SHARDS);
            let mut used_procs = (*v.active.add(w)).bits.load(Ordering::Relaxed);
            while used_procs != 0 {
                let pbit = used_procs.trailing_zeros() as usize;
                let procno = base + pbit * SIFT_FAST_SHARDS;
                if procno < v.nprocs as usize {
                    let p = &*v.procs.add(procno);
                    for fw in 0..FAST_WORDS {
                        let mut u = p.used[fw].load(Ordering::Relaxed);
                        while u != 0 {
                            let sbit = u.trailing_zeros() as usize;
                            let (sloc, sxid, spart, smode) = slot_read(&p.slot[fw * 64 + sbit]);
                            if smode != 0
                                && lock_key(spart) == target_lk
                                && loc_eq(sloc, target_loc)
                                && !sift_fi_host_xid_is_current(sxid)
                                && sift_fi_host_intent_conflicts(want, smode - 1)
                                && sift_fi_host_xid_in_progress(sxid)
                            {
                                return sxid;
                            }
                            u &= u - 1;
                        }
                    }
                }
                used_procs &= used_procs - 1;
            }
        }
        0
    }
}
unsafe fn holder_in_the_way(
    v: &CFastLayoutView,
    loc: *const RelFileLocator,
    part_id: u64,
    want: CEscModes,
) -> u32 {
    unsafe {
        let si = (sift_fi_host_stripe_of(loc, part_id) as usize) & (SIFT_ESC_STRIPES - 1);
        let cap = v.esc_buckets as usize;
        let mut hits: Vec<u32> = Vec::new();
        let target_loc = *loc;
        sift_shm_host_lwlock_acq(v.esc_lock[si].cast(), false);
        let n = (*v.esc_n[si] as usize).min(cap);
        for i in 0..n {
            let e = &*v.esc_entries[si].add(i);
            if e.part_id == part_id
                && loc_eq(e.locator, target_loc)
                && sift_fi_host_coarse_conflicts(want, u32::from(e.mode))
            {
                hits.push(e.top_xid);
            }
        }
        sift_shm_host_lwlock_rel(v.esc_lock[si].cast());
        for xid in hits {
            if !sift_fi_host_xid_is_current(xid) && sift_fi_host_xid_in_progress(xid) {
                return xid;
            }
        }
        0
    }
}
pub unsafe fn sift_esc_in_the_way(
    s: *mut CSiftRowLockShmLayout,
    loc: *const RelFileLocator,
    part_id: u64,
    want: CEscModes,
) -> u32 {
    unsafe {
        let v = layout_view(s);
        let mut xid = holder_in_the_way(&v, loc, part_id, want);
        if xid == 0 {
            xid = sift_fast_intent_conflict(s, loc, part_id, want);
        }
        if xid != 0 || part_id == SIFT_ESC_PART_ALL {
            xid
        } else {
            holder_in_the_way(&v, loc, SIFT_ESC_PART_ALL, want)
        }
    }
}
pub unsafe fn sift_esc_dir_reap(s: *mut CSiftRowLockShmLayout, si: u32) {
    let siu = (si as usize) & (SIFT_ESC_STRIPES - 1);
    unsafe {
        let v = layout_view(s);
        let cap = v.esc_buckets as usize;
        let mut xids: Vec<u32> = Vec::new();
        sift_shm_host_lwlock_acq(v.esc_lock[siu].cast(), false);
        let n = (*v.esc_n[siu] as usize).min(cap);
        xids.reserve(n);
        for i in 0..n {
            xids.push((*v.esc_entries[siu].add(i)).top_xid);
        }
        sift_shm_host_lwlock_rel(v.esc_lock[siu].cast());
        let dead: Vec<u32> = xids
            .into_iter()
            .filter(|&x| !sift_fi_host_xid_in_progress(x))
            .collect();
        if dead.is_empty() {
            return;
        }
        sift_shm_host_lwlock_acq(v.esc_lock[siu].cast(), true);
        let count = v.esc_n[siu];
        let entries = v.esc_entries[siu];
        let mut i = 0usize;
        while i < (*count as usize) {
            let xid = (*entries.add(i)).top_xid;
            if dead.contains(&xid) {
                *count -= 1;
                *entries.add(i) = *entries.add(*count as usize);
            } else {
                i += 1;
            }
        }
        sift_shm_host_lwlock_rel(v.esc_lock[siu].cast());
    }
}
pub unsafe fn sift_esc_dir_drop(
    s: *mut CSiftRowLockShmLayout,
    loc: *const RelFileLocator,
    db: u32,
) {
    if s.is_null() {
        return;
    }
    unsafe {
        let v = layout_view(s);
        let target = if loc.is_null() { None } else { Some(*loc) };
        for si in 0..SIFT_ESC_STRIPES {
            sift_shm_host_lwlock_acq(v.esc_lock[si].cast(), true);
            let count = v.esc_n[si];
            let entries = v.esc_entries[si];
            let mut i = 0usize;
            while i < (*count as usize) {
                let e = &*entries.add(i);
                let hit = match target {
                    Some(l) => loc_eq(e.locator, l),
                    None => e.locator.db_oid == db,
                };
                if hit {
                    *count -= 1;
                    *entries.add(i) = *entries.add(*count as usize);
                } else {
                    i += 1;
                }
            }
            sift_shm_host_lwlock_rel(v.esc_lock[si].cast());
        }
    }
}
pub unsafe fn sift_esc_buckets(s: *const CSiftRowLockShmLayout) -> u32 {
    if !s.is_null() {
        return unsafe { sift_fi_host_layout_buckets(s) };
    }
    sift_fi_host_esc_buckets_default()
}
pub unsafe fn sift_esc_dir_cap(s: *const CSiftRowLockShmLayout) -> u32 {
    let cap = unsafe { sift_esc_buckets(s) };
    let test_cap = sift_fi_host_test_esc_buckets();
    if test_cap > 0 {
        cap.min(test_cap as u32)
    } else {
        cap
    }
}
pub fn sift_fast_intent_bytes() -> usize {
    let nprocs = sift_fi_host_nprocs().max(0) as usize;
    let active_words = nprocs.div_ceil(64 * SIFT_FAST_SHARDS) * SIFT_FAST_SHARDS;
    nprocs * size_of::<CFastProc>() + active_words * size_of::<CFastBitmap>()
}
pub unsafe fn sift_esc_entries(s: *mut CSiftRowLockShmLayout, si: u32) -> *mut CPartEscEntry {
    unsafe {
        let base = s
            .byte_add(sift_fi_host_layout_size() + sift_fast_intent_bytes())
            .cast::<CPartEscEntry>();
        let buckets = sift_fi_host_layout_buckets(s) as usize;
        base.add((si as usize) * buckets)
    }
}
pub unsafe fn sift_fast_intent_set(
    s: *mut CSiftRowLockShmLayout,
    loc: *const RelFileLocator,
    part_id: u64,
    slot: i32,
    mode: i32,
    epoch: u32,
    xid: u32,
) -> i32 {
    unsafe { sift_rs_fast_intent_set(s, loc, part_id, slot, mode as u32, epoch, xid) }
}
use crate::abi::consts::SIFT_ESC_PART_ALL;
use crate::pg::externs::{
    sift_shm_host_backoff_no_cfi, sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel,
};
use crate::table::leaf::lock::fi_coarse_conflicts as sift_fi_host_coarse_conflicts;
use crate::table::leaf::lock::fi_esc_buckets_default as sift_fi_host_esc_buckets_default;
use crate::table::leaf::lock::fi_intent_conflicts as sift_fi_host_intent_conflicts;
use crate::table::leaf::lock::fi_layout_buckets as sift_fi_host_layout_buckets;
use crate::table::leaf::lock::fi_layout_size as sift_fi_host_layout_size;
use crate::table::leaf::lock::fi_nprocs as sift_fi_host_nprocs;
use crate::table::leaf::lock::fi_stripe_of as sift_fi_host_stripe_of;
use crate::table::leaf::lock::fi_test_esc_buckets as sift_fi_host_test_esc_buckets;
use crate::table::leaf::lock::fi_view as sift_fi_host_view;
use crate::table::leaf::lock::fi_xid_in_progress as sift_fi_host_xid_in_progress;
use crate::table::leaf::lock::fi_xid_is_current as sift_fi_host_xid_is_current;
