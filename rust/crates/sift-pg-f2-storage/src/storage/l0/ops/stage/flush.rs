use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};

use sift_abi::HostRel;
use sift_alloc::BudgetVec;
use sift_f2_l0::del_route::SIFT_BULK_DEL_MIN;
use sift_host::SiftError;
use sift_host::pg_consts::{
    SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT,
    XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PREPARE,
};
use sift_pg_base::pg::{RelFields as _, xact};
use sift_pg_table::types::CTxnStage;

use super::del::reindex;
use super::flush_rows::{ScratchTopCx, give_back, write_part_rows, write_stage};
use super::runs::DelRun;
use super::{CSiftPartSpec, sift_cdi_cache_staged_changed, sift_r3_stg_host_event_try, stage_rows};
use crate::f2::consts::SIFT_STAGE_FLUSH;
use crate::f2::manifest::mf::rt_read::lock_part_inner;
use crate::f2::storage::l0::del::route_slab::{sift_r3_del_route, sift_r3_del_route_finish, sift_r3_del_route_range};
use crate::f2::storage::l0::ops::hot::lock_range;
use crate::f2::storage::l0::ops::pg::calls::{
    check_serializable, count_deletes, note_stage_flush, sift_r3_sf_phase_visit, top_xid,
};
use crate::f2::storage::l0::ops::pg::l0::{range_of, route_key};
use crate::f2::storage::l0::ops::pg::stage::call_at_end;
use crate::f2::storage::l0::ops::{SIFT_L0_MOVED, sift_r3_l0_mem_release_os};
use crate::f2::storage::l0::rows::host_of;
use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
use crate::f2::storage::l0::uniq::{CRelFileLocator, sift_r3_uniq_rel_locator, sift_r3_uniq_top_xact_cx};
use crate::f2::storage::root::entry::sift_batch_flush_rows;
use sift_f2_l0::staged_deletes::StagedDelete;

const SIFT_STAGE_FLUSH_AT_END: c_int = 2;

sift_pg_base::pg_backend_local! {
    static UNCOMMITTED_LAYOUTS: RefCell<Vec<(CRelFileLocator, u32)>> = const { RefCell::new(Vec::new()) };
    static LAYOUTS_END: Cell<bool> = const { Cell::new(false) };
}
pub fn sift_r3_sf_layout_uncommitted(rel: &HostRel) -> bool {
    let loc = rel.locator();
    UNCOMMITTED_LAYOUTS.with(|c| c.borrow().iter().any(|(l, _)| *l == loc))
}
extern "C" fn end_layouts(event: c_int, _: *mut c_void) {
    if matches!(
        event,
        XACT_EVENT_COMMIT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_ABORT
            | XACT_EVENT_PREPARE
    ) {
        UNCOMMITTED_LAYOUTS.with(|c| c.borrow_mut().clear());
    }
}
extern "C" fn end_layouts_of_sub(event: c_int, sub: u32, parent: u32, _: *mut c_void) {
    UNCOMMITTED_LAYOUTS.with(|c| match event {
        SUBXACT_EVENT_ABORT_SUB => c.borrow_mut().retain(|&(_, of)| of < sub),
        SUBXACT_EVENT_COMMIT_SUB => {
            c.borrow_mut().iter_mut().filter(|(_, of)| *of == sub).for_each(|(_, of)| *of = parent);
        }
        _ => {}
    });
}
pub unsafe fn sift_r3_stage_note_uncommitted_layout(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        LAYOUTS_END.with(|known| call_at_end(known, Some(end_layouts), Some(end_layouts_of_sub)))?;
        let loc = sift_r3_uniq_rel_locator(rel);
        let sub = xact::current_subxact();
        UNCOMMITTED_LAYOUTS.with(|c| {
            let mut v = c.borrow_mut();
            if !v.iter().any(|&(l, s)| l == loc && s == sub) {
                v.push((loc, sub));
            }
        });
        Ok(())
    }
}
/// The heap pages of the deletes, when other transactions may conflict with them.
pub fn sift_r3_stage_del_pages(st: &CTxnStage) -> Result<BudgetVec<u32>, SiftError> {
    let mut pages = BudgetVec::new(st.rows.budget())?;
    if !st.dels.is_empty() && xact::is_serializable() {
        let dels = &st.dels;
        pages.reserve_exact(dels.len())?;
        dels.iter().try_for_each(|del| pages.push((del.tid >> 16) as u32))?;
        pages.sort_unstable();
    }
    Ok(pages)
}

/// Checks the pages, which are sorted, for conflicts with other transactions.
pub unsafe fn sift_r3_stage_conflict_in(rel: *mut HostRel, pages: &[u32]) -> Result<(), SiftError> {
    let rel = unsafe { &*rel };
    pages.chunk_by(|a, b| a == b).try_for_each(|page| check_serializable(rel, Some(page[0])))
}

pub unsafe fn sift_r3_stage_flush_deletes(rel: &HostRel, st: &mut CTxnStage, at_end: bool) -> Result<(), SiftError> {
    unsafe {
        if st.dels.is_empty() {
            return Ok(());
        }
        {
            let _scratch = ScratchTopCx::enter(sift_r3_uniq_top_xact_cx(), c"sift stage deletes".as_ptr())?;
            let copy;
            let dels: &[StagedDelete] = if at_end {
                st.dels.sort_by_key();
                &st.dels
            } else {
                copy = st.dels.sorted_by_key()?;
                &copy
            };
            sift_r3_sf_phase_visit(5);
            let top = if at_end { Some(top_xid()?) } else { None };
            let mut rest = dels;
            while !rest.is_empty() {
                rest = &rest[write_run(rel, &mut st.routing, &st.spec, st.rows.budget(), rest, top)?..];
            }
        }
        st.dels.clear();
        reindex(&mut st.dels)
    }
}

