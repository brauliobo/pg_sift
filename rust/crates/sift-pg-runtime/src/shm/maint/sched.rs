//! Live C-ABI cutover for `src/core/maint/sched.c` and `src/core/maint/sched_purge.c` (deleted).

use core::slice;
use core::sync::atomic::{Ordering, fence};

use crate::runtime::maint::sched::{CMaintLive, CMaintSlot, sift_maint_rel_bucket};
use sift_maint::types::MAINT_SLOTS;
use sift_shm::fmix64;

use crate::shm::maint::db::sift_maint_db_mark_rescan;
use crate::shm::maint::db::sift_maint_rel_held;
use crate::shm::maint::jobs::sift_maint_request_score;
use crate::shm::maint::jobs::sift_maint_request_tier;
use crate::shm::maint::jobs::sift_maint_score;
use crate::shm::maint::snapshot::sift_maint_debounce;
use crate::shm::maint::types::CMaintCursor;
use crate::shm::maint::types::CMaintFullView;
use crate::shm::maint::types::CMaintHost;
use crate::shm::maint::types::CMaintRefused;
use crate::shm::maint::types::CMaintReq;
use crate::shm::maint::types::CMaintTally;
use crate::shm::maint::types::SIFT_ENQ_COALESCED;
use crate::shm::maint::types::SIFT_ENQ_EVICTED;
use crate::shm::maint::types::SIFT_ENQ_FULL;
use crate::shm::maint::types::SIFT_ENQ_QUEUED;
use crate::shm::maint::types::SIFT_ENQ_UNAVAILABLE;
use crate::shm::maint::types::SIFT_ENQ_UPGRADED;
use crate::shm::maint::types::SIFT_MAINT_COALESCE_OCCUPANCY;
use crate::shm::maint::types::SIFT_MAINT_COALESCED_SHARDS;
use crate::shm::maint::types::SIFT_MAINT_COMPACT_L2_REL_CAP;
use crate::shm::maint::types::SIFT_MAINT_FREE_WORDS;
use crate::shm::maint::types::SIFT_MAINT_HASH_SIZE;
use crate::shm::maint::types::SIFT_MAINT_L0_WATCHDOG_HITS;
use crate::shm::maint::types::SIFT_MAINT_REFUSED;
use crate::shm::maint::types::SIFT_MK_COMPACT_L2;
use crate::shm::maint::types::SIFT_MK_COMPACT_PART;
use crate::shm::maint::types::SIFT_MK_DERIVED_REFRESH;
use crate::shm::maint::types::SIFT_PHASE_QUEUED;
use crate::shm::maint::types::SIFT_SKIP_UNSETTLED_DV;
use crate::shm::maint::types::SIFT_SLOT_CLAIMED;
use crate::shm::maint::types::SIFT_SLOT_QUEUED;
use crate::shm::maint::types::cursor_coalesce;
use crate::shm::maint::types::fetch_full_view;
use crate::shm::maint::types::is_l0_drain;
use crate::shm::maint::types::load_u32;
use crate::shm::maint::types::part_parallel;
use crate::shm::maint::types::refresh_debounce;
use crate::shm::maint::types::refresh_merge;
use crate::shm::maint::types::refresh_ready;
use crate::shm::maint::types::sift_maint_begin;
use crate::shm::maint::types::sift_maint_end;
use crate::shm::maint::types::sift_maint_evict_victim;
use crate::shm::maint::types::sift_maint_heat_decay_due;
use crate::shm::maint::types::sift_maint_host_my_procno;
use crate::shm::maint::types::sift_maint_host_watch_enqueued;
use crate::shm::maint::types::sift_maint_idx_insert;
use crate::shm::maint::types::sift_maint_idx_remove;
use crate::shm::maint::types::slot_is_building_fast;

#[inline]
pub(crate) fn partition_key(kind: u32, part: u64) -> u64 {
    if part_parallel(kind, part) { part } else { 0 }
}

#[inline]
pub(crate) fn key_hash(r: &CMaintReq) -> u32 {
    let mut x = ((u64::from(r.db) << 32) | u64::from(r.rel)).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (u64::from(r.kind) + 1).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    x ^= fmix64(partition_key(r.kind, r.part_id)) ^ fmix64(u64::from(r.prepared_xid));
    let h = (x >> 32) as u32;
    if h != 0 { h } else { 1 }
}

