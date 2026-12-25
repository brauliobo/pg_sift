//! Live C-ABI cutover replacing `src/col/f2/l0/stage_del.c`, backed by safe
//! `sift_f2_l0::l0_stage_algo`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_stage_algo::{
    del_htab_cap, del_htab_find, del_htab_insert, del_htab_rebuild, del_htab_remove,
};
use sift_host::SiftError;

use crate::r3_f2_gp_ffi::l0_ffi::{
    sift_r3_l0_call_del_emit_try, sift_r3_l0_phase_visit, sift_stage_peek, sift_vis_deleted, st_cx,
    st_del_htab_cap_mut, st_del_htab_slot, st_dels, st_dels_disordered_mut, st_ndels_mut,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::{
    corrupt_err, err_from_buf, raw_slice, raw_slice_mut, scope_free, status_from_eb,
};

fn index_deletes(st: *mut c_void) {
    // SAFETY: valid `st` holds `del_htab` of `cap` slots and `dels` of `ndels` records.
    unsafe {
        sift_r3_l0_phase_visit(0);
        let cap = *st_del_htab_cap_mut(st) as usize;
        let ndels = (*st_ndels_mut(st)).max(0) as usize;
        let htab = raw_slice_mut(*st_del_htab_slot(st), cap);
        let dels = raw_slice(st_dels(st), ndels);
        del_htab_rebuild(htab, dels.len(), |i| dels[i].tid);
    }
}

fn del_row(st: *const c_void, tid: u64) -> c_int {
    if st.is_null() {
        return -1;
    }
    // SAFETY: valid non-null `st` holds `del_htab` of `cap` slots and `dels` of `ndels` records.
    unsafe {
        let ndels = (*st_ndels_mut(st.cast_mut())).max(0) as usize;
        if ndels == 0 {
            return -1;
        }
        let cap = *st_del_htab_cap_mut(st.cast_mut()) as usize;
        let htab = raw_slice(*st_del_htab_slot(st.cast_mut()), cap);
        let dels = raw_slice(st_dels(st), ndels);
        del_htab_find(htab, tid, |idx| dels[idx].tid)
    }
}

fn del_index_remove(st: *mut c_void, row: c_int) -> Result<(), SiftError> {
    // SAFETY: valid `st` holds `del_htab` and `dels` covering `row`.
    let removed = unsafe {
        let cap = *st_del_htab_cap_mut(st) as usize;
        let ndels = (*st_ndels_mut(st)).max(0) as usize;
        let htab = raw_slice_mut(*st_del_htab_slot(st), cap);
        let dels = raw_slice(st_dels(st), ndels);
        del_htab_remove(htab, row as usize, |idx| dels[idx].tid)
    };
    if !removed {
        return Err(corrupt_err(format!(
            "sift: the index of the staged deletes does not name delete {row}"
        )));
    }
    Ok(())
}

pub(crate) fn stage_del_index_reset_impl(st: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: reads `ndels` and reallocates `del_htab` in `st_cx(st)` when capacity changes.
    unsafe {
        sift_r3_l0_phase_visit(1);
        let ndels = (*st_ndels_mut(st)).max(0) as u32;
        let cap = del_htab_cap(ndels);
        let cur_cap = *st_del_htab_cap_mut(st);
        let slot = st_del_htab_slot(st);
        if !(*slot).is_null() && cur_cap != cap {
            scope_free((*slot).cast());
            *slot = ptr::null_mut();
        }
        if (*slot).is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let p = sift_r3_rb_alloc(st_cx(st), (cap as usize) * 4, false, false, &mut eb)
                .cast::<u32>();
            if p.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            *slot = p;
        }
        *st_del_htab_cap_mut(st) = cap;
    }
    index_deletes(st);
    Ok(())
}

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_del_index_add(st: *mut c_void, i: c_int) {
    // SAFETY: `st` has valid `del_htab` and `dels` containing index `i`.
    unsafe {
        let cap = *st_del_htab_cap_mut(st) as usize;
        let htab = raw_slice_mut(*st_del_htab_slot(st), cap);
        let tid = (*st_dels(st).add(i as usize)).tid;
        del_htab_insert(htab, i as usize, tid);
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_find_delete(
    rel: *mut c_void,
    tid: u64,
    xmax: *mut u32,
    cmax: *mut u32,
    has_succ: *mut bool,
    succ: *mut u64,
) -> bool {
    // SAFETY: peeks stage for `rel` and reads delete record if found.
    unsafe {
        let st = sift_stage_peek(rel);
        let i = del_row(st, tid);
        if i < 0 {
            return false;
        }
        let d = &*st_dels(st).add(i as usize);
        *xmax = d.xmax;
        *cmax = d.cmax;
        *has_succ = d.is_update;
        *succ = d.succ_tid;
        true
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_delete_sub(st: *const c_void, tid: u64) -> u32 {
    let i = del_row(st, tid);
    if i < 0 {
        0
    } else {
        // SAFETY: `i` is a valid index in `st_dels(st)`.
        unsafe { (*st_dels(st).add(i as usize)).subxid }
    }
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_del_index_reset(
    st: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, { stage_del_index_reset_impl(st) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_del_end_sub(
    st: *mut c_void,
    sub: u32,
    parent: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: reads `dels`, `ndels`, and `disordered` from valid `st`.
        let (disordered, ndels_init) = unsafe {
            (
                *st_dels_disordered_mut(st),
                (*st_ndels_mut(st)).max(0) as usize,
            )
        };
        if !disordered {
            let mut i = (ndels_init as c_int) - 1;
            while i >= 0 {
                // SAFETY: `i < ndels_init` is within `st_dels(st)`.
                let cur_sub = unsafe { (*st_dels(st).add(i as usize)).subxid };
                if cur_sub != sub {
                    break;
                }
                if parent != 0 {
                    // SAFETY: updates `subxid` in place.
                    unsafe { (*st_dels(st).add(i as usize)).subxid = parent };
                } else {
                    del_index_remove(st, i)?;
                    // SAFETY: decrements `ndels` after removing tail entry.
                    unsafe { *st_ndels_mut(st) -= 1 };
                }
                i -= 1;
            }
            return Ok(());
        }
        // SAFETY: compacts `dels` slice in place and records new `ndels`.
        let kept = unsafe {
            let dels = raw_slice_mut(st_dels(st), ndels_init);
            let mut k = 0usize;
            for i in 0..dels.len() {
                let mut d = dels[i];
                if d.subxid != sub || parent != 0 {
                    if d.subxid == sub {
                        d.subxid = parent;
                    }
                    dels[k] = d;
                    k += 1;
                }
            }
            if k < dels.len() {
                *st_ndels_mut(st) = k as c_int;
            }
            k
        };
        if kept < ndels_init {
            stage_del_index_reset_impl(st)?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_del_stream(
    st: *mut c_void,
    snap: *mut c_void,
    emit: unsafe extern "C" fn(*mut c_void, *mut u64, c_int),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: records phase visit and sorts `dels` slice by `tid`.
        let ndels = unsafe {
            sift_r3_l0_phase_visit(2);
            if st.is_null() || *st_ndels_mut(st) == 0 {
                return Ok(());
            }
            let n = (*st_ndels_mut(st)).max(0) as usize;
            let dels = raw_slice_mut(st_dels(st), n);
            dels.sort_by_key(|d| d.tid);
            *st_dels_disordered_mut(st) = true;
            n
        };
        index_deletes(st);

        // SAFETY: `dels` slice holds `ndels` sorted records; emits visible deletes in batches.
        let dels = unsafe { raw_slice(st_dels(st), ndels) };
        let mut ids = [0u64; 128];
        let mut n = 0usize;
        for d in dels {
            // SAFETY: checks MVCC delete visibility via host helper.
            if !unsafe { sift_vis_deleted(d.xmax, d.cmax, snap) } {
                continue;
            }
            if n == ids.len() {
                crate::guard::host_try(|eb| {
                    // SAFETY: invokes host-guarded emit callback on `ids[..n]`.
                    unsafe {
                        sift_r3_l0_call_del_emit_try(emit, arg, ids.as_mut_ptr(), n as c_int, eb)
                    }
                })?;
                n = 0;
            }
            ids[n] = d.tid;
            n += 1;
        }
        if n > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: invokes host-guarded emit callback on remaining `ids[..n]`.
                unsafe { sift_r3_l0_call_del_emit_try(emit, arg, ids.as_mut_ptr(), n as c_int, eb) }
            })?;
        }
        Ok(())
    })
}
