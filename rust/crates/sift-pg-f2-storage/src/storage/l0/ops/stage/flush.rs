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
use sift_pg_base::pg::xact;
use sift_pg_table::types::CTxnStage;

use super::del::{dels_of, sift_r3_stage_del_index_reset};
use super::flush_rows::{ScratchTopCx, give_back, write_part_rows, write_stage};
use super::runs::{DelRun, sort_dels};
use super::{rows_of, sift_cdi_cache_staged_changed, sift_r3_stg_host_event_try, stage_rows};
use crate::f2::consts::SIFT_STAGE_FLUSH;
use crate::f2::manifest::mf::rt_read::lock_part_inner;
use crate::f2::storage::l0::del::route_slab::{sift_r3_del_route, sift_r3_del_route_finish, sift_r3_del_route_range};
use crate::f2::storage::l0::ops::hot::lock_range;
use crate::f2::storage::l0::ops::pg::calls::{
    check_serializable, count_deletes, note_stage_flush, sift_r3_sf_phase_visit, top_xid,
};
use crate::f2::storage::l0::ops::pg::l0::{range_of, route_key};
use crate::f2::storage::l0::ops::pg::stage::call_at_end;
use crate::f2::storage::l0::ops::{CStageDel, SIFT_L0_MOVED, sift_r3_l0_mem_release_os};
use crate::f2::storage::l0::rows::host_of;
use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
use crate::f2::storage::l0::uniq::{CRelFileLocator, sift_r3_uniq_rel_locator, sift_r3_uniq_top_xact_cx};
use crate::f2::storage::root::entry::sift_batch_flush_rows;

const SIFT_STAGE_FLUSH_AT_END: c_int = 2;