/// Writes the first deletes, those that go to one partition, and returns how many: none when it has moved.
unsafe fn write_run(
    rel: &HostRel,
    routing: &mut sift_pg_table::types::CSiftManifestRoute,
    spec: &CSiftPartSpec,
    budget: &sift_alloc::Budget,
    dels: &[StagedDelete],
    top: Option<u32>,
) -> Result<usize, SiftError> {
    unsafe {
        let key = &dels[0].key;
        let part = route_key(rel, routing, key)?;
        let run = DelRun::find(dels, Some(0), &part);
        if run.record_count() >= SIFT_BULK_DEL_MIN {
            let recs = run.records(dels, top, budget)?;
            let (lo, hi) = (part.key_lo.as_ptr(), part.key_hi.as_ptr());
            if !sift_r3_del_route_range(rel.as_ptr(), part.part_id, lo, hi, &recs, spec)? {
                routing.forget();
                return Ok(0);
            }
            count_deletes(run.range.len());
            return Ok(run.range.len());
        }
        let (lock, entry) = match lock_range(rel, &part)? {
            Some(locked) => locked,
            None => {
                routing.forget();
                let mut part_id = part.part_id;
                let (entry, lock) = lock_part_inner(rel, &mut part_id, key)?;
                (lock, entry)
            }
        };
        let part = range_of(&entry);
        let (run, mut full_slab) = (DelRun::find(dels, Some(0), &part), 0);
        {
            let _lock = lock;
            let recs = run.records(dels, top, budget)?;
            let (lo, count) = (part.key_lo.as_ptr(), recs.len() as i32);
            sift_r3_del_route(rel.as_ptr(), part.part_id, lo, recs.as_ptr(), count, spec, &mut full_slab)?;
        }
        sift_r3_del_route_finish(rel.as_ptr(), part.part_id, part.key_lo.as_ptr(), spec, full_slab)?;
        count_deletes(run.range.len());
        Ok(run.range.len())
    }
}

/// Writes the rows of a part that holds as many as are worth a part of their own, or of the largest one when all of
/// them take too much memory. `at` is the part that has just grown.
pub(super) unsafe fn bulk_check(rel: &HostRel, st: &mut CTxnStage, at: usize) -> Result<(), SiftError> {
    unsafe {
        let staged = &st.rows;
        let rows = &staged.parts()[at].rows;
        let (count, budget) = (rows.len() as u32, st.bulk_budget);
        if count == st.bulk_rows && count > 0 {
            let next = sift_batch_flush_rows(budget, rows.mem_bytes() as u64 / u64::from(count));
            st.bulk_rows = st.bulk_rows.max(next);
        }
        let is_full = count >= st.bulk_rows;
        if !is_full && (staged.mem_bytes() as u64) < budget {
            return Ok(());
        }
        let mut victim = at;
        if !is_full {
            for (other, part) in staged.parts().iter().enumerate() {
                if part.rows.mem_bytes() > staged.parts()[victim].rows.mem_bytes() {
                    victim = other;
                }
            }
        }
        let written = {
            let _scratch = ScratchTopCx::enter(sift_r3_uniq_top_xact_cx(), c"sift stage bulk flush".as_ptr())?;
            write_part_rows(rel, st, victim, None).inspect_err(|_| give_back(rel, st))?
        };
        if written.done == SIFT_L0_MOVED {
            sift_r3_stage_flush_rows(rel, st, false)?;
        } else {
            renew_part(st, victim)?;
            on_stage_written(rel)?;
        }
        if st.rows.is_empty() {
            sift_uniq_shm_release(&rel.locator());
        }
        Ok(())
    }
}

/// Empties a part whose rows were written.
pub(super) fn renew_part(st: &mut CTxnStage, at: usize) -> Result<(), SiftError> {
    let freed = st.rows.renew(at, stage_rows(st.row_source, &st.spec)?)?;
    sift_r3_l0_mem_release_os(freed);
    Ok(())
}

unsafe fn on_stage_written(rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let (_, host) = host_of(rel.as_ptr())?;
        Ok(host.on_stage_written.map_or(Ok(()), |written| sift_pg_base::pg::guard(|| written(rel.as_ptr())))?)
    }
}

pub unsafe fn sift_r3_stage_flush_rows(rel: &HostRel, st: &mut CTxnStage, at_end: bool) -> Result<(), SiftError> {
    unsafe {
        if !st.rows.parts().is_empty() || !st.dels.is_empty() {
            note_stage_flush();
        }
        let flush = |st: &mut CTxnStage| -> Result<(), SiftError> {
            let _scratch = ScratchTopCx::enter(sift_r3_uniq_top_xact_cx(), c"sift stage flush".as_ptr())?;
            write_stage(rel, st, at_end)?;
            sift_cdi_cache_staged_changed(st);
            Ok(())
        };
        flush(st)?;
        if !st.host_stage.is_null() {
            let event = if at_end { SIFT_STAGE_FLUSH_AT_END } else { SIFT_STAGE_FLUSH as i32 };
            sift_r3_stg_host_event_try(Some(rel), st, event, 0, 0)?;
            if !st.rows.parts().is_empty() {
                flush(st)?;
            }
        }
        on_stage_written(rel)
    }
}
