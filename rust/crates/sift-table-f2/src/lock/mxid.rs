//! Safe MultiXact overflow, `SiftXidAsk` state, and 2PC lock mode algorithms
//! drained from `flip4_table_f2/lock_mxid.rs` (`src/table/f2/lock/{mxid,vacuum_mxid,2pc}.c`).

use crate::lock::{
    LockConflictMatrix, LockTupleMode, RowLockEntry, RowLockHolder, SIFT_ROWLOCK_INLINE_MAX,
    SIFT_ROWLOCK_PREPARE_HELD,
};

pub const SIFT_ASK_MAX: usize = 32;
pub const SIFT_ASK_ROUNDS: i32 = 4;

pub const XID_RUNNING: u8 = 1;
pub const XID_COMMITTED: u8 = 2;

/// PG `MultiXactStatus` enum values (`access/multixact.h`).
pub const MX_STATUS_FOR_KEY_SHARE: u32 = 0;
pub const MX_STATUS_FOR_SHARE: u32 = 1;
pub const MX_STATUS_FOR_NO_KEY_UPDATE: u32 = 2;
pub const MX_STATUS_FOR_UPDATE: u32 = 3;

/// PG `LOCKMODE` constants for 2PC row-lock mapping (`storage/lockdefs.h`).
pub const PG_ACCESS_SHARE_LOCK: i32 = 1;
pub const PG_ROW_SHARE_LOCK: i32 = 2;
pub const PG_EXCLUSIVE_LOCK: i32 = 7;
pub const PG_ACCESS_EXCLUSIVE_LOCK: i32 = 8;

/// Raw PG `MultiXactMember` pair (`xid`, `status`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PgMxMember {
    pub xid: u32,
    pub status: u32,
}

#[inline]
pub const fn mx_status_to_mode(status: u32) -> LockTupleMode {
    match status {
        MX_STATUS_FOR_KEY_SHARE => LockTupleMode::KeyShare,
        MX_STATUS_FOR_SHARE => LockTupleMode::Share,
        MX_STATUS_FOR_NO_KEY_UPDATE => LockTupleMode::NoKeyExclusive,
        _ => LockTupleMode::Exclusive,
    }
}

#[inline]
pub const fn mode_to_mx_status(mode: LockTupleMode) -> u32 {
    match mode {
        LockTupleMode::KeyShare => MX_STATUS_FOR_KEY_SHARE,
        LockTupleMode::Share => MX_STATUS_FOR_SHARE,
        LockTupleMode::NoKeyExclusive => MX_STATUS_FOR_NO_KEY_UPDATE,
        LockTupleMode::Exclusive => MX_STATUS_FOR_UPDATE,
    }
}

#[inline]
pub const fn lock_2pc_mode(mode: i32) -> i32 {
    match LockTupleMode::from_u8(mode as u8) {
        Some(LockTupleMode::KeyShare) => PG_ACCESS_SHARE_LOCK,
        Some(LockTupleMode::Share) => PG_ROW_SHARE_LOCK,
        Some(LockTupleMode::NoKeyExclusive) => PG_EXCLUSIVE_LOCK,
        _ => PG_ACCESS_EXCLUSIVE_LOCK,
    }
}

#[inline]
pub const fn mx_status_of(mode: i32) -> u32 {
    match LockTupleMode::from_u8(mode as u8) {
        Some(m) => mode_to_mx_status(m),
        None => MX_STATUS_FOR_UPDATE,
    }
}

#[inline]
pub fn mode_conflicts_bitmask(mode: LockTupleMode) -> u8 {
    let mut mask = 0u8;
    for raw in 0..4u8 {
        if let Some(other) = LockTupleMode::from_u8(raw)
            && LockConflictMatrix::conflicts(other, mode)
        {
            mask |= 1u8 << raw;
        }
    }
    mask
}

/// Returns true if any member is still live.
pub fn mx_live(
    members: &[PgMxMember],
    running: &[bool],
    ignore_own: bool,
    mut is_cur: impl FnMut(u32) -> bool,
) -> bool {
    let n = members.len().min(running.len());
    for i in 0..n {
        let mine = is_cur(members[i].xid);
        if if mine { !ignore_own } else { running[i] } {
            return true;
        }
    }
    false
}

/// Returns the strongest `LockTupleMode` held by the current transaction in `members`, or `-1`.
pub fn mx_held_mode(members: &[PgMxMember], mut is_cur: impl FnMut(u32) -> bool) -> i32 {
    let mut held: i32 = -1;
    for mem in members {
        if is_cur(mem.xid) {
            held = held.max(mx_status_to_mode(mem.status) as i32);
        }
    }
    held
}

