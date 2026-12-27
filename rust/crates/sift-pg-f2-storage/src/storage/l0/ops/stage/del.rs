use crate::f2::storage::common::{
    corrupt_err, err_from_buf, raw_slice, raw_slice_mut, scope_free, status_from_eb,
};
use crate::f2::storage::l0::ops::{
    sift_r3_l0_phase_visit, sift_stage_peek, sift_vis_deleted, st_cx, st_del_htab_cap_mut,
    st_del_htab_slot, st_dels, st_dels_disordered_mut, st_ndels_mut,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostRel, HostTransactionStage, SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_stage_algo::{
    del_htab_cap, del_htab_find, del_htab_insert, del_htab_rebuild, del_htab_remove,
};
use sift_host::SiftError;
fn index_deletes(st: *mut HostTransactionStage) {
    unsafe {
        sift_r3_l0_phase_visit(0);
        let cap = *st_del_htab_cap_mut(st) as usize;
        let ndels = (*st_ndels_mut(st)).max(0) as usize;
        let htab = raw_slice_mut(*st_del_htab_slot(st), cap);
        let dels = raw_slice(st_dels(st), ndels);
        del_htab_rebuild(htab, dels.len(), |i| dels[i].tid);
    }
}
fn del_row(st: *const HostTransactionStage, tid: u64) -> c_int {
    if st.is_null() {
        return -1;
    }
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
fn del_index_remove(st: *mut HostTransactionStage, row: c_int) -> Result<(), SiftError> {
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
pub(crate) fn stage_del_index_reset_impl(st: *mut HostTransactionStage) -> Result<(), SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(1);
        let ndels = (*st_ndels_mut(st)).max(0) as u32;
        let cap = del_htab_cap(ndels);
        let cur_cap = *st_del_htab_cap_mut(st);
        let slot = st_del_htab_slot(st);
        if !(*slot).is_null() && cur_cap != cap {
            scope_free(*slot);
            *slot = ptr::null_mut();
        }
        if (*slot).is_null() {
            let mut eb = SiftErrBuf::default();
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
pub unsafe fn sift_stage_del_index_add(st: *mut HostTransactionStage, i: c_int) {
    unsafe {
        let cap = *st_del_htab_cap_mut(st) as usize;
        let htab = raw_slice_mut(*st_del_htab_slot(st), cap);
        let tid = (*st_dels(st).add(i as usize)).tid;
        del_htab_insert(htab, i as usize, tid);
    }
}
pub unsafe fn sift_stage_find_delete(
    rel: *mut HostRel,
    tid: u64,
    xmax: *mut u32,
    cmax: *mut u32,
    has_succ: *mut bool,
    succ: *mut u64,
) -> bool {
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
pub unsafe fn sift_stage_delete_sub(st: *const HostTransactionStage, tid: u64) -> u32 {
    let i = del_row(st, tid);
    if i < 0 {
        0
    } else {
        unsafe { (*st_dels(st).add(i as usize)).subxid }
    }
}
pub unsafe fn sift_r3_stage_del_index_reset(
    st: *mut HostTransactionStage,
) -> Result<(), sift_host::SiftError> {
    stage_del_index_reset_impl(st)
}
pub unsafe fn sift_r3_stage_del_end_sub(
    st: *mut HostTransactionStage,
    sub: u32,
    parent: u32,
) -> Result<(), SiftError> {
    unsafe {
        let (disordered, ndels_init) = (
            *st_dels_disordered_mut(st),
            (*st_ndels_mut(st)).max(0) as usize,
        );
        if !disordered {
            let mut i = (ndels_init as c_int) - 1;
            while i >= 0 {
                let cur_sub = (*st_dels(st).add(i as usize)).subxid;
                if cur_sub != sub {
                    break;
                }
                if parent != 0 {
                    (*st_dels(st).add(i as usize)).subxid = parent;
                } else {
                    del_index_remove(st, i)?;
                    *st_ndels_mut(st) -= 1;
                }
                i -= 1;
            }
            return Ok(());
        }
        let kept = {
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
    }
}
pub unsafe fn sift_r3_stage_del_stream(
    st: *mut HostTransactionStage,
    snap: *mut sift_abi::HostSnap,
    mut emit: impl FnMut(&mut [u64]) -> Result<(), SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ndels = {
            sift_r3_l0_phase_visit(2);
            if st.is_null() || *st_ndels_mut(st) == 0 {
                return Ok(());
            }
            let n = (*st_ndels_mut(st)).max(0) as usize;
            let dels = raw_slice_mut(st_dels(st), n);
            sift_host::sort::sort_by_key(&mut dels[..], |d| d.tid);
            *st_dels_disordered_mut(st) = true;
            n
        };
        index_deletes(st);
        let dels = raw_slice(st_dels(st), ndels);
        let mut ids = [0u64; 128];
        let mut n = 0usize;
        for d in dels {
            if !sift_vis_deleted(d.xmax, d.cmax, snap) {
                continue;
            }
            if n == ids.len() {
                emit(&mut ids[..n])?;
                n = 0;
            }
            ids[n] = d.tid;
            n += 1;
        }
        if n > 0 {
            emit(&mut ids[..n])?;
        }
        Ok(())
    }
}
