use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::l0::ops::stage::flush_rows::ScratchTopCx;
use crate::f2::storage::root::cache::{CPlanPartList, CSiftPlanSnapshot};
use crate::f2::storage::root::scan::locate::CSiftF2Loc;
use crate::f2::storage::root::tail::prims::sift_f2s3_tail_mcxt_alloc_in_try;
use crate::guard::run_ffi;
use core::cell::RefCell;
use sift_pg_table::types::CF2KeySet;

use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::rows::Rows;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::mcxt::pg_own_box;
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
            let rel_ref = sift_pg_base::view::require_ref(rel, "slab relation")?;
            let store_ref = sift_pg_base::view::require_ref(store, "slab store")?;
            let desc = sift_pg_base::view::require_ref(d, "slab descriptor")?;
            let part_id = u64::from(part_id);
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
    store: &sift_pg_table::types::CSiftF2Store,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    d: &mut CSiftPartDesc,
    mcxt: McxtRef<'_>,
) -> bool {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), false, |out, eb| {
            run_ffi(eb, || {
                *out = slab_desc_read_impl(rel, store, e, l0_head, d, mcxt)?;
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
unsafe fn slab_view_impl<'a>(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    snap_in: &'a CSiftPlanSnapshot,
    mcxt: McxtRef<'a>,
) -> Result<&'a CSiftPlanSnapshot, SiftError> {
    unsafe {
        let snap = if !snap_in.has_tails() { sift_f2s3_slab_hydrated_try(rel, mcxt, None, false)? } else { snap_in };
        let sr = snap;
        let npart = sr.npartitions();
        let mut view: *mut CSiftPlanSnapshot = ptr::null_mut();
        for i in 0..npart {
            let l0_head = sift_f2s3_slab_tail_head(sr, i as i32);
            if l0_head == INVALID_BLOCK_NUMBER {
                continue;
            }
            let mut d: CSiftPartDesc = FromZeros::new_zeroed();
            let ent = &sr.partitions()[i];
            if !slab_desc_read_impl(rel, store, ent, l0_head, &mut d, mcxt)? {
                continue;
            }
            if view.is_null() {
                let vp = sift_f2s3_tail_mcxt_alloc_in_try(Some(mcxt), size_of::<CSiftPlanSnapshot>(), false)?;
                view = vp.cast::<CSiftPlanSnapshot>();
                *view = *sr;
                let plp =
                    sift_f2s3_tail_mcxt_alloc_in_try(Some(mcxt), npart.max(1) * size_of::<CPlanPartList>(), false)?;
                sift_pg_base::guard::copy_opt(sr.raw_partlists(), plp.cast::<CPlanPartList>(), npart);
                (*view).fingerprinted = false;
                (*view).set_raw_partlists(plp.cast());
                (*view).slabs_in_memory = true;
            }
            let list = &mut *(*view).raw_partlists().add(i);
            let old_n = usize::try_from(list.nparts).unwrap_or(0);
            let pp = sift_f2s3_tail_mcxt_alloc_in_try(Some(mcxt), (old_n + 1) * size_of::<CSiftPartDesc>(), false)?;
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
        Ok(view.as_ref().unwrap_or(snap))
    }
}
pub unsafe fn sift_f2_slab_view<'a>(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    snap: &'a CSiftPlanSnapshot,
    mcxt: McxtRef<'a>,
) -> Option<&'a CSiftPlanSnapshot> {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), ptr::from_ref(snap), |out, eb| {
            run_ffi(eb, || {
                *out = ptr::from_ref(slab_view_impl(rel, store, snap, mcxt)?);
                Ok(())
            })
        })
        .as_ref()
    }
}
pub unsafe fn view_matching_res(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    keys: Option<&CF2KeySet>,
    mcxt: McxtRef<'_>,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    unsafe {
        let snap = sift_f2s3_slab_hydrated_try(rel, mcxt, keys, true)?;
        let _mcxt_caller = sift_pg_base::pg::PgMcxtGuard::switch(mcxt.as_ptr());
        let vres = slab_view_impl(rel, store, snap, mcxt).map(ptr::from_ref);
        drop(_mcxt_caller);
        vres
    }
}
pub unsafe fn sift_f2_view<'a>(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    mcxt: McxtRef<'a>,
) -> Option<&'a CSiftPlanSnapshot> {
    unsafe {
        pg_result_out(rel.as_ptr(), ptr::null(), |out| {
            *out = view_matching_res(rel, store, None, mcxt)?;
            Ok(())
        })
        .as_ref()
    }
}
pub unsafe fn sift_f2_parallel_view(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    mcxt: McxtRef<'_>,
) -> *const CSiftPlanSnapshot {
    unsafe {
        if sift_r3_host_recovery_in_progress() {
            return sift_f2_view(rel, store, mcxt).map_or(ptr::null(), ptr::from_ref);
        }
        pg_rs_call_out(rel.as_ptr(), ptr::null(), |out, eb| {
            run_ffi(eb, || {
                let snap = sift_f2s3_slab_hydrated_try(rel, mcxt, None, true)?;
                let sr = snap;
                let npart = sr.npartitions();
                let (mut saw_slab, mut unflushed) = (false, false);
                for i in 0..npart {
                    if sift_f2s3_slab_tail_head(sr, i as i32) != INVALID_BLOCK_NUMBER {
                        saw_slab = true;
                        let ok = sift_f2s3_slab_flush_part_try(rel, store, &sr.partitions()[i])?;
                        if !ok {
                            unflushed = true;
                        }
                    }
                }
                if unflushed || saw_slab {
                    let snap2 = sift_f2s3_slab_hydrated_try(rel, mcxt, None, false)?;
                    *out = ptr::from_ref(if unflushed { slab_view_impl(rel, store, snap2, mcxt)? } else { snap2 });
                } else {
                    *out = ptr::from_ref(snap);
                }
                Ok(())
            })
        })
    }
}
