use crate::common::{CMultiXactMember, CSiftHoldOutside, CSiftMxMembers, CSiftXidAsk};
use core::ffi::c_int;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f2::lock::RowLockEntry;
use sift_table_f2::lock::mxid::{self, HoldAddOutcome, PgMxMember, XidAskBuf};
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
pub fn sift_rs_lock_2pc_mode(mode: c_int) -> c_int {
    mxid::lock_2pc_mode(mode)
}
pub fn sift_rs_mx_status_of(mode: c_int) -> u32 {
    mxid::mx_status_of(mode)
}
pub unsafe fn sift_mx_has(s: *const CSiftMxMembers, mx: u32) -> bool {
    unsafe { s.as_ref() }.is_some_and(|m| m.mx != 0 && m.mx == mx)
}
pub unsafe fn sift_rs_mx_live(
    s: *const CSiftMxMembers,
    ignore_own: bool,
    is_cur: IsCurXidFn,
) -> bool {
    unsafe {
        let (members, running) = {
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
        mxid::mx_live(&members, running, ignore_own, |x| is_cur(x))
    }
}
pub unsafe fn sift_rs_mx_held_mode(s: *const CSiftMxMembers, is_cur: IsCurXidFn) -> c_int {
    unsafe {
        let members = {
            let Some(m) = s.as_ref() else {
                return -1;
            };
            if m.n <= 0 {
                return -1;
            }
            members_to_vec(opt_slice(m.members, m.n as usize))
        };
        mxid::mx_held_mode(&members, |x| is_cur(x))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mx_lower_filter(
    s: *const CSiftMxMembers,
    xid: u32,
    keep_mode: c_int,
    dst: *mut CMultiXactMember,
    out_n: *mut c_int,
) -> bool {
    unsafe {
        sift_pg_base::guard::write_opt(out_n, 0);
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
        sift_pg_base::guard::write_opt(out_n, w as c_int);
        above
    }
}
pub unsafe fn sift_rs_ask_running(a: *mut CSiftXidAsk, xid: u32, is_cur: IsCurXidFn) -> bool {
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
pub unsafe fn sift_ask_committed(a: *const CSiftXidAsk, xid: u32) -> bool {
    unsafe { a.as_ref() }.is_some_and(|ask| ask_to_buf(ask).committed(xid))
}
pub unsafe fn sift_ask_gone(a: *mut CSiftXidAsk, fxid: u64) -> bool {
    let Some(ask) = (unsafe { a.as_mut() }) else {
        return false;
    };
    let mut buf = ask_to_buf(ask);
    let res = buf.ask_gone(fxid);
    ask_from_buf(ask, &buf);
    res
}
pub unsafe fn sift_ask_must(a: *const CSiftXidAsk) -> bool {
    unsafe { a.as_ref() }.is_some_and(|ask| ask_to_buf(ask).must_ask())
}
pub unsafe fn sift_rs_hold_overflow_live(
    e: *const RowLockEntry,
    seen: *const CSiftMxMembers,
    is_cur: IsCurXidFn,
) -> bool {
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
pub unsafe fn sift_rs_hold_drop_ended(
    e: *mut RowLockEntry,
    a: *mut CSiftXidAsk,
    is_cur: IsCurXidFn,
) {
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
pub unsafe fn sift_rs_hold_ask(
    e: *const RowLockEntry,
    mode: c_int,
    a: *mut CSiftXidAsk,
    is_cur: IsCurXidFn,
) {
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
pub unsafe fn sift_rs_hold_conflict(
    e: *mut RowLockEntry,
    mode: c_int,
    seen: *const CSiftMxMembers,
    a: *mut CSiftXidAsk,
    is_cur: IsCurXidFn,
) -> u32 {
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
pub unsafe fn sift_rs_hold_add(
    e: *mut RowLockEntry,
    mode: c_int,
    cur_xid: u32,
    cur_subxid: u32,
    o: *mut CSiftHoldOutside,
    is_cur: IsCurXidFn,
) -> bool {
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
pub unsafe fn sift_rs_hold_held_mode(e: *const RowLockEntry, is_cur: IsCurXidFn) -> c_int {
    unsafe {
        let Some(entry) = e.as_ref() else {
            return -1;
        };
        mxid::hold_held_mode(entry, |x| is_cur(x))
    }
}
