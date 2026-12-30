use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::build::bl::page_mut;
use crate::f2::storage::l0::del::{
    CXlPdAppend, PD_MAX_RECS, SIFT_PD_TID_RUN, SIFT_PD_TID_SUCC, SIFT_PD_TID_UPDATED, SIFT_PEND_DEL_PLAIN,
    sift_r3_del_xid_to_fxid,
};
use crate::f2::storage::l0::delvec::{fxid_follows, fxid_is_valid};
use core::ffi::c_int;
use sift_abi::xid::fxid_older;
use sift_f2_l0::pend_del::{NewPendDelPage, PendDelAppend};
use sift_pg_base::guard::opt_slice;
#[inline]
fn is_pair(recs: *const CPendDelRec, n: c_int) -> bool {
    if n <= 1 {
        return false;
    }
    let (t0, t1) = unsafe { ((*recs).tid, (*recs.add(1)).tid) };
    (t0 & SIFT_PD_TID_UPDATED) != 0 && (t1 & SIFT_PD_TID_SUCC) != 0
}
fn run_pairs(recs: *const CPendDelRec, n: c_int, max: c_int) -> c_int {
    unsafe {
        let (r0, r1) = (*recs, *recs.add(1));
        let mut k: c_int = 1;
        for j in 1..max {
            if !is_pair(recs.add((2 * j) as usize), n - 2 * j) {
                break;
            }
            let (rk0, rk1) = (*recs.add((2 * j) as usize), *recs.add((2 * j + 1) as usize));
            if rk0.xmax != r0.xmax
                || rk0.cmax != r0.cmax
                || rk0.tid != r0.tid.wrapping_add(j as u64)
                || rk1.tid != r1.tid.wrapping_add(j as u64)
            {
                break;
            }
            k = j + 1;
        }
        k
    }
}
pub unsafe fn sift_pd_encode(
    recs: *const CPendDelRec,
    n: c_int,
    room: c_int,
    have: c_int,
    out: *mut CPendDelRec,
    held: &mut c_int,
) -> c_int {
    unsafe {
        let mut done: c_int = 0;
        let mut h: c_int = 0;
        while n > done && room > h {
            let cur = recs.add(done as usize);
            let pair = is_pair(cur, n - done);
            let pairs = if pair { run_pairs(cur, n - done, (PD_MAX_RECS - have - done) / 2) } else { 0 };
            let width: c_int = if pair { 2 } else { 1 };
            let step = (2 * pairs).max(1);
            if h + width > room || have + done + step > PD_MAX_RECS {
                break;
            }
            if !out.is_null() {
                sift_pg_base::guard::copy_opt(cur, out.add(h as usize), width.max(0) as usize);
                if pairs > 1 {
                    (*out.add(h as usize)).tid |= SIFT_PD_TID_RUN;
                    (*out.add((h + 1) as usize)).xmax = pairs as u32;
                }
            }
            h += width;
            done += step;
        }
        *held = h;
        done
    }
}
pub unsafe fn sift_pd_range_meta(recs: *const CPendDelRec, r: &mut CXlPdAppend) {
    unsafe {
        r.min_xid = 0;
        r.max_xid = 0;
        for &item in sift_pg_base::guard::opt_slice(recs, r.take as usize) {
            let f = sift_r3_del_xid_to_fxid(item.xmax);
            if (item.tid & SIFT_PD_TID_SUCC) != 0 {
                continue;
            }
            if (item.tid & SIFT_PD_TID_UPDATED) == 0 {
                r.add_flags |= SIFT_PEND_DEL_PLAIN;
            }
            r.min_xid = fxid_older(r.min_xid, f);
            if !fxid_is_valid(r.max_xid) || fxid_follows(f, r.max_xid) {
                r.max_xid = f;
            }
        }
    }
}
pub(crate) fn pd_append<'b>(rec: &CXlPdAppend, encoded: &'b [u8]) -> PendDelAppend<'b> {
    PendDelAppend {
        new_page: (rec.is_new != 0).then_some(NewPendDelPage {
            generation: rec.gen_id,
            part_id: rec.part_id,
            prev_blk: rec.prev_blk,
        }),
        encoded,
        nrecs: rec.take,
        flags: rec.add_flags,
        min_xid: rec.min_xid,
        max_xid: rec.max_xid,
    }
}
/// # Safety
/// `page` is held exclusively, and `enc` has as many records as `rec` says.
pub unsafe fn sift_r3_pd_apply(
    page: *mut u8,
    rec: *const CXlPdAppend,
    enc: *const CPendDelRec,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: as the caller promises.
    unsafe {
        let encoded = opt_slice(enc.cast::<u8>(), usize::from((*rec).held) * size_of::<CPendDelRec>());
        pd_append(&*rec, encoded).ready(page_mut(page.cast())).map(|ready| ready.apply())
    }
}