pub(crate) fn find_slot(v: &CMaintFullView, h: u32, r: &CMaintReq) -> i32 {
    let mask = SIFT_MAINT_HASH_SIZE - 1;
    let mut p = (h as usize) & mask;
    let rk = partition_key(r.kind, r.part_id);
    // SAFETY: caller holds lock or seqlock on `m`; atomic load reads `hash_idx[p]` once.
    unsafe {
        let hash_idx = slice::from_raw_parts(v.hash_idx, SIFT_MAINT_HASH_SIZE);
        let khash = slice::from_raw_parts(v.khash, MAINT_SLOTS);
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        let pxids = slice::from_raw_parts(v.prepared_xid, MAINT_SLOTS);
        loop {
            let i = hash_idx[p].load(Ordering::Relaxed);
            if i < 0 {
                return -1;
            }
            let iu = i as usize;
            if iu < MAINT_SLOTS {
                let s = &slots[iu];
                if khash[iu] == h
                    && s.db == r.db
                    && s.rel == r.rel
                    && u32::from(s.kind) == r.kind
                    && pxids[iu] == r.prepared_xid
                    && partition_key(r.kind, s.part_id) == rk
                {
                    return i;
                }
            }
            p = (p + 1) & mask;
        }
    }
}

fn first_free(v: &CMaintFullView) -> i32 {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let bits = slice::from_raw_parts(v.free_bits, SIFT_MAINT_FREE_WORDS);
        for (w, &word) in bits.iter().enumerate() {
            if word != 0 {
                return (w * 64 + word.trailing_zeros() as usize) as i32;
            }
        }
        -1
    }
}

fn slot_take(v: &CMaintFullView, i: i32, h: u32) {
    let mask = SIFT_MAINT_HASH_SIZE - 1;
    let mut p = (h as usize) & mask;
    let iu = i as usize;
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let hash_idx = slice::from_raw_parts(v.hash_idx, SIFT_MAINT_HASH_SIZE);
        while hash_idx[p].load(Ordering::Relaxed) >= 0 {
            p = (p + 1) & mask;
        }
        hash_idx[p].store(i, Ordering::Relaxed);
        *v.khash.add(iu) = h;
        *v.free_bits.add(iu / 64) &= !(1u64 << (iu % 64));
    }
}

fn hash_remove(v: &CMaintFullView, i: i32) {
    let mask = SIFT_MAINT_HASH_SIZE - 1;
    let iu = i as usize;
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let hash_idx = slice::from_raw_parts(v.hash_idx, SIFT_MAINT_HASH_SIZE);
        let khash = slice::from_raw_parts(v.khash, MAINT_SLOTS);
        let mut hole = (khash[iu] as usize) & mask;
        while hash_idx[hole].load(Ordering::Relaxed) != i {
            hole = (hole + 1) & mask;
        }
        let mut p = (hole + 1) & mask;
        loop {
            let entry = hash_idx[p].load(Ordering::Relaxed);
            if entry < 0 {
                break;
            }
            let home = (khash[entry as usize] as usize) & mask;
            if ((p.wrapping_sub(home)) & mask) >= ((p.wrapping_sub(hole)) & mask) {
                hash_idx[hole].store(entry, Ordering::Relaxed);
                hole = p;
            }
            p = (p + 1) & mask;
        }
        hash_idx[hole].store(-1, Ordering::Relaxed);
    }
}

unsafe fn remove_active(v: &CMaintFullView, s: &CMaintSlot, index: *mut u16, count: &mut u32) {
    // SAFETY: caller holds `m->lock` exclusively and `s.active_pos < *count`.
    unsafe {
        let pos = usize::from(s.active_pos);
        *count -= 1;
        let last = *index.add(*count as usize);
        *index.add(pos) = last;
        (*v.slot.add(usize::from(last))).active_pos = s.active_pos;
    }
}

