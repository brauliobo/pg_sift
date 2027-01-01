pub(super) use crate::common::SIFT_ROWLOCK_PARTITIONS;
use crate::common::{CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk};
pub use crate::host::sift_xact_touch;
use crate::leaf::lock::{CSiftRowLockTable, RowLockStripe, rowlock_has_spare, stripe_of};
pub use crate::lock::esc::{
    sift_esc_drop_db, sift_esc_drop_rel, sift_esc_note_tier1_acquire, sift_esc_note_tier1_release,
    sift_esc_rel_is_escalated, sift_esc_subxact_event,
};
pub use crate::lock::esc_ops::{sift_esc_prepared, sift_esc_xact_end};
pub use crate::lock::mxid::sift_mx_has;
pub use crate::lock::spec::sift_rowlock_range_bounds;
pub use crate::lock::spill::sift_rowlock_spill_has_runs;
pub use crate::lock::touched::{
    sift_touched_at, sift_touched_count, sift_touched_forget, sift_touched_promote, sift_touched_remove,
    sift_touched_reset, sift_touched_staged_count, sift_touched_sub_close, sift_touched_sub_first, sift_touched_sub_of,
    sift_touched_trim,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::xid::xid_precedes;
pub use sift_pg_base::pg::externs::{GetCurrentSubTransactionId, TransactionIdIsCurrentTransactionId};
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{
    Rehash, RowLockEntry, RowLockKey, SIFT_ROWLOCK_BUCKETS, SIFT_ROWLOCK_COL_DELTA, SIFT_ROWLOCK_COMMITTED_UPD,
    SIFT_ROWLOCK_DELETED, SIFT_ROWLOCK_LAST_LOCKER, SIFT_ROWLOCK_PREPARE_HELD, SIFT_ROWLOCK_PROTECT_ON_ESC,
    SIFT_ROWLOCK_UPDATE_CHAIN, Slot, spec_end,
};
const SIFT_ROWLOCK_ENDING_FLAGS: u16 = SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_DELETED | SIFT_ROWLOCK_COL_DELTA;
use crate::common::SIFT_PD_TID_MASK;
pub use sift_table_f2::row::SIFT_MOVED_PARTITIONS_TID;
pub const SIFT_ROWLOCK_STAGED_CAP: u32 = 4096;
pub const SETTLE_WINDOW: usize = 4096;
pub(super) use sift_pg_base::abi::consts::XACT_EVENT_PRE_PREPARE;
#[repr(C)]
#[derive(Debug)]
pub struct Outside {
    pub horizon: u64,
    pub seen: CSiftMxMembers,
    pub wants_mx: u32,
    pub swept: u32,
    pub wants_horizon: bool,
    pub wants_chunk: bool,
    pub wants_answers: bool,
    pub no_memory: bool,
}
impl Outside {
    pub fn new() -> Self {
        Self {
            horizon: 0,
            seen: CSiftMxMembers { mx: 0, members: ptr::null_mut(), running: ptr::null_mut(), n: 0 },
            wants_mx: 0,
            swept: 0,
            wants_horizon: false,
            wants_chunk: false,
            wants_answers: false,
            no_memory: false,
        }
    }
    #[inline]
    pub fn needs(&self) -> bool {
        self.wants_horizon || self.wants_chunk || self.wants_answers || self.wants_mx != 0
    }
}
pub use crate::leaf::lock::ask_answer_try as sift_r3_t1_ask_answer_try;
pub use crate::leaf::lock::hold_do_try as sift_r3_t1_hold_do_try;
pub use crate::leaf::lock::mx_free as sift_mx_free;
pub use crate::leaf::lock::mx_read_try as sift_r3_t1_mx_read_try;
pub use crate::leaf::lock::t1_cur_fxid as sift_r3_t1_cur_fxid;
pub use crate::leaf::lock::t1_oldest_needed as sift_r3_t1_oldest_needed;
pub use crate::leaf::lock::t1_point_prepare_rows as sift_r3_t1_point_prepare_rows;
pub use crate::leaf::lock::t1_rel_loc as sift_r3_t1_rel_loc;
pub use crate::leaf::lock::t1_spec_range_key as sift_r3_t1_spec_range_key;
pub use crate::leaf::lock::t1_spin_backoff as sift_r3_t1_spin_backoff;
pub use crate::leaf::lock::t1_top_fxid_at as sift_r3_t1_top_fxid_at;
pub use crate::leaf::lock::t1_xact_xmin as sift_r3_t1_xact_xmin;
pub use crate::lock::api::{
    sift_ask_running, sift_hold_add, sift_hold_ask, sift_hold_conflict, sift_hold_drop_ended, sift_hold_held_mode,
    sift_hold_overflow_live, sift_lock_2pc_mark_prepared, sift_lock_2pc_prepare_row, sift_mx_held_mode, sift_mx_live,
    sift_rowlock_spill_consume_batches, sift_rowlock_spill_merge_batches, sift_rowlock_spill_reset, sift_touched_add,
    sift_touched_add_by,
};
#[inline]
pub fn sift_hold_mode(e: &RowLockEntry, idx: c_int) -> c_int {
    (((e.holder_modes) >> (2 * (idx as u32))) & 3) as i32
}
#[inline]
pub fn sift_hold_set_mode(e: &mut RowLockEntry, idx: c_int, m: c_int) {
    let shift = 2 * (idx as u32);

    e.holder_modes = (e.holder_modes & !(3u32 << shift)) | ((m as u32) << shift);
}
#[inline]
pub fn sift_hold_drop(entry: &mut RowLockEntry, idx: c_int) {
    entry.nholders -= 1;
    let last = usize::from(entry.nholders);
    entry.holders[idx as usize] = entry.holders[last];
    let m = sift_hold_mode(entry, last as i32);
    sift_hold_set_mode(entry, idx, m);
}
#[inline]
pub fn sift_hold_asks(o: &CSiftHoldOutside) -> bool {
    o.read != 0 || o.grow || o.answer
}
#[inline]
pub fn key_of(loc: RelFileLocator, tid: u64) -> RowLockKey {
    RowLockKey { locator: loc, pad: 0, tid: tid & SIFT_PD_TID_MASK }
}
#[inline]
pub const fn updater_of(e: &RowLockEntry) -> u32 {
    if (e.flags & SIFT_ROWLOCK_ENDING_FLAGS) != 0 { e.updater_fxid as u32 } else { 0 }
}
#[inline]
pub const fn unheld(e: &RowLockEntry) -> bool {
    e.nholders == 0 && e.overflow_mxid == 0
}
#[inline]
pub const fn is_idle(e: &RowLockEntry) -> bool {
    (e.flags & !SIFT_ROWLOCK_LAST_LOCKER) == 0 && unheld(e)
}
#[inline]
fn clear_updater(e: &mut RowLockEntry) {
    e.flags &= !(SIFT_ROWLOCK_ENDING_FLAGS | SIFT_ROWLOCK_COMMITTED_UPD);
    e.updated_tid = 0;
    e.updater_fxid = 0;
    e.updater_cid = 0;
}
#[inline]
pub fn resolve_updater(e: &mut RowLockEntry, committed: bool) {
    if committed && (e.flags & (SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_COL_DELTA)) != 0 {
        e.flags |= SIFT_ROWLOCK_COMMITTED_UPD;
    } else {
        clear_updater(e);
    }
}
pub unsafe fn reap_prepared(e: &mut RowLockEntry, seen: &CSiftMxMembers, mut a: Option<&mut CSiftXidAsk>) {
    let updater = updater_of(e);
    unsafe {
        if (e.flags & SIFT_ROWLOCK_PREPARE_HELD) == 0
            || (updater != 0 && a.as_deref_mut().is_none_or(|ask| sift_ask_running(ask, updater)))
        {
            return;
        }
        sift_hold_drop_ended(e, a.as_deref_mut());
        if e.nholders > 0 || sift_hold_overflow_live(e, seen) {
            return;
        }
        e.overflow_mxid = 0;
        if updater != 0 && (e.flags & SIFT_ROWLOCK_COMMITTED_UPD) == 0 {
            resolve_updater(e, a.is_some_and(|ask| ask.answers.committed(updater)));
        }
        e.flags &= !SIFT_ROWLOCK_PREPARE_HELD;
    }
}
/// The table entry that nothing needs and that was used least recently.
fn table_idle_slot(stripe: &RowLockStripe<'_>) -> Option<Slot> {
    let mut found: Option<(usize, u32)> = None;
    for (i, entry) in stripe.view().table().iter().enumerate().filter(|(_, entry)| is_idle(entry)) {
        let user = entry.updater_fxid as u32;
        if found.is_none_or(|(_, oldest)| user == 0 || (oldest != 0 && xid_precedes(user, oldest))) {
            found = Some((i, user));
        }
    }
    found.map(|(i, _)| Slot::Table(i))
}
unsafe extern "C" {
    pub safe fn sift_pg_mxid_precedes(a: u32, b: u32) -> bool;
}
pub(super) fn reclaimable(entry: &mut RowLockEntry, o: &mut Outside, ask: Option<&mut CSiftXidAsk>) -> bool {
    if (entry.flags & SIFT_ROWLOCK_PREPARE_HELD) != 0 && entry.overflow_mxid != 0 {
        let after_swept = o.swept == 0 || sift_pg_mxid_precedes(o.swept, entry.overflow_mxid);
        let before_want = o.wants_mx == 0 || sift_pg_mxid_precedes(entry.overflow_mxid, o.wants_mx);
        if after_swept && before_want {
            o.wants_mx = entry.overflow_mxid;
        }
    }
    unsafe { reap_prepared(entry, &o.seen, ask) };
    (entry.flags & SIFT_ROWLOCK_LAST_LOCKER) == 0
        && (((entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 && unheld(entry) && entry.updater_fxid < o.horizon)
            || is_idle(entry))
}
pub(super) fn abort_sweep(entry: &mut RowLockEntry) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        for i in (0..c_int::from(entry.nholders)).rev() {
            if TransactionIdIsCurrentTransactionId(entry.holders[i as usize].xid) {
                sift_hold_drop(entry, i);
            }
        }
        if TransactionIdIsCurrentTransactionId(updater_of(entry)) {
            resolve_updater(entry, false);
        }
        is_idle(entry)
    })
}
/// The entry of the oldest committed update that no locker holds.
fn oldest_committed(stripe: &mut RowLockStripe<'_>) -> Option<Slot> {
    let mut oldest: Option<(u64, RowLockKey)> = None;
    stripe.sweep(&mut |entry| {
        if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
            && unheld(entry)
            && oldest.is_none_or(|(fxid, _)| entry.updater_fxid < fxid)
        {
            oldest = Some((entry.updater_fxid, entry.key));
        }
        false
    });
    oldest.and_then(|(_, key)| stripe.view().find(&key))
}
pub fn provide_outside(
    rows: &CSiftRowLockTable,
    o: &mut Outside,
    ask: &mut CSiftXidAsk,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::check_interrupts()?;
        if o.wants_mx != 0 {
            sift_mx_free(&mut o.seen);
            o.swept = o.wants_mx;
            o.wants_mx = 0;
            sift_r3_t1_mx_read_try(&mut o.seen, o.swept)?;
        } else if o.wants_answers {
            sift_r3_t1_ask_answer_try(ask)?;
        } else if o.wants_horizon {
            o.horizon = sift_r3_t1_oldest_needed();
        } else {
            o.no_memory = !rows.take_spare();
        }
        o.wants_horizon = false;
        o.wants_chunk = false;
        o.wants_answers = false;
        Ok(())
    }
}
/// The entry for a key that the stripe does not have; without one, `o` tells what the stripe needs first, if anything
/// helps.
pub fn slot_for_write(
    stripe: &mut RowLockStripe<'_>,
    k: &RowLockKey,
    o: &mut Outside,
    ask: &mut CSiftXidAsk,
    allow_chunk: bool,
) -> Option<Slot> {
    if !stripe.view().has_room() {
        if o.horizon == 0 {
            o.wants_horizon = true;
            return None;
        }
        stripe.sweep(&mut |entry| reclaimable(entry, o, Some(ask)));
    }
    if !stripe.view().has_room() {
        if o.wants_mx != 0 {
            return None;
        }
        if ask.answers.must_ask() {
            o.wants_answers = true;
            return None;
        }
        if let Some(at) = table_idle_slot(stripe).or_else(|| oldest_committed(stripe)) {
            stripe.reset(at, k);
            return Some(at);
        }
        if !allow_chunk || stripe.view().at_cap() {
            return None;
        }
        if !rowlock_has_spare() {
            o.wants_chunk = !o.no_memory;
            return None;
        }
    }
    o.wants_mx = 0;
    stripe.add(k)
}
fn retire_overflow(k: &RowLockKey, mx: u32) {
    unsafe {
        let mut members = CSiftMxMembers { mx: 0, members: ptr::null_mut(), running: ptr::null_mut(), n: 0 };
        if sift_r3_t1_mx_read_try(&mut members, mx).is_ok() {
            if !sift_mx_live(&members, true) {
                crate::lock::tier1::sift_tbl_rowlock_clear_overflow(k, mx);
            }
        }
        sift_mx_free(&mut members);
    }
}
fn settle_locked(
    stripe: &mut RowLockStripe<'_>,
    t: &CSiftTouched,
    commit: bool,
    keep_staged: bool,
    rehash: Rehash,
    overflow_out: &mut u32,
    idle_floor: &mut u32,
) -> bool {
    let Some(at) = stripe.view().find(&t.key) else {
        return true;
    };
    let entry = stripe.entry_mut(at);
    if keep_staged && (entry.flags & SIFT_ROWLOCK_PROTECT_ON_ESC) != 0 {
        return false;
    }
    spec_end(entry, t.xid);
    let nholders = entry.nholders;
    for i in (0..nholders).rev() {
        if entry.holders[usize::from(i)].xid == t.xid {
            sift_hold_drop(entry, c_int::from(i));
        }
    }
    if updater_of(entry) == t.xid {
        resolve_updater(entry, commit);
    }
    let entry = *entry;
    if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 && unheld(&entry) {
        stripe.keep(entry.updater_fxid);
    }
    if !is_idle(&entry) {
        if (entry.flags & !SIFT_ROWLOCK_LAST_LOCKER) == 0 && entry.nholders == 0 {
            *overflow_out = entry.overflow_mxid;
        }
    } else if entry.nholders == nholders {
        stripe.remove(at, rehash);
    } else if let Some(at) = last_locker_slot(stripe, at, t, commit, rehash, idle_floor) {
        let entry = stripe.entry_mut(at);
        entry.flags = SIFT_ROWLOCK_LAST_LOCKER;
        entry.updater_fxid = u64::from(t.xid);
    }
    true
}
/// Moves the idle entry that remembers the last locker of a row into the table, or removes it.
fn last_locker_slot(
    stripe: &mut RowLockStripe<'_>,
    at: Slot,
    t: &CSiftTouched,
    commit: bool,
    rehash: Rehash,
    idle_floor: &mut u32,
) -> Option<Slot> {
    if matches!(at, Slot::Table(_)) {
        return Some(at);
    }
    if stripe.view().table().len() < SIFT_ROWLOCK_BUCKETS {
        stripe.remove(at, rehash);
        return stripe.add(&t.key);
    }
    let mut to = None;
    if commit {
        if *idle_floor != t.xid {
            to = table_idle_slot(stripe).filter(|&idle| {
                let user = stripe.view().entry(idle).updater_fxid as u32;
                user == 0 || xid_precedes(user, t.xid)
            });
        }
        if to.is_none() {
            *idle_floor = t.xid;
        }
    }
    stripe.remove(at, rehash);
    if let Some(to) = to {
        stripe.reset(to, &t.key);
    }
    to
}
pub fn settle_one(rows: &'static CSiftRowLockTable, t: &CSiftTouched, commit: bool, keep_staged: bool) -> bool {
    let (mut overflow, mut idle_floor) = (0u32, 0u32);
    let settled = settle_locked(
        &mut rows.write(stripe_of(&t.key)).stripe(),
        t,
        commit,
        keep_staged,
        Rehash::Now,
        &mut overflow,
        &mut idle_floor,
    );
    if commit && overflow != 0 {
        retire_overflow(&t.key, overflow);
    }
    settled
}
pub fn settle_batch(
    rows: &'static CSiftRowLockTable,
    recs: &[CSiftTouched],
    commit: bool,
    keep_staged: bool,
    mut settled: Option<&mut [bool]>,
    esc_loc: Option<RelFileLocator>,
) {
    let n = recs.len();
    if n == 0 {
        return;
    }
    let mut stripes = vec![0u8; n];
    let mut starts = [0usize; SIFT_ROWLOCK_PARTITIONS + 1];
    for (i, r) in recs.iter().enumerate() {
        let si = stripe_of(&r.key);
        stripes[i] = si as u8;
        starts[si + 1] += 1;
    }
    for si in 0..SIFT_ROWLOCK_PARTITIONS {
        starts[si + 1] += starts[si];
    }
    let mut cursors = [0usize; SIFT_ROWLOCK_PARTITIONS];
    cursors.copy_from_slice(&starts[..SIFT_ROWLOCK_PARTITIONS]);
    let mut order = vec![0u32; n];
    for (i, &si) in stripes.iter().enumerate() {
        let pos = cursors[usize::from(si)];
        cursors[usize::from(si)] = pos + 1;
        order[pos] = i as u32;
    }
    let mut overflow = vec![0u32; n];
    let mut rel_counts: Vec<(u64, u32)> = Vec::new();
    for si in 0..SIFT_ROWLOCK_PARTITIONS {
        let (lo, hi) = (starts[si], starts[si + 1]);
        if lo == hi {
            continue;
        }
        let mut idle_floor = 0u32;
        rel_counts.clear();
        let mut held = rows.write(si);
        let mut stripe = held.stripe();
        for j in lo..hi {
            let idx = order[j] as usize;
            let t = &recs[idx];
            overflow[j] = 0;
            let done =
                settle_locked(&mut stripe, t, commit, keep_staged, Rehash::Later, &mut overflow[j], &mut idle_floor);
            if let Some(ref mut s) = settled {
                s[idx] = done;
            }
            if done && esc_loc.is_some() {
                if let Some((_, cnt)) = rel_counts.iter_mut().find(|(p, _)| *p == t.part_id) {
                    *cnt += 1;
                } else {
                    rel_counts.push((t.part_id, 1));
                }
            }
        }
        stripe.finish_rehash();
        drop(held);
        if let Some(loc) = esc_loc {
            for &(part_id, cnt) in &rel_counts {
                sift_esc_note_tier1_release(loc, part_id, cnt);
            }
        }
        if commit {
            for j in lo..hi {
                if overflow[j] != 0 {
                    retire_overflow(&recs[order[j] as usize].key, overflow[j]);
                }
            }
        }
    }
}
