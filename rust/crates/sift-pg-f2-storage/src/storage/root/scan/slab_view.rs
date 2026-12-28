use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{err_from_buf, pg_mcxt_delete, pg_rs_call_out};
use crate::f2::storage::root::cache::{CPlanPartList, CSiftPlanSnapshot};
use crate::f2::storage::root::tail::prims::{
    sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_alloc_in_try,
};
use crate::guard::run_ffi;
use crate::host::sift_host_mcxt_register_cb;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use std::collections::HashMap;
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct SlabKey {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    head: u32,
    part_id: u64,
    nrows: u64,
}
sift_pg_base::pg_backend_local! {
    static SLAB_ROWS: RefCell<HashMap<SlabKey, Vec<*mut c_void>>> = RefCell::new(HashMap::new());
}
use crate::storage::root::scan::prims::{
    sift_f2s3_slab_build_part_try, sift_f2s3_slab_flush_part_try, sift_f2s3_slab_free_rb,
    sift_f2s3_slab_gate_reread_try, sift_f2s3_slab_hydrated_try, sift_f2s3_slab_locate_try,
    sift_f2s3_slab_read_try, sift_f2s3_slab_rel_loc, sift_f2s3_slab_tail_head,
    sift_f2s3_slab_visit_keep,
};
#[inline]
fn sift_r3_host_recovery_in_progress() -> bool {
    unsafe { crate::pg::externs::sift_r3_host_recovery_in_progress() }
}
unsafe extern "C" fn forget_slab_rows_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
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
    unsafe {
        sift_f2s3_slab_visit_keep();
        let mut loc = CRelFileLocator::default();
        sift_f2s3_slab_rel_loc(rel, &mut loc);
        let key = SlabKey {
            spc_oid: loc.spc_oid,
            db_oid: loc.db_oid,
            rel_number: loc.rel_number,
            head,
            part_id,
            nrows,
        };
        let raw = Box::into_raw(Box::new((key, rb))).cast::<c_void>();
        let mut eb = SiftErrBuf::default();
        let st = sift_host_mcxt_register_cb(mcxt, forget_slab_rows_cb, raw, &mut eb);
        if st != SiftStatus::Ok {
            drop(Box::from_raw(raw.cast::<(SlabKey, *mut c_void)>()));
            return Err(err_from_buf(st, &eb));
        }
        SLAB_ROWS.with(|m| {
            m.borrow_mut().entry(key).or_default().push(rb);
        });
        Ok(())
    }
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
                let mut ceb = SiftErrBuf::default();
                let (rb, copy_first) = if !kept.is_null() {
                    (kept, true)
                } else {
                    let st = sift_f2s3_slab_gate_reread_try(&mut ceb);
                    sift_pg_base::pg::error::check_status(st, &ceb)?;
                    let mut rb_ptr = ptr::null_mut();
                    let mut nrows: c_int = 0;
                    let st =
                        sift_f2s3_slab_read_try(crate::storage::root::scan::slab::SlabReadRsArgs {
                            rel,
                            store,
                            part_id: u64::from(part_id),
                            head: dr.header_blk,
                            limit: dr.nrows as i32,
                            tid: 0,
                            rb_out: &mut rb_ptr,
                            nrows_out: &mut nrows,
                            err: &mut ceb,
                        });
                    sift_pg_base::pg::error::check_status(st, &ceb)?;
                    (rb_ptr, false)
                };
                let mut made: CSiftPartDesc = FromZeros::new_zeroed();
                let mut part = ptr::null_mut();
                let st = sift_f2s3_slab_build_part_try(
                    crate::storage::root::scan::slab::SlabBuildPartRsArgs {
                        rel,
                        store,
                        part_id: u64::from(part_id),
                        rb_in: rb,
                        copy_first,
                        d_out: &mut made,
                        part_out: &mut part,
                        err: &mut ceb,
                    },
                );
                sift_pg_base::pg::error::check_status(st, &ceb)?;
                if part.is_null() {
                    return Err(SiftError::new(sift_host::SiftErrorKind::Serialization {
                        msg: format!("the micro-slab of partition {part_id} is gone"),
                    }));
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
    unsafe {
        let caller = sift_f2s3_chk_mcxt_switch(mcxt);
        let mut rb = ptr::null_mut();
        let mut nrows: c_int = 0;
        let mut eb = SiftErrBuf::default();
        let st = sift_f2s3_slab_read_try(crate::storage::root::scan::slab::SlabReadRsArgs {
            rel,
            store,
            part_id: e.part_id,
            head: l0_head,
            limit: -1,
            tid: 0,
            rb_out: &mut rb,
            nrows_out: &mut nrows,
            err: &mut eb,
        });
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
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let old = sift_f2s3_chk_mcxt_switch(scratch);
        let mut part = ptr::null_mut();
        let st =
            sift_f2s3_slab_build_part_try(crate::storage::root::scan::slab::SlabBuildPartRsArgs {
                rel,
                store,
                part_id: e.part_id,
                rb_in: rb,
                copy_first: true,
                d_out: d,
                part_out: &mut part,
                err: &mut eb,
            });
        sift_f2s3_chk_mcxt_switch(old);
        pg_mcxt_delete(scratch);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        keep_rows(rel, e.part_id, l0_head, nrows as u64, rb, mcxt)?;
        d.header_blk = l0_head;
        d.ext_flags |= SIFT_PART_EXT_SLAB;
        Ok(true)
    }
}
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
    unsafe {
        let mut eb = SiftErrBuf::default();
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
            sift_pg_base::pg::error::check_status(st, &eb)?;
        }
        let sr = &*snap;
        let npart = usize::try_from(sr.npartitions).unwrap_or(0);
        let mut view: *mut CSiftPlanSnapshot = ptr::null_mut();
        for i in 0..npart {
            let l0_head = sift_f2s3_slab_tail_head(snap, i as i32);
            if l0_head == INVALID_BLOCK_NUMBER {
                continue;
            }
            let mut d: CSiftPartDesc = FromZeros::new_zeroed();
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
    unsafe {
        let mut ceb = SiftErrBuf::default();
        let mut snap = ptr::null();
        let st = sift_f2s3_slab_hydrated_try(rel, mcxt, match_fn, arg, true, &mut snap, &mut ceb);
        sift_pg_base::pg::error::check_status(st, &ceb)?;
        let caller = sift_f2s3_chk_mcxt_switch(mcxt);
        let vres = slab_view_impl(rel, store, snap, mcxt);
        sift_f2s3_chk_mcxt_switch(caller);
        vres
    }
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
pub unsafe extern "C" fn sift_f2_parallel_view(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe {
        if sift_r3_host_recovery_in_progress() {
            return sift_f2_view(rel, store, mcxt);
        }
        pg_rs_call_out(rel, ptr::null(), |out, eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::default();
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
                sift_pg_base::pg::error::check_status(st, &ceb)?;
                let npart = usize::try_from((*snap).npartitions).unwrap_or(0);
                let (mut saw_slab, mut unflushed) = (false, false);
                for i in 0..npart {
                    if sift_f2s3_slab_tail_head(snap, i as i32) != INVALID_BLOCK_NUMBER {
                        saw_slab = true;
                        let mut ok = false;
                        let st = sift_f2s3_slab_flush_part_try(
                            rel,
                            store,
                            (*snap).partitions.add(i),
                            &mut ok,
                            &mut ceb,
                        );
                        sift_pg_base::pg::error::check_status(st, &ceb)?;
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
                    sift_pg_base::pg::error::check_status(st, &ceb)?;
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