/// # Safety
/// `m` must be locked exclusively and `s` must point to a queued slot inside `m->slot`.
pub(crate) unsafe extern "C" fn sift_maint_dequeue(
    m: *mut sift_abi::HostMaintTable,
    s: *mut CMaintSlot,
) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        let idx = s.offset_from(v.slot) as usize;
        sift_maint_idx_remove(m, idx as i32);
        let slot = &*s;
        *v.queued_tier.add(usize::from(slot.tier)) -= 1;
        if part_parallel(u32::from(slot.kind), slot.part_id) {
            *v.npart_queued -= 1;
        }
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        let pkeys = slice::from_raw_parts(v.part_key, MAINT_SLOTS);
        if slot_is_building_fast(slots, pkeys, idx) {
            *v.nqueued_building_fast -= 1;
        }
        let nq = v.nqueued;
        remove_active(&v, slot, v.queued, &mut *nq);
    }
}

/// # Safety
/// `m` must be locked exclusively and `s` must point to a claimed slot inside `m->slot`.
pub unsafe fn sift_maint_unclaim(m: *mut sift_abi::HostMaintTable, s: *mut CMaintSlot) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        let slot = &*s;
        let last_idx = (*v.nclaimed - 1) as usize;
        *v.live.add(usize::from(slot.active_pos)) = *v.live.add(last_idx);
        let nc = v.nclaimed;
        remove_active(&v, slot, v.claimed, &mut *nc);
        *v.live.add(*v.nclaimed as usize) = CMaintLive::default();
    }
}

/// # Safety
/// `m` must be locked exclusively and `0 <= i < MAINT_SLOTS`.
pub(crate) unsafe extern "C" fn sift_maint_slot_free(m: *mut sift_abi::HostMaintTable, i: i32) {
    let iu = i as usize;
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        hash_remove(&v, i);
        core::ptr::write_bytes(v.slot.add(iu), 0, 1);
        *v.cursor.add(iu) = CMaintCursor::default();
        *v.unsettled_horizon.add(iu) = 0;
        *v.tally.add(iu) = CMaintTally::default();
        *v.khash.add(iu) = 0;
        *v.free_bits.add(iu / 64) |= 1u64 << (iu % 64);
    }
}

/// # Safety
/// `m` must be locked exclusively and `s` must point to a slot inside `m->slot`.
pub unsafe fn sift_maint_requeue(
    m: *mut sift_abi::HostMaintTable,
    s: *mut CMaintSlot,
    not_before: i64,
) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        let idx = s.offset_from(v.slot) as usize;
        let slot = &mut *s;
        slot.state = SIFT_SLOT_QUEUED;
        slot.pid = 0;
        slot.rerun = 0;
        slot.inherited_failures = 0;
        slot.phase = SIFT_PHASE_QUEUED;
        slot.not_before = slot.not_before.max(not_before);
        if slot.not_before == 0 {
            slot.backoff_hits = 0;
        }
        let nq = *v.nqueued;
        slot.active_pos = nq as u16;
        *v.queued.add(nq as usize) = idx as u16;
        *v.nqueued = nq + 1;
        *v.queued_tier.add(usize::from(slot.tier)) += 1;
        if part_parallel(u32::from(slot.kind), slot.part_id) {
            *v.npart_queued += 1;
        }
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        let pkeys = slice::from_raw_parts(v.part_key, MAINT_SLOTS);
        if slot_is_building_fast(slots, pkeys, idx) {
            *v.nqueued_building_fast += 1;
        }
        sift_maint_idx_insert(m, idx as i32);
    }
}

unsafe fn refuse_req(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    r: &CMaintReq,
    tier: u32,
    score: u32,
    now: i64,
    req_seq: u64,
) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        sift_maint_db_mark_rescan(m, r.db);
        let nref = *v.nrefused as usize;
        let refused = slice::from_raw_parts_mut(v.refused, SIFT_MAINT_REFUSED);
        let rk = partition_key(r.kind, r.part_id);
        for f in &mut refused[..nref] {
            if f.db == r.db
                && f.rel == r.rel
                && u32::from(f.kind) == r.kind
                && f.prepared_xid == r.prepared_xid
                && partition_key(r.kind, f.part_id) == rk
            {
                f.req_seq = f.req_seq.max(req_seq);
                return;
            }
        }
        if nref == SIFT_MAINT_REFUSED {
            let mut victim = 0usize;
            for k in 1..nref {
                if refused[k].score < refused[victim].score
                    || (refused[k].score == refused[victim].score
                        && refused[k].refused_at < refused[victim].refused_at)
                {
                    victim = k;
                }
            }
            if score < refused[victim].score {
                return;
            }
            refused.copy_within((victim + 1)..SIFT_MAINT_REFUSED, victim);
        } else {
            *v.nrefused = (nref + 1) as u32;
        }
        let dst = (*v.nrefused - 1) as usize;
        refused[dst] = CMaintRefused {
            db: r.db,
            rel: r.rel,
            kind: r.kind as u8,
            tier: tier as u8,
            pad: 0,
            score,
            part_id: r.part_id,
            refused_at: now,
            req_seq,
            prepared_xid: r.prepared_xid,
            _pad0: 0,
            part_key: r.part_key,
        };
    }
}

