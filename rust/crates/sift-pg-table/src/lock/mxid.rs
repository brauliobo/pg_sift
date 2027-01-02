use crate::common::{CMultiXactMember, CSiftHoldOutside, CSiftMxMembers, CSiftXidAsk};
use core::ffi::c_int;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f2::lock::RowLockEntry;
use sift_table_f2::lock::mxid::{self, HoldAddOutcome, PgMxMember};
pub type IsCurXidFn = unsafe extern "C-unwind" fn(xid: u32) -> bool;
#[inline]
fn members_to_vec(members: &[CMultiXactMember]) -> Vec<PgMxMember> {
    members.iter().map(|m| PgMxMember { xid: m.xid, status: m.status }).collect()
}
pub use mxid::lock_2pc_mode as sift_rs_lock_2pc_mode;
pub use mxid::mx_status_of as sift_rs_mx_status_of;
pub fn sift_mx_has(s: &CSiftMxMembers, mx: u32) -> bool {
    s.mx != 0 && s.mx == mx
}
impl CSiftMxMembers {
    unsafe fn values(&self) -> Vec<PgMxMember> {
        members_to_vec(unsafe { opt_slice(self.members, self.n.max(0) as usize) })
    }
    unsafe fn running(&self) -> &[bool] {
        unsafe { opt_slice(self.running, self.n.max(0) as usize) }
    }
}
pub unsafe fn sift_rs_mx_live(s: &CSiftMxMembers, ignore_own: bool, is_cur: IsCurXidFn) -> bool {
    unsafe { mxid::mx_live(&s.values(), s.running(), ignore_own, |x| is_cur(x)) }
}
pub unsafe fn sift_rs_mx_held_mode(s: &CSiftMxMembers, is_cur: IsCurXidFn) -> c_int {
    unsafe { mxid::mx_held_mode(&s.values(), |x| is_cur(x)) }
}
pub extern "C" fn sift_rs_mx_lower_filter(
    s: Option<&CSiftMxMembers>,
    xid: u32,
    keep_mode: c_int,
    dst: Option<sift_pg_base::pg::borrow::PgRef<'_, CMultiXactMember>>,
    mut out_n: Option<&mut c_int>,
) -> bool {
    if let Some(out) = out_n.as_deref_mut() {
        *out = 0;
    }
    let (Some(m), Some(dst)) = (s, dst) else {
        return false;
    };
    if m.n <= 0 || m.members.is_null() {
        return false;
    }
    let n = m.n as usize;
    unsafe {
        let members = members_to_vec(opt_slice(m.members, n));
        let mut tmp = vec![PgMxMember::default(); n + 1];
        let (above, w) = mxid::mx_lower_filter(&members, xid, keep_mode, &mut tmp);
        let out = opt_slice_mut(dst.as_ptr(), n + 1);
        for (i, item) in tmp.iter().take(w).enumerate() {
            out[i] = CMultiXactMember { xid: item.xid, status: item.status };
        }
        if let Some(out) = out_n {
            *out = w as i32;
        }
        above
    }
}
pub unsafe fn sift_rs_ask_running(a: &mut CSiftXidAsk, xid: u32, is_cur: IsCurXidFn) -> bool {
    a.answers.ask_running(xid, |x| unsafe { is_cur(x) })
}
pub unsafe fn sift_rs_hold_overflow_live(entry: &RowLockEntry, seen: &CSiftMxMembers, is_cur: IsCurXidFn) -> bool {
    entry.overflow_mxid != 0
        && (!sift_mx_has(seen, entry.overflow_mxid) || unsafe { sift_rs_mx_live(seen, false, is_cur) })
}
pub unsafe fn sift_rs_hold_drop_ended(entry: &mut RowLockEntry, a: Option<&mut CSiftXidAsk>, is_cur: IsCurXidFn) {
    mxid::hold_drop_ended(entry, a.map(|ask| &mut ask.answers), |x| unsafe { is_cur(x) });
}
pub unsafe fn sift_rs_hold_ask(entry: &RowLockEntry, mode: c_int, a: &mut CSiftXidAsk, is_cur: IsCurXidFn) {
    mxid::hold_ask(entry, mode, Some(&mut a.answers), |x| unsafe { is_cur(x) });
}
pub unsafe fn sift_rs_hold_conflict(
    entry: &mut RowLockEntry,
    mode: c_int,
    seen: &CSiftMxMembers,
    a: &mut CSiftXidAsk,
    is_cur: IsCurXidFn,
) -> u32 {
    unsafe { mxid::hold_conflict(entry, mode, &seen.values(), seen.running(), Some(&mut a.answers), |x| is_cur(x)) }
}
pub unsafe fn sift_rs_hold_add(
    entry: &mut RowLockEntry,
    mode: c_int,
    cur_xid: u32,
    cur_subxid: u32,
    out: &mut CSiftHoldOutside,
    is_cur: IsCurXidFn,
) -> bool {
    unsafe {
        let seen_members = out.seen.values();
        let outcome = mxid::hold_add(
            entry,
            mode,
            cur_xid,
            cur_subxid,
            &mut out.ask.answers,
            &seen_members,
            out.grown,
            out.grown_from,
            out.grown_first,
            |x| is_cur(x),
        );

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
pub unsafe fn sift_rs_hold_held_mode(entry: &RowLockEntry, is_cur: IsCurXidFn) -> c_int {
    mxid::hold_held_mode(entry, |x| unsafe { is_cur(x) })
}
