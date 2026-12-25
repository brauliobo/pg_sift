//! Live C-ABI cutover replacing `src/col/f2/del/pend_xlog.c` (codec/apply logic).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::r3_f2_gp_ffi::corrupt_err;
use crate::r3_f2_gp_ffi::del_ops_ffi::{
    CPendDelPageData, CXlPdAppend, PD_MAX_RECS, SIFT_PD_TID_RUN, SIFT_PD_TID_SUCC,
    SIFT_PD_TID_UPDATED, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_MAGIC, SIFT_PEND_DEL_PLAIN,
    sift_r3_del_page_get_used, sift_r3_del_page_init_pend, sift_r3_del_page_set_used_seal,
    sift_r3_del_write_new_pages_try, sift_r3_del_xid_to_fxid,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{fxid_follows, fxid_is_valid, fxid_precedes};

#[inline]
fn is_pair(recs: *const CPendDelRec, n: c_int) -> bool {
    if n <= 1 {
        return false;
    }
    // SAFETY: `n > 1`, so indices 0 and 1 are in bounds.
    let t0 = unsafe { (*recs).tid };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let t1 = unsafe { (*recs.add(1)).tid };
    (t0 & SIFT_PD_TID_UPDATED) != 0 && (t1 & SIFT_PD_TID_SUCC) != 0
}

fn run_pairs(recs: *const CPendDelRec, n: c_int, max: c_int) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let r0 = unsafe { *recs };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let r1 = unsafe { *recs.add(1) };
    let mut k: c_int = 1;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    while k < max && is_pair(unsafe { recs.add((2 * k) as usize) }, n - 2 * k) {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rk0 = unsafe { *recs.add((2 * k) as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rk1 = unsafe { *recs.add((2 * k + 1) as usize) };
        if rk0.xmax != r0.xmax
            || rk0.cmax != r0.cmax
            || rk0.tid != r0.tid.wrapping_add(k as u64)
            || rk1.tid != r1.tid.wrapping_add(k as u64)
        {
            break;
        }
        k += 1;
    }
    k
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pd_encode(
    recs: *const CPendDelRec,
    n: c_int,
    room: c_int,
    have: c_int,
    out: *mut CPendDelRec,
    held: *mut c_int,
) -> c_int {
    let mut done: c_int = 0;
    let mut h: c_int = 0;
    while done < n && h < room {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cur = unsafe { recs.add(done as usize) };
        let pair = is_pair(cur, n - done);
        let pairs = if pair {
            run_pairs(cur, n - done, (PD_MAX_RECS - have - done) / 2)
        } else {
            0
        };
        let width: c_int = if pair { 2 } else { 1 };
        let step = (2 * pairs).max(1);
        if h + width > room || have + done + step > PD_MAX_RECS {
            break;
        }
        if !out.is_null() {
            // SAFETY: `h + width <= room` and `out` has capacity `room`.
            unsafe {
                ptr::copy_nonoverlapping(cur, out.add(h as usize), width as usize);
                if pairs > 1 {
                    (*out.add(h as usize)).tid |= SIFT_PD_TID_RUN;
                    (*out.add((h + 1) as usize)).xmax = pairs as u32;
                }
            }
        }
        h += width;
        done += step;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *held = h };
    done
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pd_range_meta(recs: *const CPendDelRec, rec: *mut CXlPdAppend) {
    // SAFETY: `rec` points to a valid `SiftXlPdAppend`, `recs` has `rec.take` entries.
    let r = unsafe { &mut *rec };
    r.min_xid = 0;
    r.max_xid = 0;
    for i in 0..r.take as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let item = unsafe { *recs.add(i) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let f = unsafe { sift_r3_del_xid_to_fxid(item.xmax) };
        if (item.tid & SIFT_PD_TID_SUCC) != 0 {
            continue;
        }
        if (item.tid & SIFT_PD_TID_UPDATED) == 0 {
            r.add_flags |= SIFT_PEND_DEL_PLAIN;
        }
        if !fxid_is_valid(r.min_xid) || fxid_precedes(f, r.min_xid) {
            r.min_xid = f;
        }
        if !fxid_is_valid(r.max_xid) || fxid_follows(f, r.max_xid) {
            r.max_xid = f;
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_pd_apply(
    page: *mut u8,
    rec: *const CXlPdAppend,
    enc: *const CPendDelRec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rec = unsafe { &*rec };
        // `SiftPageGetData(page)` is `page + 24` (`SizeOfPageHeaderData == 24`).
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pd = unsafe { &mut *page.add(24).cast::<CPendDelPageData>() };
        let hdr_sz = core::mem::size_of::<CPendDelPageData>() as u32;
        if rec.is_new != 0 {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_del_page_init_pend(page, rec.gen_id, rec.part_id) };
            pd.magic = SIFT_PEND_DEL_MAGIC;
            pd.flags = rec.add_flags;
            pd.next_or_prev_blk = rec.prev_blk;
            pd.min_xid = 0;
            pd.max_xid = 0;
        }
        let used = if rec.is_new != 0 {
            hdr_sz
        } else {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_del_page_get_used(page) }
        };
        let rec_sz = core::mem::size_of::<CPendDelRec>() as u32;
        let have = ((used - hdr_sz) / rec_sz) as usize;
        if have + (rec.held as usize) > SIFT_PEND_DEL_CAP {
            return Err(corrupt_err(format!(
                "pend_del append {} overflows page (have {have})",
                rec.held
            )));
        }
        if rec.held > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let dst = unsafe {
                page.add(24 + hdr_sz as usize)
                    .cast::<CPendDelRec>()
                    .add(have)
            };
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(enc, dst, rec.held as usize) };
        }
        pd.nrecs = pd.nrecs.wrapping_add(rec.take);
        pd.flags |= rec.add_flags;
        if fxid_is_valid(rec.min_xid)
            && (!fxid_is_valid(pd.min_xid) || fxid_precedes(rec.min_xid, pd.min_xid))
        {
            pd.min_xid = rec.min_xid;
        }
        if fxid_is_valid(rec.max_xid)
            && (!fxid_is_valid(pd.max_xid) || fxid_follows(rec.max_xid, pd.max_xid))
        {
            pd.max_xid = rec.max_xid;
        }
        let new_used = hdr_sz + ((have + rec.held as usize) as u32) * rec_sz;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_del_page_set_used_seal(page, new_used) };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pd_write_new_pages`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pd_write_new_pages(
    p_0: *mut c_void,
    p_1: u32,
    p_2: *mut u32,
    p_3: *mut c_int,
    p_4: bool,
    p_5: u16,
    p_6: *const CPendDelRec,
    p_7: c_int,
    p_8: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_r3_pd_write_new_pages(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_pd_write_new_pages(
    rel: *mut c_void,
    part_id: u32,
    head: *mut u32,
    pages: *mut c_int,
    count_pages: bool,
    flags: u16,
    recs: *const CPendDelRec,
    n: c_int,
    guard: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_write_new_pages_try(
                    rel,
                    part_id,
                    head,
                    pages,
                    count_pages,
                    flags,
                    recs,
                    n,
                    guard,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}