/// # Safety
/// `m` must be locked exclusively.
pub(crate) unsafe extern "C" fn sift_maint_requeue_refused(m: *mut sift_abi::HostMaintTable) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        while *v.nrefused > 0 && first_free(&v) >= 0 {
            *v.nrefused -= 1;
            let f = *v.refused.add(*v.nrefused as usize);
            let r = CMaintReq {
                db: f.db,
                rel: f.rel,
                kind: u32::from(f.kind),
                tier: i32::from(f.tier),
                part_id: f.part_id,
                prepared_xid: f.prepared_xid,
                part_key: f.part_key,
                ..CMaintReq::default()
            };
            let _ = enqueue_locked(
                m,
                &v,
                &r,
                u32::from(f.tier),
                f.score,
                f.refused_at,
                f.req_seq,
            );
        }
    }
}

fn horizon_blocks(v: &CMaintFullView, i: usize, horizon: u64) -> bool {
    // SAFETY: caller holds lock or seqlock on `m`.
    unsafe {
        let s = &*v.slot.add(i);
        let mark = *v.unsettled_horizon.add(i);
        s.backed_off
            && (u32::from(s.last_skip) == SIFT_SKIP_UNSETTLED_DV || mark != 0)
            && (horizon == 0 || mark == 0 || horizon <= mark)
    }
}

unsafe fn slot_update_sched(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    i: i32,
    score: u32,
    tier: u32,
    enqueued_at: i64,
    not_before: i64,
) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let s = &mut *v.slot.add(i as usize);
        let upgrade = score > s.score;
        let reidx = s.state == SIFT_SLOT_QUEUED
            && (upgrade || enqueued_at != s.enqueued_at || not_before != s.not_before);
        if reidx {
            sift_maint_idx_remove(m, i);
        }
        if upgrade {
            s.score = score;
            if s.state == SIFT_SLOT_QUEUED {
                *v.queued_tier.add(usize::from(s.tier)) -= 1;
                *v.queued_tier.add(tier as usize) += 1;
            }
            s.tier = tier as u8;
            (*v.stats).upgraded += 1;
        }
        s.enqueued_at = enqueued_at;
        s.not_before = not_before;
        if reidx {
            sift_maint_idx_insert(m, i);
        }
    }
}

unsafe fn collapse_slot_to_whole(m: *mut sift_abi::HostMaintTable, v: &CMaintFullView, i: i32) {
    let iu = i as usize;
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let s = *v.slot.add(iu);
        let r0 = CMaintReq {
            db: s.db,
            rel: s.rel,
            kind: u32::from(s.kind),
            prepared_xid: *v.prepared_xid.add(iu),
            ..CMaintReq::default()
        };
        let h0 = key_hash(&r0);
        let j = find_slot(v, h0, &r0);
        if j >= 0 {
            let ju = j as usize;
            let d_queued = (*v.slot.add(ju)).state == SIFT_SLOT_QUEUED;
            let d_enq = (*v.slot.add(ju)).enqueued_at;
            let d_nb = (*v.slot.add(ju)).not_before;
            slot_update_sched(
                m,
                v,
                j,
                s.score,
                u32::from(s.tier),
                d_enq.min(s.enqueued_at),
                d_nb.max(s.not_before),
            );
            *v.first_due.add(ju) = (*v.first_due.add(ju)).min(*v.first_due.add(iu));
            *v.slot_seq.add(ju) = (*v.slot_seq.add(ju)).max(*v.slot_seq.add(iu));
            let d = &mut *v.slot.add(ju);
            d.failures = d.failures.max(s.failures);
            d.rerun |= u8::from(!d_queued);
            if !d_queued {
                d.inherited_failures = d.inherited_failures.max(s.failures);
            }
            cursor_coalesce(d, &mut *v.cursor.add(ju));
            sift_maint_dequeue(m, v.slot.add(iu));
            sift_maint_slot_free(m, i);
            (*v.stats).coalesced += 1;
        } else {
            hash_remove(v, i);
            (*v.slot.add(iu)).part_id = 0;
            slot_take(v, i, h0);
            *v.npart_queued -= 1;
        }
    }
}

