//! Thin C-ABI FFI shim for `src/table/f2/lock/{mxid,vacuum_mxid,2pc}.c`.
//!
//! All MultiXact status/conflict/filter logic, `SiftXidAsk` state machine, and
//! holder conflict/add logic live in `#![forbid(unsafe_code)]`
//! `sift_table_f2::lock::mxid`.

use core::ffi::c_int;

use sift_table_f2::lock::RowLockEntry;
use sift_table_f2::lock::mxid::{self, HoldAddOutcome, PgMxMember, XidAskBuf};

use super::{CMultiXactMember, CSiftHoldOutside, CSiftMxMembers, CSiftXidAsk};
use crate::guard::{opt_slice, opt_slice_mut};

/// Non-throwing PG XID membership predicate (`TransactionIdIsCurrentTransactionId`).
pub type IsCurXidFn = unsafe extern "C" fn(xid: u32) -> bool;

#[inline]
fn ask_to_buf(a: &CSiftXidAsk) -> XidAskBuf {
    XidAskBuf {
        n: a.n,
        nq: a.nq,
        rounds: a.rounds,
        xid: a.xid,
        state: a.state,
        q: a.q,
        gone_q: a.gone_q,
        gone_fxid: a.gone_fxid,
        gone: a.gone,
    }
}

#[inline]
fn ask_from_buf(dst: &mut CSiftXidAsk, src: &XidAskBuf) {
    dst.n = src.n;
    dst.nq = src.nq;
    dst.rounds = src.rounds;
    dst.xid = src.xid;
    dst.state = src.state;
    dst.q = src.q;
    dst.gone_q = src.gone_q;
    dst.gone_fxid = src.gone_fxid;
    dst.gone = src.gone;
}

#[inline]
fn members_to_vec(members: &[CMultiXactMember]) -> Vec<PgMxMember> {
    members
        .iter()
        .map(|m| PgMxMember {
            xid: m.xid,
            status: m.status,
        })
        .collect()
}

/// Maps `LockTupleMode` to PG `LOCKMODE` for 2PC tuple lock persistence (`2pc.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_lock_2pc_mode(mode: c_int) -> c_int {
    mxid::lock_2pc_mode(mode)
}

/// Maps `LockTupleMode` to PG `MultiXactStatus`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_mx_status_of(mode: c_int) -> u32 {
    mxid::mx_status_of(mode)
}

/// Returns true when `s` holds the already-read members of `mx`.
///
/// # Safety
/// `s` must be null or point to a valid `SiftMxMembers`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mx_has(s: *const CSiftMxMembers, mx: u32) -> bool {
    // SAFETY: caller guarantees `s` is valid when non-null.
    unsafe { s.as_ref() }.is_some_and(|m| m.mx != 0 && m.mx == mx)
}

/// Returns true if any member of `s` is still live.
///
/// # Safety
/// `s` must be valid; `is_cur` must be a non-throwing XID predicate.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mx_live(
    s: *const CSiftMxMembers,
    ignore_own: bool,
    is_cur: IsCurXidFn,
) -> bool {
    // SAFETY: caller guarantees `s` and its member/running arrays are valid for `m.n` items.
    let (members, running) = unsafe {
        let Some(m) = s.as_ref() else {
            return false;
        };
        if m.n <= 0 {
            return false;
        }
        let n = m.n as usize;
        (
            members_to_vec(opt_slice(m.members, n)),
            opt_slice(m.running, n),
        )
    };
    mxid::mx_live(&members, running, ignore_own, |x| {
        // SAFETY: `is_cur` is a non-throwing PG XID check.
        unsafe { is_cur(x) }
    })
}

/// Returns the strongest `LockTupleMode` held by the current transaction in `s`, or `-1`.
///
/// # Safety
/// `s` must be valid; `is_cur` must be a non-throwing XID predicate.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mx_held_mode(
    s: *const CSiftMxMembers,
    is_cur: IsCurXidFn,
) -> c_int {
    // SAFETY: caller guarantees `s` and `s.members` are valid for `s.n` items.
    let members = unsafe {
        let Some(m) = s.as_ref() else {
            return -1;
        };
        if m.n <= 0 {
            return -1;
        }
        members_to_vec(opt_slice(m.members, m.n as usize))
    };
    mxid::mx_held_mode(&members, |x| {
        // SAFETY: `is_cur` is a non-throwing PG XID check.
        unsafe { is_cur(x) }
    })
}

