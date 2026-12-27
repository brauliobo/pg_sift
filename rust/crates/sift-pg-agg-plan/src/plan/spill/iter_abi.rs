//! C-ABI entrypoints for `SiftGroupSpillIter` (`src/agg/planning.h`).

use core::ffi::c_void;
use core::mem::zeroed;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_buffile_close, sift_host_free};
use crate::hooks::sift_ht_destroy;
use sift_pg_agg_abi::vector::{CSiftRecBuf, CSiftSaltedHT, SIFT_HT_NO_EXT};

use crate::plan::spill::iter::{RsGroupSpillIter, SpillPartitionFrame};
use crate::plan::spill::set::{RsGroupSpill, SIFT_SPILL_MAX_DEPTH};
use sift_pg_core::st_try;

/// Begins a pull iterator over `sp` (`sift_rs_gspill_iter_begin`).
///
/// # Safety
/// `sp`, `it_out`, and `err` must be valid pointers.
pub unsafe fn gspill_iter_begin_inner(
    sp: *mut c_void,
    budget: u64,
    consume: bool,
    it_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &mut *sp.cast::<RsGroupSpill>();
        st_try!(s.top.seal(&mut s.open_files, &mut s.bytes, err));
        let mut stack = [SpillPartitionFrame {
            set: ptr::null_mut(),
            next: 0,
        }; SIFT_SPILL_MAX_DEPTH + 1];
        stack[0] = SpillPartitionFrame {
            set: &mut *s.top,
            next: 0,
        };
        let it = Box::new(RsGroupSpillIter {
            sp: sp.cast::<RsGroupSpill>(),
            owned_slot: ptr::null_mut(),
            budget,
            consume,
            rec_c: CSiftRecBuf {
                p: ptr::null_mut(),
                cap: 0,
            },
            rec: Vec::new(),
            chunk: Vec::new(),
            stack,
            top: 0,
            ht: zeroed(),
            live: false,
        });
        *it_out = Box::into_raw(it).cast();
        SiftStatus::Ok
    }
}

/// Stores `SiftRsOwned` slot on `it`.
///
/// # Safety
/// `it` must be a valid `RsGroupSpillIter` pointer.
pub unsafe fn gspill_iter_set_owned_inner(it: *mut c_void, slot: *mut c_void) {
    // SAFETY: `it` is valid.
    unsafe { (*it.cast::<RsGroupSpillIter>()).owned_slot = slot };
}

pub unsafe fn gspill_iter_cxt_inner(it: *const c_void) -> *mut HostMemCtx {
    // SAFETY: `it` and `it->sp` are valid.
    unsafe { (*(*it.cast::<RsGroupSpillIter>()).sp).cxt }
}

pub unsafe fn gspill_iter_owned_inner(it: *const c_void) -> *mut c_void {
    // SAFETY: `it` is valid.
    unsafe { (*it.cast::<RsGroupSpillIter>()).owned_slot }
}

pub unsafe fn gspill_iter_drop_mem_inner(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsGroupSpillIter>()) });
    }
}

pub unsafe fn gspill_iter_next_inner(
    it: *mut c_void,
    ht_out: *mut *const CSiftSaltedHT,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let iter = &mut *it.cast::<RsGroupSpillIter>();
        if iter.live {
            sift_ht_destroy(&mut iter.ht);
        }
        iter.live = false;
        let mut out: *const CSiftSaltedHT = ptr::null();

        while iter.top >= 0 && out.is_null() {
            if (*iter.sp).run.is_some() {
                let is_dist = (*(*iter.sp).shape).ext_dist_off != SIFT_HT_NO_EXT;
                let res = if is_dist {
                    iter.sort_load_distinct(err)
                } else {
                    iter.sort_load(err)
                };
                match res {
                    Ok(live) => {
                        iter.live = live;
                        if live {
                            out = &iter.ht;
                        }
                        continue;
                    }
                    Err(st) => return st,
                }
            }
            let at = iter.top as usize;
            let set_ptr = iter.stack[at].set;
            let mut p = iter.stack[at].next as usize;
            let (nparts, per_part, depth) = {
                let s = &*set_ptr;
                (s.nparts as usize, s.per_part, s.depth as usize)
            };
            while p < nparts {
                let empty = {
                    let s = &*set_ptr;
                    if s.per_part {
                        s.files[p].is_null()
                    } else {
                        s.tail_fn[p] < 0
                    }
                };
                if !empty {
                    break;
                }
                p += 1;
            }
            if p == nparts {
                if at > 0 {
                    let sp = &mut *iter.sp;
                    if let Some(mut child) = sp.open[depth].take() {
                        child.close_files(&mut sp.open_files);
                    }
                } else if iter.consume {
                    let sp = &mut *iter.sp;
                    if !sp.top.file.is_null() {
                        sift_host_buffile_close(sp.top.file);
                        sp.top.file = ptr::null_mut();
                        sp.open_files = sp.open_files.saturating_sub(1);
                    }
                }
                iter.top -= 1;
                continue;
            }
            iter.stack[at].next = (p + 1) as u32;
            match iter.iter_load(set_ptr, p, err) {
                Ok(live) => iter.live = live,
                Err(st) => return st,
            }
            if iter.consume || depth > 0 {
                {
                    let s = &mut *set_ptr;
                    if per_part && !s.files[p].is_null() {
                        sift_host_buffile_close(s.files[p]);
                        s.files[p] = ptr::null_mut();
                        (*iter.sp).open_files = (*iter.sp).open_files.saturating_sub(1);
                    } else if !per_part {
                        s.tail_fn[p] = -1;
                    }
                }
            }
            if iter.live {
                out = &iter.ht;
            }
        }
        *ht_out = out;
        SiftStatus::Ok
    }
}

/// Destroys live HT and bsort state held by `it` (`sift_rs_gspill_iter_close`).
///
/// # Safety
/// `it` must be a valid `RsGroupSpillIter` pointer.
pub unsafe fn gspill_iter_close_inner(it: *mut c_void) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let iter = &mut *it.cast::<RsGroupSpillIter>();
        if iter.live {
            sift_ht_destroy(&mut iter.ht);
            iter.live = false;
        }
        iter.sort_end();
        if !iter.rec_c.p.is_null() {
            sift_host_free(iter.rec_c.p);
            iter.rec_c.p = ptr::null_mut();
        }
    }
}