unsafe fn collapse_parallel(m: *mut sift_abi::HostMaintTable, v: &CMaintFullView) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let mut at = (*v.nqueued as i32) - 1;
        while at >= 0 && *v.npart_queued > 0 {
            let i = i32::from(*v.queued.add(at as usize));
            let s = &*v.slot.add(i as usize);
            if part_parallel(u32::from(s.kind), s.part_id)
                && (*v.cursor.add(i as usize)).compact == 0
            {
                collapse_slot_to_whole(m, v, i);
            }
            at -= 1;
        }
    }
}

unsafe fn collapse_compact_l2_rel(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    db: u32,
    rel: u32,
    xid: u32,
) {
    let rb = sift_maint_rel_bucket(db, rel) as usize;
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let lim = *v.nqueued;
        for _ in 0..lim {
            let mut victim: i32 = -1;
            let mut slot = *v.rel_head.add(rb);
            while slot >= 0 {
                let su = slot as usize;
                let s = &*v.slot.add(su);
                if s.db == db
                    && s.rel == rel
                    && u32::from(s.kind) == SIFT_MK_COMPACT_L2
                    && s.state == SIFT_SLOT_QUEUED
                    && s.part_id != 0
                    && (*v.cursor.add(su)).compact == 0
                    && *v.prepared_xid.add(su) == xid
                {
                    victim = slot;
                    break;
                }
                slot = s.rel_next;
            }
            if victim < 0 {
                break;
            }
            collapse_slot_to_whole(m, v, victim);
        }
    }
}