/// Filters `s` to drop or lower `xid` to `keep_mode` (`-1` = remove).
/// Writes filtered members into `dst` (capacity `s->n + 1`), sets `*out_n`, and returns
/// `true` iff `xid` previously held a mode strictly above `keep_mode`.
///
/// # Safety
/// `s`, `dst`, and `out_n` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mx_lower_filter(
    s: *const CSiftMxMembers,
    xid: u32,
    keep_mode: c_int,
    dst: *mut CMultiXactMember,
    out_n: *mut c_int,
) -> bool {
    // SAFETY: caller guarantees `s`, `dst` (`n + 1` items), and `out_n` are valid.
    unsafe {
        if !out_n.is_null() {
            *out_n = 0;
        }
        let Some(m) = s.as_ref() else {
            return false;
        };
        if m.n <= 0 || m.members.is_null() || dst.is_null() {
            return false;
        }
        let n = m.n as usize;
        let members = members_to_vec(opt_slice(m.members, n));
        let mut tmp = vec![PgMxMember::default(); n + 1];
        let (above, w) = mxid::mx_lower_filter(&members, xid, keep_mode, &mut tmp);
        let out = opt_slice_mut(dst, n + 1);
        for (i, item) in tmp.iter().take(w).enumerate() {
            out[i] = CMultiXactMember {
                xid: item.xid,
                status: item.status,
            };
        }
        if !out_n.is_null() {
            *out_n = w as c_int;
        }
        above
    }
}

/// Checks or queues whether `xid` is running (`SiftXidAsk`).
///
/// # Safety
/// `a` may be null or valid; `is_cur` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ask_running(
    a: *mut CSiftXidAsk,
    xid: u32,
    is_cur: IsCurXidFn,
) -> bool {
    // SAFETY: `is_cur` is a non-throwing PG XID check; `a` is valid when non-null.
    unsafe {
        if is_cur(xid) {
            return true;
        }
        let Some(ask) = a.as_mut() else {
            return true;
        };
        let mut buf = ask_to_buf(ask);
        let res = buf.ask_running(xid, |x| is_cur(x));
        ask_from_buf(ask, &buf);
        res
    }
}

/// Returns true if `a` recorded `xid` as committed.
///
/// # Safety
/// `a` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ask_committed(a: *const CSiftXidAsk, xid: u32) -> bool {
    // SAFETY: caller guarantees `a` is valid when non-null.
    unsafe { a.as_ref() }.is_some_and(|ask| ask_to_buf(ask).committed(xid))
}

/// Checks or queues whether `fxid` is removable to all snapshots (`GlobalVis`).
///
/// # Safety
/// `a` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ask_gone(a: *mut CSiftXidAsk, fxid: u64) -> bool {
    // SAFETY: caller guarantees `a` is valid when non-null.
    let Some(ask) = (unsafe { a.as_mut() }) else {
        return false;
    };
    let mut buf = ask_to_buf(ask);
    let res = buf.ask_gone(fxid);
    ask_from_buf(ask, &buf);
    res
}

/// Returns true when `a` has unanswered questions within `SIFT_ASK_ROUNDS`.
///
/// # Safety
/// `a` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ask_must(a: *const CSiftXidAsk) -> bool {
    // SAFETY: caller guarantees `a` is valid when non-null.
    unsafe { a.as_ref() }.is_some_and(|ask| ask_to_buf(ask).must_ask())
}

/// Returns true if `e`'s `overflow_mxid` is live (or unread).
///
/// # Safety
/// `e` and `seen` must be valid when non-null; `is_cur` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_hold_overflow_live(
    e: *const RowLockEntry,
    seen: *const CSiftMxMembers,
    is_cur: IsCurXidFn,
) -> bool {
    // SAFETY: caller guarantees `e` and `seen` are valid when non-null.
    unsafe {
        let Some(entry) = e.as_ref() else {
            return false;
        };
        if entry.overflow_mxid == 0 {
            return false;
        }
        if seen.is_null() || !sift_mx_has(seen, entry.overflow_mxid) {
            return true;
        }
        sift_rs_mx_live(seen, false, is_cur)
    }
}

/// Drops inline holders of `e` that `a` knows have ended.
///
/// # Safety
/// `e` and `a` must be valid; `is_cur` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_hold_drop_ended(
    e: *mut RowLockEntry,
    a: *mut CSiftXidAsk,
    is_cur: IsCurXidFn,
) {
    // SAFETY: caller holds stripe exclusive lock over `e` and owns `a`.
    unsafe {
        let Some(entry) = e.as_mut() else {
            return;
        };
        let mut ask_opt = a.as_ref().map(ask_to_buf);
        mxid::hold_drop_ended(entry, ask_opt.as_mut(), |x| is_cur(x));
        if let (Some(dst), Some(src)) = (a.as_mut(), ask_opt.as_ref()) {
            ask_from_buf(dst, src);
        }
    }
}