/// Filters `members` to drop or lower `xid` to `keep_mode` (`-1` = remove).
/// Writes filtered members into `out` (which must have length >= `members.len() + 1`).
/// Returns `(was_strictly_above, written_count)`.
pub fn mx_lower_filter(
    members: &[PgMxMember],
    xid: u32,
    keep_mode: i32,
    out: &mut [PgMxMember],
) -> (bool, usize) {
    let mut above = false;
    let mut w = 0usize;
    for &mem in members {
        if mem.xid != xid {
            if w < out.len() {
                out[w] = mem;
                w += 1;
            }
        } else if (mx_status_to_mode(mem.status) as i32) > keep_mode {
            above = true;
        }
    }
    if above && keep_mode >= 0 && w < out.len() {
        out[w] = PgMxMember {
            xid,
            status: mode_to_mx_status(
                LockTupleMode::from_u8(keep_mode as u8).unwrap_or(LockTupleMode::KeyShare),
            ),
        };
        w += 1;
    }
    (above, w)
}

/// Safe view over the fields of `SiftXidAsk`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct XidAskBuf {
    pub n: i32,
    pub nq: i32,
    pub rounds: i32,
    pub xid: [u32; SIFT_ASK_MAX],
    pub state: [u8; SIFT_ASK_MAX],
    pub q: [u32; SIFT_ASK_MAX],
    pub gone_q: u64,
    pub gone_fxid: u64,
    pub gone: bool,
}

impl XidAskBuf {
    #[inline]
    pub fn answer_of(&self, xid: u32) -> u8 {
        let n = (self.n.max(0) as usize).min(SIFT_ASK_MAX);
        for i in 0..n {
            if self.xid[i] == xid {
                return self.state[i];
            }
        }
        0
    }

    pub fn ask_running(&mut self, xid: u32, mut is_cur: impl FnMut(u32) -> bool) -> bool {
        if is_cur(xid) {
            return true;
        }
        let state = self.answer_of(xid);
        if state == XID_RUNNING {
            return true;
        }
        if state != 0 {
            return false;
        }
        let nq = (self.nq.max(0) as usize).min(SIFT_ASK_MAX);
        for i in 0..nq {
            if self.q[i] == xid {
                return true;
            }
        }
        if nq < SIFT_ASK_MAX {
            self.q[nq] = xid;
            self.nq = (nq + 1) as i32;
        }
        true
    }

    #[inline]
    pub fn committed(&self, xid: u32) -> bool {
        self.answer_of(xid) == XID_COMMITTED
    }

    #[inline]
    pub fn ask_gone(&mut self, fxid: u64) -> bool {
        if self.gone_fxid == fxid {
            return self.gone;
        }
        self.gone_q = fxid;
        false
    }

    #[inline]
    pub const fn must_ask(&self) -> bool {
        (self.nq > 0 || self.gone_q != 0) && self.rounds < SIFT_ASK_ROUNDS
    }
}

#[inline]
fn hold_drop_swap(e: &mut RowLockEntry, i: usize) {
    e.nholders -= 1;
    let last = e.nholders as usize;
    e.holders[i] = e.holders[last];
    let last_mode = e.holder_mode(last);
    e.set_holder_mode(i, last_mode);
}

/// Drops inline holders of `entry` that `ask` knows have ended.
pub fn hold_drop_ended(
    entry: &mut RowLockEntry,
    ask: Option<&mut XidAskBuf>,
    mut is_cur: impl FnMut(u32) -> bool,
) {
    let mut ask = ask;
    let mut i = 0usize;
    while i < entry.nholders as usize {
        let xid = entry.holders[i].xid;
        let running = match ask.as_deref_mut() {
            Some(a) => a.ask_running(xid, &mut is_cur),
            None => true,
        };
        if running {
            i += 1;
        } else {
            hold_drop_swap(entry, i);
        }
    }
}

/// Queues XID status lookups needed to judge `entry` against `mode`.
pub fn hold_ask(
    entry: &RowLockEntry,
    mode: i32,
    ask: Option<&mut XidAskBuf>,
    mut is_cur: impl FnMut(u32) -> bool,
) {
    let Some(a) = ask else {
        return;
    };
    let req = LockTupleMode::from_u8(mode as u8).unwrap_or(LockTupleMode::Exclusive);
    let mask = mode_conflicts_bitmask(req);
    let all = entry.nholders as usize == SIFT_ROWLOCK_INLINE_MAX
        || (entry.flags & SIFT_ROWLOCK_PREPARE_HELD) != 0;
    for i in 0..entry.nholders as usize {
        if all || (mask & (1u8 << (entry.holder_mode(i) as u8))) != 0 {
            let _ = a.ask_running(entry.holders[i].xid, &mut is_cur);
        }
    }
}