unsafe fn enqueue_locked(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    r: &CMaintReq,
    tier: u32,
    mut score: u32,
    now: i64,
    req_seq: u64,
) -> u32 {
    let mut eff = *r;
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        if eff.kind == SIFT_MK_COMPACT_PART {
            let mut slot = *v
                .rel_head
                .add(sift_maint_rel_bucket(eff.db, eff.rel) as usize);
            while slot >= 0 {
                let su = slot as usize;
                let next = (*v.slot.add(su)).rel_next;
                let s = &*v.slot.add(su);
                if s.db == eff.db
                    && s.rel == eff.rel
                    && u32::from(s.kind) == SIFT_MK_COMPACT_L2
                    && s.state == SIFT_SLOT_QUEUED
                    && (*v.cursor.add(su)).compact == 0
                    && (s.part_id == eff.part_id || s.part_id == 0 || eff.part_id == 0)
                {
                    sift_maint_dequeue(m, v.slot.add(su));
                    sift_maint_slot_free(m, slot);
                }
                slot = next;
            }
        }
        if *v.nqueued + *v.nclaimed >= SIFT_MAINT_COALESCE_OCCUPANCY {
            if *v.npart_queued > 0 {
                collapse_parallel(m, v);
            }
            if part_parallel(eff.kind, eff.part_id) {
                eff.part_id = 0;
            }
        }
        let mut h = key_hash(&eff);
        let mut i = find_slot(v, h, &eff);
        if i < 0 && part_parallel(eff.kind, eff.part_id) {
            let r0 = CMaintReq {
                db: eff.db,
                rel: eff.rel,
                kind: eff.kind,
                prepared_xid: eff.prepared_xid,
                ..CMaintReq::default()
            };
            i = find_slot(v, key_hash(&r0), &r0);
            if i >= 0 {
                eff.part_id = 0;
            }
        }
        if i < 0 && eff.kind == SIFT_MK_COMPACT_L2 && eff.part_id != 0 {
            let mut n = 0u32;
            let mut slot = *v
                .rel_head
                .add(sift_maint_rel_bucket(eff.db, eff.rel) as usize);
            while slot >= 0 {
                let su = slot as usize;
                let s = &*v.slot.add(su);
                if s.db == eff.db
                    && s.rel == eff.rel
                    && u32::from(s.kind) == SIFT_MK_COMPACT_L2
                    && s.state == SIFT_SLOT_QUEUED
                    && s.part_id != 0
                    && *v.prepared_xid.add(su) == eff.prepared_xid
                {
                    n += 1;
                }
                slot = s.rel_next;
            }
            if n >= SIFT_MAINT_COMPACT_L2_REL_CAP {
                collapse_compact_l2_rel(m, v, eff.db, eff.rel, eff.prepared_xid);
                eff.part_id = 0;
                h = key_hash(&eff);
                i = find_slot(v, h, &eff);
            }
        }
        if i >= 0 {
            let iu = i as usize;
            let mut delay_tightened = false;
            if eff.kind == SIFT_MK_DERIVED_REFRESH {
                let cur_ref = (*v.part_key.add(iu)).refresh();
                let prev_delay_ms = cur_ref.delay_ms as u32;
                let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
                let pkeys = slice::from_raw_parts(v.part_key, MAINT_SLOTS);
                let was_fast =
                    slots[iu].state == SIFT_SLOT_QUEUED && slot_is_building_fast(slots, pkeys, iu);
                let merged = refresh_merge(cur_ref, eff.part_key.refresh());
                delay_tightened = (merged.delay_ms as u32) < prev_delay_ms;
                eff.part_key.set_refresh(merged);
                *v.part_key.add(iu) = eff.part_key;
                let pkeys2 = slice::from_raw_parts(v.part_key, MAINT_SLOTS);
                if slots[iu].state == SIFT_SLOT_QUEUED
                    && !was_fast
                    && slot_is_building_fast(slots, pkeys2, iu)
                {
                    *v.nqueued_building_fast += 1;
                }
                eff.wake_backoff |= refresh_ready(merged);
                score = if (*v.slot.add(iu)).quanta == 0 {
                    sift_maint_request_score(m, &eff, tier)
                } else {
                    sift_maint_score(tier, 0)
                };
            }
            *v.slot_seq.add(iu) = (*v.slot_seq.add(iu)).max(req_seq);
            (*v.stats).coalesced += 1;
            (*v.tally.add(iu)).coalesced += 1;
            let s = &mut *v.slot.add(iu);
            let tier_up = score > s.score && tier < u32::from(s.tier);
            let unsettled_wait =
                horizon_blocks(v, iu, eff.horizon) && score <= s.score && s.part_id == eff.part_id;
            let mut res = if tier_up {
                SIFT_ENQ_UPGRADED
            } else {
                SIFT_ENQ_COALESCED
            };
            if s.part_id != eff.part_id {
                s.part_id = 0;
            }
            let mut not_before = s.not_before;
            if s.state == SIFT_SLOT_QUEUED && not_before > now && s.failures == 0 {
                if (tier_up || eff.wake_backoff)
                    && !(u32::from(s.kind) == SIFT_MK_DERIVED_REFRESH && s.backed_off)
                    && !unsettled_wait
                {
                    not_before = 0;
                    s.backoff_hits = 0;
                    res = SIFT_ENQ_UPGRADED;
                } else if u32::from(s.kind) == SIFT_MK_DERIVED_REFRESH
                    && !s.backed_off
                    && delay_tightened
                {
                    let deb = refresh_debounce(eff.part_key.refresh(), now);
                    if deb < not_before {
                        not_before = deb;
                        res = SIFT_ENQ_UPGRADED;
                    }
                } else if is_l0_drain(u32::from(s.kind)) {
                    s.backoff_hits = s.backoff_hits.saturating_add(1);
                    if s.backoff_hits >= SIFT_MAINT_L0_WATCHDOG_HITS {
                        not_before = 0;
                        s.backoff_hits = 0;
                        res = SIFT_ENQ_UPGRADED;
                    }
                }
            } else if s.state == SIFT_SLOT_QUEUED && not_before <= now {
                not_before = 0;
                s.backoff_hits = 0;
            }
            if eff.not_before > not_before
                && !tier_up
                && !eff.wake_backoff
                && (s.state == SIFT_SLOT_CLAIMED || s.state == SIFT_SLOT_QUEUED)
            {
                not_before = eff.not_before;
            }
            let enq_at = s.enqueued_at;
            slot_update_sched(m, v, i, score, tier, enq_at, not_before);
            let s2 = &mut *v.slot.add(iu);
            s2.rerun = u8::from(s2.state == SIFT_SLOT_CLAIMED);
            cursor_coalesce(s2, &mut *v.cursor.add(iu));
            return res;
        }
        let mut res = SIFT_ENQ_QUEUED;
        if *v.nqueued + *v.nclaimed == MAINT_SLOTS as u32 {
            i = sift_maint_evict_victim(m, score);
            if i < 0 {
                (*v.stats).overflowed += 1;
                refuse_req(m, v, &eff, tier, score, now, req_seq);
                return SIFT_ENQ_FULL;
            }
            let iu = i as usize;
            sift_maint_db_mark_rescan(m, (*v.slot.add(iu)).db);
            sift_maint_dequeue(m, v.slot.add(iu));
            sift_maint_slot_free(m, i);
            (*v.stats).evicted += 1;
            res = SIFT_ENQ_EVICTED;
        } else {
            i = first_free(v);
        }
        let iu = i as usize;
        slot_take(v, i, h);
        *v.slot_seq.add(iu) = req_seq;
        *v.prepared_xid.add(iu) = eff.prepared_xid;
        *v.part_key.add(iu) = eff.part_key;
        let s = &mut *v.slot.add(iu);
        s.db = eff.db;
        s.rel = eff.rel;
        s.kind = eff.kind as u8;
        s.tier = tier as u8;
        s.score = score;
        s.part_id = eff.part_id;
        s.enqueued_at = now;
        *v.first_due.add(iu) = now;
        let nb = if eff.wake_backoff {
            0
        } else {
            eff.not_before.max(sift_maint_debounce(m, s, now))
        };
        sift_maint_requeue(m, s, nb);
        (*v.stats).enqueued += 1;
        sift_maint_host_watch_enqueued(m, v.slot.add(iu));
        res
    }
}

