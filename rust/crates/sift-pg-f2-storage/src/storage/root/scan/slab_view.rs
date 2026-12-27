//! Format 2 standby in-memory L0 micro-slab views (replaces `src/host_pg/f2_root_pg_slab_view.c`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use std::collections::HashMap;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{err_from_buf, pg_mcxt_delete, pg_rs_call_out};
use crate::f2::storage::root::cache::{CPlanPartList, CSiftPlanSnapshot};
use crate::f2::storage::root::tail::prims::{
    sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_alloc_in_try,
};
use crate::guard::run_ffi;
use crate::host::sift_host_mcxt_register_cb;

use sift_abi::format::SIFT_PART_EXT_SLAB;

#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct SlabKey {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    head: u32,
    part_id: u64,
    nrows: u64,
}

thread_local! {
    static SLAB_ROWS: RefCell<HashMap<SlabKey, Vec<*mut c_void>>> = RefCell::new(HashMap::new());
}

use crate::storage::root::scan::prims::sift_f2s3_slab_build_part_try;
use crate::storage::root::scan::prims::sift_f2s3_slab_flush_part_try;
use crate::storage::root::scan::prims::sift_f2s3_slab_free_rb;
use crate::storage::root::scan::prims::sift_f2s3_slab_gate_reread_try;
use crate::storage::root::scan::prims::sift_f2s3_slab_hydrated_try;
use crate::storage::root::scan::prims::sift_f2s3_slab_locate_try;
use crate::storage::root::scan::prims::sift_f2s3_slab_read_try;
use crate::storage::root::scan::prims::sift_f2s3_slab_rel_loc;
use crate::storage::root::scan::prims::sift_f2s3_slab_tail_head;
use crate::storage::root::scan::prims::sift_f2s3_slab_visit_keep;

#[inline]
fn sift_r3_host_recovery_in_progress() -> bool {
    unsafe { crate::pg::externs::sift_r3_host_recovery_in_progress() }
}