/// Finds the first conflicting running holder on `entry` (inline or overflow),
/// dropping ended inline holders and clearing dead `overflow_mxid`.
pub fn hold_conflict(
    entry: &mut RowLockEntry,
    mode: i32,
    seen_members: &[PgMxMember],
    seen_running: &[bool],
    mut ask: Option<&mut XidAskBuf>,
    mut is_cur: impl FnMut(u32) -> bool,
) -> u32 {
    let req = LockTupleMode::from_u8(mode as u8).unwrap_or(LockTupleMode::Exclusive);
    let mask = mode_conflicts_bitmask(req);
    let mut i = 0usize;
    while i < entry.nholders as usize {
        let xid = entry.holders[i].xid;
        if is_cur(xid) || (mask & (1u8 << (entry.holder_mode(i) as u8))) == 0 {
            i += 1;
        } else {
            let running = match ask.as_deref_mut() {
                Some(a) => a.ask_running(xid, &mut is_cur),
                None => true,
            };
            if running {
                return xid;
            }
            hold_drop_swap(entry, i);
        }
    }
    if entry.overflow_mxid == 0 {
        return 0;
    }
    let mut found = 0u32;
    let n = seen_members.len().min(seen_running.len());
    for j in 0..n {
        if !is_cur(seen_members[j].xid)
            && (mask & (1u8 << (mx_status_to_mode(seen_members[j].status) as u8))) != 0
            && seen_running[j]
        {
            found = seen_members[j].xid;
            break;
        }
    }
    if found == 0 && !mx_live(seen_members, seen_running, false, is_cur) {
        entry.overflow_mxid = 0;
    }
    found
}

/// Request returned by [`hold_add`] when an overflow MultiXact must be grown outside the stripe lock.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HoldGrowRequest {
    pub base: u32,
    pub first: u32,
    pub first_mode: i32,
}

/// Outcome of [`hold_add`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HoldAddOutcome {
    Added,
    AddedWithGrown,
    NeedGrow(HoldGrowRequest),
}

/// Adds `(cur_xid, cur_subxid)` in `mode` to `entry`, or returns `NeedGrow`.
#[allow(clippy::too_many_arguments)]
pub fn hold_add(
    entry: &mut RowLockEntry,
    mode: i32,
    cur_xid: u32,
    cur_subxid: u32,
    ask: &mut XidAskBuf,
    seen_members: &[PgMxMember],
    grown: u32,
    grown_from: u32,
    grown_first: u32,
    mut is_cur: impl FnMut(u32) -> bool,
) -> HoldAddOutcome {
    let req = LockTupleMode::from_u8(mode as u8).unwrap_or(LockTupleMode::Exclusive);
    for i in 0..entry.nholders as usize {
        if entry.holders[i].xid == cur_xid {
            if req > entry.holder_mode(i) {
                entry.set_holder_mode(i, req);
            }
            return HoldAddOutcome::Added;
        }
    }
    if entry.nholders as usize == SIFT_ROWLOCK_INLINE_MAX {
        hold_drop_ended(entry, Some(ask), &mut is_cur);
    }
    if (entry.nholders as usize) < SIFT_ROWLOCK_INLINE_MAX {
        let idx = entry.nholders as usize;
        entry.holders[idx] = RowLockHolder {
            xid: cur_xid,
            subxid: cur_subxid,
        };
        entry.set_holder_mode(idx, req);
        entry.nholders += 1;
        return HoldAddOutcome::Added;
    }
    if entry.overflow_mxid != 0 && mx_held_mode(seen_members, is_cur) >= mode {
        return HoldAddOutcome::Added;
    }
    if grown == 0
        || grown_from != entry.overflow_mxid
        || (entry.overflow_mxid == 0 && grown_first != entry.holders[0].xid)
    {
        return HoldAddOutcome::NeedGrow(HoldGrowRequest {
            base: entry.overflow_mxid,
            first: entry.holders[0].xid,
            first_mode: entry.holder_mode(0) as i32,
        });
    }
    entry.overflow_mxid = grown;
    HoldAddOutcome::AddedWithGrown
}

/// Returns the strongest inline mode held by the current transaction on `entry`, or `-1`.
pub fn hold_held_mode(entry: &RowLockEntry, mut is_cur: impl FnMut(u32) -> bool) -> i32 {
    let mut held: i32 = -1;
    for i in 0..entry.nholders as usize {
        if is_cur(entry.holders[i].xid) {
            held = held.max(entry.holder_mode(i) as i32);
        }
    }
    held
}