unsafe fn covered(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    r: &CMaintReq,
    score: u32,
    now: i64,
) -> bool {
    // SAFETY: seqlock read under even `seq` with acquire fences.
    unsafe {
        let seq = load_u32(v.seq);
        if (seq & 1) != 0 {
            return false;
        }
        fence(Ordering::Acquire);
        if sift_maint_rel_held(m, r.db, r.rel) {
            return false;
        }
        let mut i = find_slot(v, key_hash(r), r);
        if i < 0 && part_parallel(r.kind, r.part_id) {
            let r0 = CMaintReq {
                db: r.db,
                rel: r.rel,
                kind: r.kind,
                prepared_xid: r.prepared_xid,
                ..CMaintReq::default()
            };
            i = find_slot(v, key_hash(&r0), &r0);
        }
        let hit = if i >= 0 {
            let iu = i as usize;
            let s = &*v.slot.add(iu);
            let unsettled_wait = horizon_blocks(v, iu, r.horizon);
            !(*v.cursor.add(iu)).active
                && (s.state == SIFT_SLOT_QUEUED || (s.state == SIFT_SLOT_CLAIMED && s.rerun != 0))
                && s.score >= score
                && (s.part_id == 0 || s.part_id == r.part_id)
                && r.not_before <= s.not_before
                && (((!r.wake_backoff || unsettled_wait) && !is_l0_drain(r.kind))
                    || s.not_before <= now)
        } else {
            false
        };
        fence(Ordering::Acquire);
        if !hit || load_u32(v.seq) != seq {
            return false;
        }
        let shard = (sift_maint_host_my_procno() as usize) % SIFT_MAINT_COALESCED_SHARDS;
        (*v.coalesced_shards[shard]).fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// # Safety
/// `m`, `host`, and `req` must be valid (or `m` null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_enqueue(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    req: *const CMaintReq,
) -> u32 {
    if m.is_null() {
        return SIFT_ENQ_UNAVAILABLE;
    }
    // SAFETY: `m`, `host`, `req` are valid non-null pointers.
    unsafe {
        let r = &*req;
        let tier = sift_maint_request_tier(req);
        let now = (*host).now.map_or(0, |f| f());
        sift_maint_heat_decay_due(m, now);
        let score = sift_maint_request_score(m, req, tier);
        let v = fetch_full_view(m);
        if r.kind != SIFT_MK_DERIVED_REFRESH && covered(m, &v, r, score, now) {
            return SIFT_ENQ_COALESCED;
        }
        sift_maint_begin(m);
        *v.req_seq += 1;
        let seq = *v.req_seq;
        let res = enqueue_locked(m, &v, r, tier, score, now, seq);
        sift_maint_end(m);
        res
    }
}