/// Queues XID status lookups needed to judge `e` against `mode`.
///
/// # Safety
/// `e` and `a` must be valid; `is_cur` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_hold_ask(
    e: *const RowLockEntry,
    mode: c_int,
    a: *mut CSiftXidAsk,
    is_cur: IsCurXidFn,
) {
    // SAFETY: caller holds stripe lock over `e` and owns `a`.
    unsafe {
        let Some(entry) = e.as_ref() else {
            return;
        };
        let mut ask_opt = a.as_ref().map(ask_to_buf);
        mxid::hold_ask(entry, mode, ask_opt.as_mut(), |x| is_cur(x));
        if let (Some(dst), Some(src)) = (a.as_mut(), ask_opt.as_ref()) {
            ask_from_buf(dst, src);
        }
    }
}

/// Finds the first conflicting running holder on `e` (inline or overflow `seen`),
/// dropping ended inline holders and clearing dead `overflow_mxid`.
///
/// # Safety
/// `e`, `seen`, and `a` must be valid when non-null; `is_cur` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_hold_conflict(
    e: *mut RowLockEntry,
    mode: c_int,
    seen: *const CSiftMxMembers,
    a: *mut CSiftXidAsk,
    is_cur: IsCurXidFn,
) -> u32 {
    // SAFETY: caller holds stripe exclusive lock over `e`; `seen` and `a` valid when non-null.
    unsafe {
        let Some(entry) = e.as_mut() else {
            return 0;
        };
        let (members, running) = if let Some(m) = seen.as_ref()
            && m.n > 0
        {
            let n = m.n as usize;
            (
                members_to_vec(opt_slice(m.members, n)),
                opt_slice(m.running, n),
            )
        } else {
            (Vec::new(), &[][..])
        };
        let mut ask_opt = a.as_ref().map(ask_to_buf);
        let found = mxid::hold_conflict(entry, mode, &members, running, ask_opt.as_mut(), |x| {
            is_cur(x)
        });
        if let (Some(dst), Some(src)) = (a.as_mut(), ask_opt.as_ref()) {
            ask_from_buf(dst, src);
        }
        found
    }
}

/// Adds `(cur_xid, cur_subxid)` in `mode` to `e`, or requests a MultiXact grow in `o`.
///
/// # Safety
/// `e` and `o` must be valid; `is_cur` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_hold_add(
    e: *mut RowLockEntry,
    mode: c_int,
    cur_xid: u32,
    cur_subxid: u32,
    o: *mut CSiftHoldOutside,
    is_cur: IsCurXidFn,
) -> bool {
    // SAFETY: caller holds stripe exclusive lock over `e` and owns `o`.
    unsafe {
        let (Some(entry), Some(out)) = (e.as_mut(), o.as_mut()) else {
            return false;
        };
        let seen_members = if out.seen.n > 0 {
            members_to_vec(opt_slice(out.seen.members, out.seen.n as usize))
        } else {
            Vec::new()
        };
        let mut ask_buf = ask_to_buf(&out.ask);
        let outcome = mxid::hold_add(
            entry,
            mode,
            cur_xid,
            cur_subxid,
            &mut ask_buf,
            &seen_members,
            out.grown,
            out.grown_from,
            out.grown_first,
            |x| is_cur(x),
        );
        ask_from_buf(&mut out.ask, &ask_buf);
        match outcome {
            HoldAddOutcome::Added => true,
            HoldAddOutcome::AddedWithGrown => {
                out.grown = 0;
                true
            }
            HoldAddOutcome::NeedGrow(req) => {
                out.grow = true;
                out.base = req.base;
                out.first = req.first;
                out.first_mode = req.first_mode;
                false
            }
        }
    }
}

/// Returns the strongest inline mode held by the current transaction on `e`, or `-1`.
///
/// # Safety
/// `e` must be valid; `is_cur` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_hold_held_mode(
    e: *const RowLockEntry,
    is_cur: IsCurXidFn,
) -> c_int {
    // SAFETY: caller holds stripe lock over `e` and `is_cur` is non-throwing.
    unsafe {
        let Some(entry) = e.as_ref() else {
            return -1;
        };
        mxid::hold_held_mode(entry, |x| is_cur(x))
    }
}
