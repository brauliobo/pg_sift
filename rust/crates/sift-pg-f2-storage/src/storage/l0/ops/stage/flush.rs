use core::cell::RefCell;
use core::ffi::c_int;
use sift_pg_base::zero::FromZeros;

use sift_abi::HostRel;
use sift_alloc::BudgetVec;
use sift_f2_l0::del_route::SIFT_BULK_DEL_MIN;
use sift_f2_l0::staged::PartRange;
use sift_host::SiftError;
use sift_pg_table::types::CTxnStage;

use super::del::{dels_of, sift_r3_stage_del_index_reset};
use super::flush_rows::{ScratchTopCx, write_part_rows, write_stage};
use super::runs::{DelRun, sort_dels};
use super::{rows_of, sift_cdi_cache_staged_changed, sift_r3_stg_host_event_try, stage_rows};
use crate::f2::consts::SIFT_STAGE_FLUSH;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::l0::del::route_slab::{sift_r3_del_route, sift_r3_del_route_finish, sift_r3_del_route_range};
use crate::f2::storage::l0::ops::hot::sift_r3_l0_lock_range;
use crate::f2::storage::l0::ops::pg::stage::{
    count_deletes, forget_route, sift_r3_sf_note_stage_flush, sift_r3_sf_phase_visit,
};
use crate::f2::storage::l0::ops::{
    CStageDel, PartLock, SIFT_L0_MOVED, sift_r3_l0_manifest_lock_part_try, sift_r3_l0_manifest_route_try,
    sift_r3_l0_mem_release_os,
};
use crate::f2::storage::l0::rows::{host_of, note_orphans, release_wide};
use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
use crate::f2::storage::l0::uniq::{
    CRelFileLocator, sift_r3_uniq_cur_subxid, sift_r3_uniq_rel_locator, sift_r3_uniq_top_xact_cx,
};
use crate::f2::storage::root::entry::sift_batch_flush_rows;

pub use crate::f2::storage::l0::ops::pg::stage::{
    sift_r3_sf_conflict_in_page_try, sift_r3_sf_is_serializable, sift_r3_sf_register_layout_cbs_try, top_xid,
};

const SIFT_STAGE_FLUSH_AT_END: c_int = 2;

sift_pg_base::pg_backend_local! {
    static UNCOMMITTED_LAYOUTS: RefCell<Vec<(CRelFileLocator, u32)>> = const { RefCell::new(Vec::new()) };
}
pub unsafe fn sift_r3_sf_layout_uncommitted(rel: *mut HostRel) -> bool {
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    UNCOMMITTED_LAYOUTS.with(|c| c.borrow().iter().any(|(l, _)| *l == loc))
}
pub unsafe extern "C" fn sift_r3_sf_layout_on_xact_end() {
    UNCOMMITTED_LAYOUTS.with(|c| c.borrow_mut().clear());
}
pub unsafe extern "C" fn sift_r3_sf_layout_on_subxact(is_commit: bool, my_subid: u32, parent_subid: u32) {
    UNCOMMITTED_LAYOUTS.with(|c| {
        let mut v = c.borrow_mut();
        if !is_commit {
            v.retain(|&(_, sub)| sub < my_subid);
        } else {
            for (_, sub) in v.iter_mut() {
                if *sub == my_subid {
                    *sub = parent_subid;
                }
            }
        }
    });
}
pub unsafe fn sift_r3_stage_note_uncommitted_layout(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_sf_register_layout_cbs_try()?;
        let loc = sift_r3_uniq_rel_locator(rel);
        let sub = sift_r3_uniq_cur_subxid();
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
        if (*st).ndels > 0 && sift_r3_sf_is_serializable() {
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
    pages.chunk_by(|a, b| a == b).try_for_each(|page| unsafe { sift_r3_sf_conflict_in_page_try(rel, page[0]) })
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
        let part = sift_r3_l0_manifest_route_try(rel, &mut (*st).routing, key)?;
        let run = DelRun::find(dels, Some(0), &part);
        if run.record_count() >= SIFT_BULK_DEL_MIN {
            let recs = run.records(dels, top, budget)?;
            let (lo, hi) = (part.key_lo.as_ptr(), part.key_hi.as_ptr());
            if !sift_r3_del_route_range(rel, part.part_id, lo, hi, &recs, spec)? {
                forget_route(st)?;
                return Ok(0);
            }
            count_deletes(run.range.len())?;
            return Ok(run.range.len());
        }
        let mut entry = CSiftPartitionEntry::new_zeroed();
        let mut locked = false;
        let to = (&raw mut entry).cast();
        sift_r3_l0_lock_range(rel, part.part_id, part.key_lo.as_ptr(), part.key_hi.as_ptr(), to, &mut locked)?;
        if !locked {
            forget_route(st)?;
            let (mut part_id, mut key) = (part.part_id, key.as_ptr());
            sift_r3_l0_manifest_lock_part_try(rel, &mut part_id, &mut key, to)?;
        }
        let part = PartRange { part_id: entry.part_id, key_lo: entry.key_lo, key_hi: entry.key_hi };
        let (run, mut full_slab) = (DelRun::find(dels, Some(0), &part), 0);
        {
            let _lock = PartLock { rel, part_id: part.part_id };
            let recs = run.records(dels, top, budget)?;
            let (lo, count) = (part.key_lo.as_ptr(), recs.len() as i32);
            sift_r3_del_route(rel, part.part_id, lo, recs.as_ptr(), count, spec, &mut full_slab)?;
        }
        sift_r3_del_route_finish(rel, part.part_id, part.key_lo.as_ptr(), spec, full_slab)?;
        count_deletes(run.range.len())?;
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
            write_part_rows(rel, st, victim, None).inspect_err(|_| {
                release_wide(rel, &mut rows_of(st).part_mut(victim).rows);
                note_orphans(rel);
            })?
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
        sift_r3_sf_note_stage_flush(!rows_of(st).parts().is_empty() || (*st).ndels > 0);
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
