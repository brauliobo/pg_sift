//! Live C-ABI cutover for `src/col/f2/part/preferred.c`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{
    CExtent, CRelFileLocator, pg_alloc, sift_f2d_fsm_release_try, sift_f2d_register_preferred_cbs,
    sift_f2d_rel_locator, sift_f2d_top_xact_mcxt,
};
use crate::f2d_storage_ffi::{err_from_buf, oom_err};
use crate::ffi_guard;

struct PreferredState {
    ptr: *mut CExtent,
    n: c_int,
    locator: CRelFileLocator,
    registered: bool,
}

thread_local! {
    static PREFERRED: RefCell<PreferredState> = const {
        RefCell::new(PreferredState {
            ptr: ptr::null_mut(),
            n: 0,
            locator: CRelFileLocator { spc_oid: 0, db_oid: 0, rel_number: 0 },
            registered: false,
        })
    };
}

extern "C" fn preferred_clear_cb() {
    PREFERRED.with(|cell| {
        let mut st = cell.borrow_mut();
        st.ptr = ptr::null_mut();
        st.n = 0;
    });
}

#[inline]
fn rel_matches(rel: *mut c_void, st: &PreferredState) -> bool {
    if st.n <= 0 || rel.is_null() {
        return false;
    }
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `rel->rd_locator`.
    unsafe { sift_f2d_rel_locator(rel, &mut loc) };
    loc == st.locator
}

/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_preferred_of(rel: *mut c_void) -> bool {
    PREFERRED.with(|cell| rel_matches(rel, &cell.borrow()))
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_prefer_extents`.
pub unsafe extern "C" fn sift_rs_part_prefer_extents(
    rel: *mut c_void,
    ext: *const CExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let need_reg = PREFERRED.with(|cell| !cell.borrow().registered);
        if need_reg {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: registers transaction/subxact end callbacks under SIFT_HOST_TRY.
            let st = unsafe {
                sift_f2d_register_preferred_cbs(preferred_clear_cb, preferred_clear_cb, &mut eb)
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            PREFERRED.with(|cell| cell.borrow_mut().registered = true);
        }
        let count = n.max(0) as usize;
        // SAFETY: allocates in TopTransactionContext so PG frees at xact end.
        let top_cx = unsafe { sift_f2d_top_xact_mcxt() };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let copy = unsafe {
            pg_alloc(
                top_cx,
                count.max(1) * core::mem::size_of::<CExtent>(),
                false,
            )
        }
        .cast::<CExtent>();
        if copy.is_null() {
            return Err(oom_err());
        }
        if count > 0 && !ext.is_null() {
            // SAFETY: copies `count` extents.
            unsafe { ptr::copy_nonoverlapping(ext, copy, count) };
        }
        let mut loc = CRelFileLocator::default();
        // SAFETY: reads `rel->rd_locator`.
        unsafe { sift_f2d_rel_locator(rel, &mut loc) };
        PREFERRED.with(|cell| {
            let mut st = cell.borrow_mut();
            st.ptr = copy;
            st.n = n;
            st.locator = loc;
        });
        Ok(())
    })
}

/// # Safety
/// `locator` must point to a readable `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_discard_preferred(locator: *const CRelFileLocator) {
    if locator.is_null() {
        return;
    }
    // SAFETY: `locator` is readable.
    let target = unsafe { *locator };
    PREFERRED.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.n > 0 && st.locator == target {
            st.ptr = ptr::null_mut();
            st.n = 0;
        }
    });
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_release_preferred`.
pub unsafe extern "C" fn sift_rs_part_release_preferred(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let held = PREFERRED.with(|cell| {
            let mut st = cell.borrow_mut();
            if rel_matches(rel, &st) {
                let p = st.ptr;
                let n = st.n;
                st.ptr = ptr::null_mut();
                st.n = 0;
                Some((p, n))
            } else {
                None
            }
        });
        if let Some((ptr_ext, n)) = held {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: SIFT_HOST_TRY-guarded `sift_fsm_release`.
            let st = unsafe { sift_f2d_fsm_release_try(rel, ptr_ext, n, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        Ok(())
    })
}

/// # Safety
/// `want` and `out` are valid writable pointers (`out` has space for all taken extents).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_take_preferred(
    rel: *mut c_void,
    want: *mut u64,
    chunk: u64,
    out: *mut CExtent,
) -> c_int {
    if want.is_null() || out.is_null() {
        return 0;
    }
    PREFERRED.with(|cell| {
        let mut st = cell.borrow_mut();
        let mut taken = 0usize;
        // SAFETY: `want` is valid.
        let mut rem = unsafe { *want };
        while rem > 0 && rel_matches(rel, &st) && !st.ptr.is_null() {
            // SAFETY: `st.ptr` points to the head preferred extent.
            let head = unsafe { &mut *st.ptr };
            let take = u64::from(head.nblocks).min(rem).min(chunk);
            // SAFETY: `out` has capacity for taken extents.
            unsafe {
                *out.add(taken) = CExtent {
                    start: head.start,
                    nblocks: take as u32,
                };
            }
            taken += 1;
            rem -= take;
            head.start += take as u32;
            head.nblocks -= take as u32;
            if head.nblocks == 0 {
                // SAFETY: advances to next preferred extent in array.
                st.ptr = unsafe { st.ptr.add(1) };
                st.n -= 1;
                if st.n == 0 {
                    st.ptr = ptr::null_mut();
                }
            }
        }
        // SAFETY: `want` is writable.
        unsafe { *want = rem };
        let _ = slice::from_raw_parts::<CExtent>;
        taken as c_int
    })
}

/// # Safety
/// `blk` is a valid writable `BlockNumber*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_take_preferred_page(rel: *mut c_void, blk: *mut u32) -> bool {
    if blk.is_null() {
        return false;
    }
    let mut want = 1u64;
    let mut one = CExtent::default();
    // SAFETY: calls `sift_part_preferred_of` / `sift_part_take_preferred`.
    if !unsafe { sift_part_preferred_of(rel) }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        || unsafe { sift_part_take_preferred(rel, &mut want, 1, &mut one) } == 0
    {
        return false;
    }
    // SAFETY: `blk` is writable.
    unsafe { *blk = one.start };
    true
}
