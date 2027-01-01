use super::HostCallback;
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::l0::ops::stage::flush_rows::ScratchTopCx;
use crate::f2::storage::root::cache::{CPlanPartList, CSiftPlanSnapshot};
use crate::f2::storage::root::scan::locate::CSiftF2Loc;
use crate::f2::storage::root::tail::prims::sift_f2s3_tail_mcxt_alloc_in_try;
use crate::guard::run_ffi;
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::rows::Rows;
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::rc::Rc;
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
    static SLAB_ROWS: RefCell<HashMap<SlabKey, Vec<Rc<Rows>>>> = RefCell::new(HashMap::new());
}
use crate::pg::externs::sift_r3_host_recovery_in_progress;
use crate::storage::root::scan::prims::{
    sift_f2s3_slab_flush_part_try, sift_f2s3_slab_gate_reread_try, sift_f2s3_slab_hydrated_try,
    sift_f2s3_slab_locate_try, sift_f2s3_slab_rel_loc, sift_f2s3_slab_tail_head, sift_f2s3_slab_visit_keep,
};
use crate::storage::root::scan::slab::{slab_error, slab_part, slab_visible_rows};
/// Rows that stay until the memory context which owns this is reset.
struct KeptRows {
    key: SlabKey,
    rows: Rc<Rows>,
}
impl Drop for KeptRows {
    fn drop(&mut self) {
        SLAB_ROWS.with(|kept| {
            let mut kept = kept.borrow_mut();
            if let Entry::Occupied(mut of_slab) = kept.entry(self.key) {
                if let Some(at) = of_slab.get().iter().rposition(|rows| Rc::ptr_eq(rows, &self.rows)) {
                    of_slab.get_mut().remove(at);
                }
                if of_slab.get().is_empty() {
                    of_slab.remove();
                }
            }
        });
    }
}
fn slab_key(rel: &HostRel, part_id: u64, head: u32, nrows: u64) -> SlabKey {
    let mut loc = CRelFileLocator::default();
    // SAFETY: the caller has the relation open.
    sift_f2s3_slab_rel_loc(rel, &mut loc);
    SlabKey { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number, head, part_id, nrows }
}
unsafe fn keep_rows(key: SlabKey, rows: Rows, mcxt: McxtRef<'_>) -> Result<(), SiftError> {
    let rows = Rc::new(rows);
    // SAFETY: the caller gives a live memory context.
    unsafe {
        sift_f2s3_slab_visit_keep();
        pg_own_box(mcxt.as_ptr(), KeptRows { key, rows: Rc::clone(&rows) })?;
    }
    SLAB_ROWS.with(|kept| kept.borrow_mut().entry(key).or_default().push(rows));
    Ok(())
}
fn kept_rows(key: &SlabKey) -> Option<Rc<Rows>> {
    SLAB_ROWS.with(|kept| kept.borrow().get(key).and_then(|rows| rows.last().cloned()))
}
pub unsafe extern "C" fn sift_f2_slab_part(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> *mut CSiftPart {
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |part| {
            let (rel_ref, store_ref, desc, part_id) = (&*rel, &*store, &*d, u64::from(part_id));
            let rows = match kept_rows(&slab_key(rel_ref, part_id, desc.header_blk, desc.nrows)) {
                Some(rows) => rows,
                None => {
                    sift_pg_base::host_result!(sift_f2s3_slab_gate_reread_try())?;
                    Rc::new(slab_visible_rows(rel_ref, store_ref, part_id, desc.header_blk, Some(desc.nrows))?)
                }
            };
            if rows.is_empty() {
                return Err(slab_error("is gone", part_id));
            }
            *part = slab_part(rel_ref, store_ref, part_id, &rows)?.0;
            Ok(())
        })
    }
}
unsafe fn slab_desc_read_impl(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    d: &mut CSiftPartDesc,
    mcxt: McxtRef<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let rows = slab_visible_rows(rel, store, e.part_id, l0_head, None)?;
        if rows.is_empty() {
            return Ok(false);
        }
        let _scratch = ScratchTopCx::enter(ptr::null_mut(), c"sift f2 slab view".as_ptr())?;
        *d = slab_part(rel, store, e.part_id, &rows)?.1;
        keep_rows(slab_key(rel, e.part_id, l0_head, rows.len() as u64), rows, mcxt)?;
        d.header_blk = l0_head;
        d.ext_flags |= SIFT_PART_EXT_SLAB;
        Ok(true)
    }
}
pub unsafe fn sift_f2_slab_desc_read(
    rel: &HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    d: *mut CSiftPartDesc,
    mcxt: *mut sift_abi::HostMemCtx,
) -> bool {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), false, |out, eb| {
            run_ffi(eb, || {
                *out = slab_desc_read_impl(rel, &*store, &*e, l0_head, &mut *d, McxtRef::from_raw(mcxt))?;
                Ok(())
            })
        })
    }
}
pub unsafe fn sift_f2_slab_locate_tid(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    tid: u64,
    loc: &mut CSiftF2Loc,
) -> bool {
    if l0_head == INVALID_BLOCK_NUMBER {
        return false;
    }
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), false, |out| {
            *out = sift_f2s3_slab_locate_try(rel, store, e, l0_head, tid, loc)?;
            Ok(())
        })
    }
}
unsafe fn slab_view_impl(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    snap_in: &CSiftPlanSnapshot,
    mcxt: McxtRef<'_>,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    unsafe {
        let snap = if snap_in.tails.is_null() {
            sift_f2s3_slab_hydrated_try(rel, mcxt, HostCallback::default(), false)?
        } else {
            ptr::from_ref(snap_in)
        };
        let sr = &*snap;
        let npart = usize::try_from(sr.npartitions).unwrap_or(0);
        let mut view: *mut CSiftPlanSnapshot = ptr::null_mut();
        for i in 0..npart {
            let l0_head = sift_f2s3_slab_tail_head(sr, i as i32);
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
                sift_f2s3_tail_mcxt_alloc_in_try(mcxt.as_ptr(), size_of::<CSiftPlanSnapshot>(), false, &mut vp)?;
                view = vp.cast::<CSiftPlanSnapshot>();
                *view = *sr;
                let mut plp = ptr::null_mut();
                sift_f2s3_tail_mcxt_alloc_in_try(
                    mcxt.as_ptr(),
                    npart.max(1) * size_of::<CPlanPartList>(),
                    false,
                    &mut plp,
                )?;
                sift_pg_base::guard::copy_opt(sr.raw_partlists(), plp.cast::<CPlanPartList>(), npart);
                (*view).fingerprinted = false;
                (*view).set_raw_partlists(plp.cast());
                (*view).slabs_in_memory = true;
            }
            let list = &mut *(*view).raw_partlists().add(i);
            let old_n = usize::try_from(list.nparts).unwrap_or(0);
            let mut pp = ptr::null_mut();
            sift_f2s3_tail_mcxt_alloc_in_try(mcxt.as_ptr(), (old_n + 1) * size_of::<CSiftPartDesc>(), false, &mut pp)?;
            let parts = pp.cast::<CSiftPartDesc>();
            let mut at = 0;
            let _ = sr.visit_parts(rel, i, |part| {
                parts.add(at).write(*part);
                at += 1;
                core::ops::ControlFlow::Continue::<()>(())
            })?;
            *parts.add(old_n) = d;
            list.parts = parts;
            list.nparts += 1;
        }
        Ok(if !view.is_null() { view } else { snap })
    }
}
pub unsafe fn sift_f2_slab_view(
    rel: &HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    snap: *const CSiftPlanSnapshot,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), snap, |out, eb| {
            run_ffi(eb, || {
                *out = slab_view_impl(rel, &*store, &*snap, McxtRef::from_raw(mcxt))?;
                Ok(())
            })
        })
    }
}
pub unsafe fn view_matching_res(
    rel: &HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    match_fn: *const c_void,
    arg: *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    unsafe {
        let mcxt_ref = McxtRef::from_raw(mcxt);
        let snap = sift_f2s3_slab_hydrated_try(rel, mcxt_ref, HostCallback::from_raw(match_fn, arg), true)?;
        let _mcxt_caller = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let vres = slab_view_impl(rel, &*store, &*snap, mcxt_ref);
        drop(_mcxt_caller);
        vres
    }
}
pub unsafe fn sift_f2_view_matching(
    rel: &HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    match_fn: *const c_void,
    arg: *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), ptr::null(), |out, eb| {
            run_ffi(eb, || {
                *out = view_matching_res(rel, store, match_fn, arg, mcxt)?;
                Ok(())
            })
        })
    }
}
pub unsafe fn sift_f2_view(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    mcxt: McxtRef<'_>,
) -> *const CSiftPlanSnapshot {
    unsafe { sift_f2_view_matching(rel, ptr::from_ref(store), ptr::null(), ptr::null_mut(), mcxt.as_ptr()) }
}
pub unsafe fn sift_f2_parallel_view(
    rel: &HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CSiftPlanSnapshot {
    unsafe {
        let mcxt_ref = McxtRef::from_raw(mcxt);
        if sift_r3_host_recovery_in_progress() {
            return sift_f2_view(rel, &*store, mcxt_ref);
        }
        pg_rs_call_out(rel.as_ptr(), ptr::null(), |out, eb| {
            run_ffi(eb, || {
                let store_ref = &*store;
                let snap = sift_f2s3_slab_hydrated_try(rel, mcxt_ref, HostCallback::default(), true)?;
                let sr = &*snap;
                let npart = usize::try_from(sr.npartitions).unwrap_or(0);
                let (mut saw_slab, mut unflushed) = (false, false);
                for i in 0..npart {
                    if sift_f2s3_slab_tail_head(sr, i as i32) != INVALID_BLOCK_NUMBER {
                        saw_slab = true;
                        let ok = sift_f2s3_slab_flush_part_try(rel, store_ref, &*sr.partitions.add(i))?;
                        if !ok {
                            unflushed = true;
                        }
                    }
                }
                if unflushed || saw_slab {
                    let snap2 = sift_f2s3_slab_hydrated_try(rel, mcxt_ref, HostCallback::default(), false)?;
                    *out = if unflushed { slab_view_impl(rel, store_ref, &*snap2, mcxt_ref)? } else { snap2 };
                } else {
                    *out = snap;
                }
                Ok(())
            })
        })
    }
}