unsafe extern "C" fn forget_slab_rows_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` was allocated via `Box::into_raw` in `keep_rows`.
    let entry = unsafe { Box::from_raw(arg.cast::<(SlabKey, *mut c_void)>()) };
    let (key, rb) = *entry;
    SLAB_ROWS.with(|m| {
        let mut map = m.borrow_mut();
        if let Some(v) = map.get_mut(&key) {
            if let Some(pos) = v.iter().rposition(|&p| p == rb) {
                v.remove(pos);
            }
            if v.is_empty() {
                map.remove(&key);
            }
        }
    });
}

unsafe fn keep_rows(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    nrows: u64,
    rb: *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    unsafe { sift_f2s3_slab_visit_keep() };
    let mut loc = CRelFileLocator::default();
    unsafe { sift_f2s3_slab_rel_loc(rel, &mut loc) };
    let key = SlabKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
        head,
        part_id,
        nrows,
    };
    let raw = Box::into_raw(Box::new((key, rb))).cast::<c_void>();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_host_mcxt_register_cb(mcxt, forget_slab_rows_cb, raw, &mut eb) };
    if st != SiftStatus::Ok {
        unsafe { drop(Box::from_raw(raw.cast::<(SlabKey, *mut c_void)>())) };
        return Err(err_from_buf(st, &eb));
    }
    SLAB_ROWS.with(|m| {
        m.borrow_mut().entry(key).or_default().push(rb);
    });
    Ok(())
}

unsafe fn kept_rows(rel: *mut HostRel, d: &CSiftPartDesc, part_id: u64) -> *mut c_void {
    let mut loc = CRelFileLocator::default();
    unsafe { sift_f2s3_slab_rel_loc(rel, &mut loc) };
    let key = SlabKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
        head: d.header_blk,
        part_id,
        nrows: d.nrows,
    };
    SLAB_ROWS.with(|m| {
        m.borrow()
            .get(&key)
            .and_then(|v| v.last().copied())
            .unwrap_or(ptr::null_mut())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slab_part(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> *mut CSiftPart {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            run_ffi(eb, || {
                let dr = &*d;
                let kept = kept_rows(rel, dr, u64::from(part_id));
                let mut ceb = SiftErrBuf::zeroed();
                let (rb, copy_first) = if !kept.is_null() {
                    (kept, true)
                } else {
                    let st = sift_f2s3_slab_gate_reread_try(&mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    let mut rb_ptr = ptr::null_mut();
                    let mut nrows: c_int = 0;
                    let st = sift_f2s3_slab_read_try(
                        rel,
                        store,
                        u64::from(part_id),
                        dr.header_blk,
                        dr.nrows as c_int,
                        0,
                        &mut rb_ptr,
                        &mut nrows,
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    (rb_ptr, false)
                };
                let mut made: CSiftPartDesc = zeroed();
                let mut part = ptr::null_mut();
                let st = sift_f2s3_slab_build_part_try(
                    rel,
                    store,
                    u64::from(part_id),
                    rb,
                    copy_first,
                    &mut made,
                    &mut part,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                if part.is_null() {
                    return Err(SiftError::Serialization {
                        msg: format!("the micro-slab of partition {part_id} is gone"),
                    });
                }
                *out = part;
                Ok(())
            })
        })
    }
}

unsafe fn slab_desc_read_impl(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    d: &mut CSiftPartDesc,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let caller = sift_f2s3_chk_mcxt_switch(mcxt);
        let mut rb = ptr::null_mut();
        let mut nrows: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2s3_slab_read_try(
            rel, store, e.part_id, l0_head, -1, 0, &mut rb, &mut nrows, &mut eb,
        );
        if st != SiftStatus::Ok {
            sift_f2s3_chk_mcxt_switch(caller);
            return Err(err_from_buf(st, &eb));
        }
        if nrows == 0 {
            sift_f2s3_chk_mcxt_switch(caller);
            sift_f2s3_slab_free_rb(rb);

            return Ok(false);
        }
        sift_f2s3_chk_mcxt_switch(caller);
        let mut scratch = ptr::null_mut();
        let st =
            sift_f2s3_chk_mcxt_create_try(c"sift f2 slab view".as_ptr(), &mut scratch, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let old = sift_f2s3_chk_mcxt_switch(scratch);
        let mut part = ptr::null_mut();
        let st =
            sift_f2s3_slab_build_part_try(rel, store, e.part_id, rb, true, d, &mut part, &mut eb);

        sift_f2s3_chk_mcxt_switch(old);
        pg_mcxt_delete(scratch);

        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        keep_rows(rel, e.part_id, l0_head, nrows as u64, rb, mcxt)?;
        d.header_blk = l0_head;
        d.ext_flags |= SIFT_PART_EXT_SLAB;
        Ok(true)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slab_desc_read(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    d: *mut CSiftPartDesc,
    mcxt: *mut sift_abi::HostMemCtx,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                *out = slab_desc_read_impl(rel, store, &*e, l0_head, &mut *d, mcxt)?;
                Ok(())
            })
        })
    }
}

pub unsafe fn sift_f2_slab_locate_tid(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    tid: u64,
    loc: *mut c_void,
) -> bool {
    if l0_head == INVALID_BLOCK_NUMBER {
        return false;
    }
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |out| {
            sift_f2s3_slab_locate_try(rel, store, e, l0_head, tid, loc, out)
        })
    }
}

unsafe fn slab_view_impl(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    mut snap: *const CSiftPlanSnapshot,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        if (*snap).tails.is_null() {
            let st = sift_f2s3_slab_hydrated_try(
                rel,
                mcxt,
                ptr::null(),
                ptr::null_mut(),
                false,
                &mut snap,
                &mut eb,
            );
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        let sr = &*snap;
        let npart = usize::try_from(sr.npartitions).unwrap_or(0);
        let mut view: *mut CSiftPlanSnapshot = ptr::null_mut();
        for i in 0..npart {
            let l0_head = sift_f2s3_slab_tail_head(snap, i as c_int);
            if l0_head == INVALID_BLOCK_NUMBER {
                continue;
            }
            let mut d: CSiftPartDesc = zeroed();
            let ent = &*sr.partitions.add(i);
            if !slab_desc_read_impl(rel, store, ent, l0_head, &mut d, mcxt)? {
                continue;
            }
            if view.is_null() {
                let mut vp = ptr::null_mut();

                sift_f2s3_tail_mcxt_alloc_in_try(
                    mcxt,
                    size_of::<CSiftPlanSnapshot>(),
                    false,
                    &mut vp,
                )?;
                view = vp.cast::<CSiftPlanSnapshot>();
                *view = *sr;
                let mut plp = ptr::null_mut();

                sift_f2s3_tail_mcxt_alloc_in_try(
                    mcxt,
                    npart.max(1) * size_of::<CPlanPartList>(),
                    false,
                    &mut plp,
                )?;

                ptr::copy_nonoverlapping(sr.partlists, plp.cast::<CPlanPartList>(), npart);
                (*view).fingerprinted = false;
                (*view).partlists = plp.cast();
                (*view).slabs_in_memory = true;
            }
            let list = &mut *(*view).partlists.add(i);
            let old_n = usize::try_from(list.nparts).unwrap_or(0);
            let mut pp = ptr::null_mut();

            sift_f2s3_tail_mcxt_alloc_in_try(
                mcxt,
                (old_n + 1) * size_of::<CSiftPartDesc>(),
                false,
                &mut pp,
            )?;
            let parts = pp.cast::<CSiftPartDesc>();

            if old_n > 0 {
                ptr::copy_nonoverlapping(list.parts, parts, old_n);
            }
            *parts.add(old_n) = d;
            list.parts = parts;
            list.nparts += 1;
        }
        Ok(if !view.is_null() { view } else { snap })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slab_view(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    snap: *const CSiftPlanSnapshot,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe {
        pg_rs_call_out(rel, snap, |out, eb| {
            run_ffi(eb, || {
                *out = slab_view_impl(rel, store, snap, mcxt)?;
                Ok(())
            })
        })
    }
}

pub unsafe fn view_matching_res(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    match_fn: *const c_void,
    arg: *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    let mut ceb = SiftErrBuf::zeroed();
    let mut snap = ptr::null();
    let st =
        unsafe { sift_f2s3_slab_hydrated_try(rel, mcxt, match_fn, arg, true, &mut snap, &mut ceb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &ceb));
    }
    let caller = unsafe { sift_f2s3_chk_mcxt_switch(mcxt) };
    let vres = unsafe { slab_view_impl(rel, store, snap, mcxt) };
    unsafe { sift_f2s3_chk_mcxt_switch(caller) };
    vres
}

pub unsafe fn sift_f2_view_matching(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    match_fn: *const c_void,
    arg: *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            run_ffi(eb, || {
                *out = view_matching_res(rel, store, match_fn, arg, mcxt)?;
                Ok(())
            })
        })
    }
}

pub unsafe fn sift_f2_view(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe { sift_f2_view_matching(rel, store, ptr::null(), ptr::null_mut(), mcxt) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_parallel_view(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    if sift_r3_host_recovery_in_progress() {
        return unsafe { sift_f2_view(rel, store, mcxt) };
    }
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let mut snap = ptr::null();
                let st = sift_f2s3_slab_hydrated_try(
                    rel,
                    mcxt,
                    ptr::null(),
                    ptr::null_mut(),
                    true,
                    &mut snap,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let npart = usize::try_from((*snap).npartitions).unwrap_or(0);
                let mut saw_slab = false;
                let mut unflushed = false;
                for i in 0..npart {
                    if sift_f2s3_slab_tail_head(snap, i as c_int) != INVALID_BLOCK_NUMBER {
                        saw_slab = true;
                        let mut ok = false;
                        let st = sift_f2s3_slab_flush_part_try(
                            rel,
                            store,
                            (*snap).partitions.add(i),
                            &mut ok,
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                        if !ok {
                            unflushed = true;
                        }
                    }
                }
                if unflushed || saw_slab {
                    let mut snap2 = ptr::null();
                    let st = sift_f2s3_slab_hydrated_try(
                        rel,
                        mcxt,
                        ptr::null(),
                        ptr::null_mut(),
                        false,
                        &mut snap2,
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    *out = if unflushed {
                        slab_view_impl(rel, store, snap2, mcxt)?
                    } else {
                        snap2
                    };
                } else {
                    *out = snap;
                }
                Ok(())
            })
        })
    }
}
