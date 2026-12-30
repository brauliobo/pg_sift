use crate::abi::consts::{SIFT_ESC_STRIPES, SIFT_FAST_SHARDS, SIFT_LOCK_PART_ESC_SLOTS};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering, fence};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_table::leaf::lock::CSiftRowLockShmLayout;
pub use sift_pg_table::types::{
    CEscModes, CFastBitmap, CFastIntent, CFastLayoutView, CFastProc, CPartEscEntry,
};
pub(crate) use sift_pg_table::types::{FAST_PER_PROC, FAST_WORDS};
use sift_shm::RelFileLocator;
#[inline]
const fn lock_key(part_id: u64) -> u64 {
    sift_shm::slot_math::fast_intent_lock_key(part_id, SIFT_ESC_PART_ALL, SIFT_LOCK_PART_ESC_SLOTS)
}
#[inline]
unsafe fn load_loc_relaxed(p: *const RelFileLocator) -> RelFileLocator {
    let a_ptr: *const AtomicU32 = p.cast();
    let a = unsafe { opt_slice(a_ptr, 3) };
    RelFileLocator {
        spc_oid: a[0].load(Ordering::Relaxed),
        db_oid: a[1].load(Ordering::Relaxed),
        rel_number: a[2].load(Ordering::Relaxed),
    }
}
#[inline]
unsafe fn store_loc_relaxed(p: *mut RelFileLocator, loc: RelFileLocator) {
    let a_ptr: *const AtomicU32 = p.cast();
    let a = unsafe { opt_slice(a_ptr, 3) };
    a[0].store(loc.spc_oid, Ordering::Relaxed);
    a[1].store(loc.db_oid, Ordering::Relaxed);
    a[2].store(loc.rel_number, Ordering::Relaxed);
}
unsafe fn layout_view(s: *mut CSiftRowLockShmLayout) -> CFastLayoutView {
    let mut v = <CFastLayoutView as sift_pg_base::zero::FromZeros>::new_zeroed();
    unsafe {
        sift_fi_host_view(s, &mut v);
    }
    v
}
#[inline]
unsafe fn stripe_of(loc: *const RelFileLocator, part_id: u64) -> usize {
    (unsafe { sift_fi_host_stripe_of(loc, lock_key(part_id)) } as usize) & (SIFT_ESC_STRIPES - 1)
}
#[inline]
fn proc_active(p: &CFastProc) -> bool {
    p.used.iter().any(|u| u.load(Ordering::Relaxed) != 0)
}
unsafe fn slot_write(v: &CFastLayoutView, p: &CFastProc, j: usize, mode: u32) {
    unsafe {
        let i = &p.slot[j];
        let used = &p.used[j / 64];
        let pn = v.my_procno as usize;
        let shard = pn % SIFT_FAST_SHARDS;
        let batch = pn / (64 * SIFT_FAST_SHARDS);
        let active =
            &opt_slice(v.active, v.active_words as usize)[batch * SIFT_FAST_SHARDS + shard].bits;
        let bit = 1u64 << (j % 64);
        let proc_bit = 1u64 << ((pn / SIFT_FAST_SHARDS) % 64);
        let before = i.mode.load(Ordering::Relaxed);
        let loc = load_loc_relaxed(&i.locator);
        let pid = i.part_id.load(Ordering::Relaxed);
        let st = stripe_of(&loc, pid);
        let fast_stripe = &opt_slice(v.fast_active[shard], SIFT_ESC_STRIPES)[st];
        if before == 0 && mode != 0 {
            if !proc_active(p) {
                active.fetch_or(proc_bit, Ordering::AcqRel);
            }
            fast_stripe.fetch_add(1, Ordering::AcqRel);
            used.store(used.load(Ordering::Relaxed) | bit, Ordering::Relaxed);
        }
        i.mode.store(mode, Ordering::SeqCst);
        if before != 0 && mode == 0 {
            used.store(used.load(Ordering::Relaxed) & !bit, Ordering::Relaxed);
            fast_stripe.fetch_sub(1, Ordering::AcqRel);
            if !proc_active(p) {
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
            for atom in opt_slice(v.fast_active[sh], SIFT_ESC_STRIPES) {
                atom.store(0, Ordering::Relaxed);
            }
        }
        for bm in opt_slice(v.active, v.active_words as usize) {
            bm.bits.store(0, Ordering::Relaxed);
        }
        for p in opt_slice(v.procs, v.nprocs as usize) {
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
        let Some(p) = mine_proc(&v).as_mut() else {
            return -1;
        };
        if slot < 0 {
            slot = free_slot(p);
            if slot < 0 {
                return -1;
            }
        }
        let su = slot as usize;
        let before = {
            let i = &mut p.slot[su];
            let before = i.mode.load(Ordering::Relaxed);
            if before == 0 {
                i.seq.fetch_add(1, Ordering::AcqRel);
                store_loc_relaxed(&mut i.locator, *loc);
                i.part_id.store(part_id, Ordering::Relaxed);
                i.xid.store(top_xid, Ordering::Relaxed);
                i.seq.fetch_add(1, Ordering::AcqRel);
            }
            before
        };
        slot_write(&v, p, su, mode + 1);
        let st = stripe_of(loc, part_id);
        if (&*v.esc_coarse_active[st]).load(Ordering::Relaxed) == 0 {
            fence(Ordering::Acquire);
            if (&*v.prepared_epoch).load(Ordering::Relaxed) == epoch {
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
        if let Some(p) = mine_proc(&v).as_ref()
            && slot >= 0
            && (slot as usize) < FAST_PER_PROC
        {
            let m = if mode < 0 { 0 } else { (mode as u32) + 1 };
            slot_write(&v, p, slot as usize, m);
        }
    }
}
pub unsafe fn sift_fast_intent_release_all(s: *mut CSiftRowLockShmLayout) {
    unsafe {
        let v = layout_view(s);
        let Some(p) = mine_proc(&v).as_ref() else {
            return;
        };
        for w in 0..FAST_WORDS {
            let mut used = p.used[w].load(Ordering::Relaxed);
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
            any |= opt_slice(v.fast_active[sh], SIFT_ESC_STRIPES)[st].load(Ordering::Relaxed);
        }
        if any == 0 {
            return 0;
        }
        fence(Ordering::SeqCst);
        let target_loc = *loc;
        let target_lk = lock_key(part_id);
        let active_s = opt_slice(v.active, v.active_words as usize);
        let procs_s = opt_slice(v.procs, v.nprocs as usize);
        for (w, bm) in active_s.iter().enumerate() {
            let base = (w / SIFT_FAST_SHARDS) * 64 * SIFT_FAST_SHARDS + (w % SIFT_FAST_SHARDS);
            let mut used_procs = bm.bits.load(Ordering::Relaxed);
            while used_procs != 0 {
                let pbit = used_procs.trailing_zeros() as usize;
                let procno = base + pbit * SIFT_FAST_SHARDS;
                if let Some(p) = procs_s.get(procno) {
                    for fw in 0..FAST_WORDS {
                        let mut u = p.used[fw].load(Ordering::Relaxed);
                        while u != 0 {
                            let sbit = u.trailing_zeros() as usize;
                            let (sloc, sxid, spart, smode) = slot_read(&p.slot[fw * 64 + sbit]);
                            if smode != 0
                                && lock_key(spart) == target_lk
                                && sloc == target_loc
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
        for e in opt_slice(v.esc_entries[si], n) {
            if e.part_id == part_id
                && e.locator == target_loc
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
        for e in opt_slice(v.esc_entries[siu], n) {
            xids.push(e.top_xid);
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
        let count = &mut *v.esc_n[siu];
        let entries = opt_slice_mut(v.esc_entries[siu], cap);
        for i in (0..(*count as usize).min(cap)).rev() {
            if dead.contains(&entries[i].top_xid) {
                *count -= 1;
                entries[i] = entries[*count as usize];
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
        let cap = v.esc_buckets as usize;
        let target = if loc.is_null() { None } else { Some(*loc) };
        for si in 0..SIFT_ESC_STRIPES {
            sift_shm_host_lwlock_acq(v.esc_lock[si].cast(), true);
            let count = &mut *v.esc_n[si];
            let entries = opt_slice_mut(v.esc_entries[si], cap);
            for i in (0..(*count as usize).min(cap)).rev() {
                let e = &entries[i];
                let hit = match target {
                    Some(l) => e.locator == l,
                    None => e.locator.db_oid == db,
                };
                if hit {
                    *count -= 1;
                    entries[i] = entries[*count as usize];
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
use crate::table::leaf::lock::{
    fi_coarse_conflicts as sift_fi_host_coarse_conflicts,
    fi_esc_buckets_default as sift_fi_host_esc_buckets_default,
    fi_intent_conflicts as sift_fi_host_intent_conflicts,
    fi_layout_buckets as sift_fi_host_layout_buckets, fi_layout_size as sift_fi_host_layout_size,
    fi_nprocs as sift_fi_host_nprocs, fi_stripe_of as sift_fi_host_stripe_of,
    fi_test_esc_buckets as sift_fi_host_test_esc_buckets, fi_view as sift_fi_host_view,
    fi_xid_in_progress as sift_fi_host_xid_in_progress,
    fi_xid_is_current as sift_fi_host_xid_is_current,
};