sift_pg_base::pg_backend_local! {
    static UNCOMMITTED_LAYOUTS: RefCell<Vec<(CRelFileLocator, u32)>> = const { RefCell::new(Vec::new()) };
    static LAYOUTS_END: Cell<bool> = const { Cell::new(false) };
}
pub unsafe fn sift_r3_sf_layout_uncommitted(rel: *mut HostRel) -> bool {
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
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
pub unsafe fn sift_r3_stage_del_pages(st: *const CTxnStage) -> Result<BudgetVec<u32>, SiftError> {
    unsafe {
        let mut pages = BudgetVec::new(rows_of(st).budget())?;
        if (*st).ndels > 0 && xact::is_serializable() {
            let dels = dels_of(st);
            pages.reserve_exact(dels.len())?;
            dels.iter().try_for_each(|del| pages.push((del.tid >> 16) as u32))?;
            pages.sort_unstable();
        }
        Ok(pages)
    }
}

/// Checks the pages, which are sorted, for conflicts with other transactions.
pub unsafe fn sift_r3_stage_conflict_in(rel: *mut HostRel, pages: &[u32]) -> Result<(), SiftError> {
    // SAFETY: the caller has the relation open.
    let rel = unsafe { &*rel };
    pages.chunk_by(|a, b| a == b).try_for_each(|page| check_serializable(rel, Some(page[0])))
}

pub unsafe fn sift_r3_stage_flush_deletes(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    at_end: bool,
) -> Result<(), SiftError> {
    unsafe {
        if (*st).ndels <= 0 {
            return Ok(());
        }
        {
            let _scratch = ScratchTopCx::enter(sift_r3_uniq_top_xact_cx(), c"sift stage deletes".as_ptr())?;
            let mut copy = BudgetVec::new(rows_of(st).budget())?;
            let dels = if at_end {
                dels_of(st)
            } else {
                copy.reserve_exact(dels_of(st).len())?;
                copy.extend_from_slice(dels_of(st))?;
                &mut copy
            };
            sort_dels(dels);
            sift_r3_sf_phase_visit(5);
            let top = if at_end { Some(top_xid()?) } else { None };
            let mut rest = &*dels;
            while !rest.is_empty() {
                rest = &rest[write_run(rel, st, rest, top)?..];
            }
        }
        ((*st).ndels, (*st).dels_disordered) = (0, false);
        sift_r3_stage_del_index_reset(st)
    }
}

/// Writes the first deletes, those that go to one partition, and returns how many: none when it has moved.
unsafe fn write_run(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    dels: &[CStageDel],
    top: Option<u32>,
) -> Result<usize, SiftError> {
    unsafe {
        let (spec, budget) = (&raw const (*st).spec, rows_of(st).budget());
        let key = &dels[0]._head;
        let part = route_key(&*rel, &mut (*st).routing, key)?;
        let run = DelRun::find(dels, Some(0), &part);
        if run.record_count() >= SIFT_BULK_DEL_MIN {
            let recs = run.records(dels, top, budget)?;
            let (lo, hi) = (part.key_lo.as_ptr(), part.key_hi.as_ptr());
            if !sift_r3_del_route_range(rel, part.part_id, lo, hi, &recs, spec)? {
                (*st).routing.forget();
                return Ok(0);
            }
            count_deletes(run.range.len());
            return Ok(run.range.len());
        }
        let (lock, entry) = match lock_range(&*rel, &part)? {
            Some(locked) => locked,
            None => {
                (*st).routing.forget();
                let mut part_id = part.part_id;
                let (entry, lock) = lock_part_inner(&*rel, &mut part_id, key)?;
                (lock, entry)
            }
        };
        let part = range_of(&entry);
        let (run, mut full_slab) = (DelRun::find(dels, Some(0), &part), 0);
        {
            let _lock = lock;
            let recs = run.records(dels, top, budget)?;
            let (lo, count) = (part.key_lo.as_ptr(), recs.len() as i32);
            sift_r3_del_route(rel, part.part_id, lo, recs.as_ptr(), count, spec, &mut full_slab)?;
        }
        sift_r3_del_route_finish(rel, part.part_id, part.key_lo.as_ptr(), spec, full_slab)?;
        count_deletes(run.range.len());
        Ok(run.range.len())
    }
}

/// Writes the rows of a part that holds as many as are worth a part of their own, or of the largest one when all of
/// them take too much memory. `at` is the part that has just grown.
pub(super) unsafe fn bulk_check(rel: *mut HostRel, st: *mut CTxnStage, at: usize) -> Result<(), SiftError> {
    unsafe {
        let staged = rows_of(st);
        let rows = &staged.parts()[at].rows;
        let (count, budget) = (rows.len() as u32, (*st).bulk_budget);
        if count == (*st).bulk_rows && count > 0 {
            let next = sift_batch_flush_rows(budget, rows.mem_bytes() as u64 / u64::from(count));
            (*st).bulk_rows = (*st).bulk_rows.max(next);
        }
        let is_full = count >= (*st).bulk_rows;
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
        if rows_of(st).is_empty() {
            sift_uniq_shm_release(&sift_r3_uniq_rel_locator(rel));
        }
        Ok(())
    }
}

/// Empties a part whose rows were written.
pub(super) unsafe fn renew_part(st: *mut CTxnStage, at: usize) -> Result<(), SiftError> {
    unsafe {
        let freed = rows_of(st).renew(at, stage_rows(st)?)?;
        sift_r3_l0_mem_release_os(freed);
        Ok(())
    }
}

unsafe fn on_stage_written(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let (_, host) = host_of(rel)?;
        Ok(host.on_stage_written.map_or(Ok(()), |written| sift_pg_base::pg::guard(|| written(rel)))?)
    }
}

pub unsafe fn sift_r3_stage_flush_rows(rel: *mut HostRel, st: *mut CTxnStage, at_end: bool) -> Result<(), SiftError> {
    unsafe {
        if !rows_of(st).parts().is_empty() || (*st).ndels > 0 {
            note_stage_flush();
        }
        let flush = || -> Result<(), SiftError> {
            let _scratch = ScratchTopCx::enter(sift_r3_uniq_top_xact_cx(), c"sift stage flush".as_ptr())?;
            write_stage(rel, st, at_end)?;
            sift_cdi_cache_staged_changed(st);
            Ok(())
        };
        flush()?;
        if !(*st).host_stage.is_null() {
            let event = if at_end { SIFT_STAGE_FLUSH_AT_END } else { SIFT_STAGE_FLUSH as i32 };
            sift_r3_stg_host_event_try(rel, st, event, 0, 0)?;
            if !rows_of(st).parts().is_empty() {
                flush()?;
            }
        }
        on_stage_written(rel)
    }
}
