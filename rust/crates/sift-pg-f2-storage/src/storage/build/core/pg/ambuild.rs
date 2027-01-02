//! The steps of `ambuild` and `ambuildempty` around the scan of the heap.

use crate::f2::consts::{SIFT_AM_COL, SIFT_F2_PHASE_SCAN, SIFT_F2_PHASE_TRACK};
use crate::f2::manifest::fsm::rt_release::reclaim_rel;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_mark_clean_init;
use crate::f2::manifest::fsm::shrink::tail_shrink;
use crate::f2::manifest::prog_vm_rt::{
    sift_f2_choices, sift_f2_progress_heap, sift_f2_progress_phase, sift_f2_progress_scopes,
    sift_f2_progress_scopes_done, sift_f2_say_build,
};
use crate::f2::storage::abi::consts::{
    SIFT_COMPAT_TRACK_DELETES, SIFT_F2_PHASE_SAMPLE, SIFT_META_FLAG_AUTO_PENDING, SIFT_META_FLAG_UNKEYED,
};
use crate::f2::storage::build::bl::{
    sift_bl_build_gate_try, sift_bl_note_build_start, sift_bl_note_cic_tail, sift_bl_note_init_lsn,
    sift_bl_set_col_building,
};
use crate::f2::storage::build::core::build::{Build, CColSample, CIndexBuildResult, build_budget, sample_plan};
use crate::f2::storage::build::core::par::sift_r3_f2_build_workers;
use crate::f2::storage::build::core::pg::build::sift_r3_bld_info_flags;
use crate::f2::storage::build::core::pg::sample::sift_r3_bld_forget_file_try;
use crate::f2::storage::l0::ops::pg::calls::{BaseChange, request_derived};
use crate::f2::storage::root::dml::track::{sift_f2_track_install, sift_f2_track_seal};
use crate::f2::storage::root::maint::pack::sift_compact_pack_tails;
use crate::f2::storage::root::plan::connect::{sift_f2_connect_build, sift_f2_connect_resolve};
use crate::f2::storage::root::plan::order::{sift_col_sample_collect, sift_f2_resolve_auto};
use crate::f2::storage::root::rel::meta_api::{sift_col_meta_init, sift_col_meta_init_fork};
use crate::f2::storage::root::rel::ops::sift_f2_schema_hash_forget;
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::stor_mcxt_create;
use crate::guard::call_host;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_part::meta_ux_wire_types::SiftF2Choices;
use sift_host::SiftError;
use sift_host::pg_consts_shared::{SIFT_JOURNAL_DEFER, SIFT_JOURNAL_EMPTY, SIFT_JOURNAL_PLAIN};
use sift_pg_base::pg::externs::sift_tbl_is_table;
use sift_pg_base::pg::{RelFields as _, guard};
use sift_pg_col::am::index_api::sift_col_rel;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::am::tramps::{sift_col_key_order_auto_pending, sift_col_warn_f2_build_relopts};
use sift_pg_col::scope::tramps::{sift_scope_resolve, sift_scope_start};
use sift_pg_col::track::host::sift_col_track_awaits_update;
use sift_pg_sys::pg;

/// What the descriptor of an index and its options say, which the metapage of a new relation records.
struct IndexFacts {
    schema_hash: u32,
    auto_pending: bool,
    paths_pending: bool,
    track_deletes: u64,
}

unsafe fn index_facts(index: &HostRel) -> Result<IndexFacts, SiftError> {
    Ok(guard(|| unsafe {
        let columns = &*sift_col_rel(index.as_ptr()).cast::<CSiftColRel>();
        let schema_hash = (*columns.schema).hash;
        let auto_pending = sift_col_key_order_auto_pending(index.as_ptr());
        let tracked = (crate::host::bindings().f1.sift_col_track_on)(index.as_ptr());
        let track_deletes = if tracked { u64::from(SIFT_COMPAT_TRACK_DELETES) } else { 0 };
        IndexFacts { schema_hash, auto_pending, paths_pending: columns.paths_pending, track_deletes }
    })?)
}

pub unsafe fn sift_r3_bld_ambuild_prelude_try(
    heap: &HostRel,
    index: &HostRel,
    info: &mut sift_pg_sys::pg::IndexInfo,
    outer_out: &mut u32,
    start_out: &mut i64,
    choices_out: &mut SiftF2Choices,
) -> Result<(), SiftError> {
    unsafe {
        let relid = index.oid();
        *start_out = pg::GetCurrentTimestamp();
        let outer_b = sift_bl_set_col_building(relid);
        let outer_bulk = crate::f2::manifest::rt::bulk::sift_bulk_run_set_building(0);
        *outer_out = outer_b;
        let _ = crate::f2::manifest::rt::bulk::sift_bulk_run_set_building(outer_bulk);
        let _ = sift_bl_set_col_building(outer_b);
        let workers = sift_r3_f2_build_workers(heap, info)?;
        sift_r3_bld_forget_file_try(index)?;
        resolve_index(heap, index, info, workers, choices_out)?;
        let _ = sift_bl_set_col_building(relid);
        Ok(())
    }
}

/// Reads what the index says before the build takes any row: its options, its connections and its scope.
unsafe fn resolve_index(
    heap: &HostRel,
    index: &HostRel,
    info: &mut pg::IndexInfo,
    workers: c_int,
    choices_out: &mut SiftF2Choices,
) -> Result<(), SiftError> {
    let supported = guard(|| unsafe {
        sift_bl_note_build_start();
        let relation: pg::Relation = heap.as_ptr().cast();
        (*relation).rd_tableam == pg::GetHeapamTableAmRoutine() || sift_tbl_is_table(heap.as_ptr())
    })?;
    if !supported {
        return Err(SiftError::unsupported(
            "sift_col indexes require a heap table",
            "Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.",
        ));
    }
    Ok(guard(|| unsafe {
        info.ii_ParallelWorkers = workers;
        sift_col_warn_f2_build_relopts(heap.as_ptr(), index.as_ptr());
        (crate::host::bindings().crt.sift_xact_touch)();
        sift_f2_schema_hash_forget(index);
        sift_f2_connect_resolve(heap, index);
        let concurrent = info.ii_Concurrent;
        let make = if concurrent { SIFT_JOURNAL_DEFER } else { SIFT_JOURNAL_PLAIN };
        sift_scope_resolve(heap.as_ptr(), index.as_ptr(), false, make);
        *choices_out = sift_f2_choices(index);
        if !concurrent && (crate::host::bindings().scope.sift_f2_scoped)(index.as_ptr()) {
            sift_scope_start(heap.as_ptr(), index.as_ptr(), true);
        }
        (crate::host::bindings().crt.sift_progress_build)(heap.as_ptr(), index.as_ptr(), c"setup".as_ptr());
    })?)
}

pub unsafe fn sift_r3_bld_ambuild_setup_try<'r>(
    heap: &'r HostRel,
    index: &'r HostRel,
    info: &mut sift_pg_sys::pg::IndexInfo,
    choices: &SiftF2Choices,
    cx: &'r sift_abi::HostMemCtx,
) -> Result<(Build<'r>, CColSample, sift_pg_base::pg::PgMemCtx<'r>), SiftError> {
    unsafe {
        let flags = sift_r3_bld_info_flags(info);
        let budget = build_budget(flags.workers + 1, if flags.is_unique { 2 } else { 1 });
        let sample_cx = stor_mcxt_create(Some(cx), c"sift f2 auto sample", 0)?;
        let mut plan = CColSample::default();
        let switched = sift_pg_base::pg::PgMcxtGuard::switch(sample_cx.mcxt().as_ptr());
        let pending = resolve_options(heap, index, flags.is_concurrent, choices, budget, &mut plan);
        drop(switched);
        let pending = pending?;
        let mut build = Build::begin(heap, index, flags.workers + 1)?;
        *build.derived = (crate::host::bindings().preagg.sift_derived_list_prepare)(index.as_ptr());
        let facts = index_facts(index)?;
        let flags = (if build.rel.nkey() == 0 { SIFT_META_FLAG_UNKEYED } else { 0 }) | pending;
        guard(|| sift_col_meta_init(index.as_ptr(), SIFT_AM_COL, facts.track_deletes, facts.schema_hash, flags))?;
        Ok((build, plan, sample_cx))
    }
}

/// Resolves the options that a sample decides, and says which the first flush still has to resolve.
unsafe fn resolve_options(
    heap: &HostRel,
    index: &HostRel,
    concurrent: bool,
    choices: &SiftF2Choices,
    budget: usize,
    plan: &mut CColSample,
) -> Result<u32, SiftError> {
    unsafe {
        let auto_pending = index_facts(index)?.auto_pending;
        let sampled = auto_pending || choices.paths;
        if sampled {
            sift_f2_progress_phase(SIFT_F2_PHASE_SAMPLE);
            *plan = sample_plan(heap, budget, concurrent)?;
        }
        Ok(guard(|| {
            if sampled {
                sift_col_sample_collect(heap, &mut *ptr::from_mut(plan).cast(), budget / 4);
            }
            let pending = sift_f2_resolve_auto(heap, index, &*ptr::from_ref(plan).cast());
            let lookup = (crate::host::bindings().scope.sift_list_lookup_source)(index.as_ptr());
            (crate::host::bindings().scope.sift_list_lookup_ddl)(&raw const lookup);
            pending
        })?)
    }
}

/// Frees the sample and starts the scan of the heap.
pub unsafe fn sift_r3_bld_ambuild_after_ranges_try(
    _index: &HostRel,
    sample_cx: sift_pg_base::pg::PgMemCtx<'_>,
    heap: &HostRel,
) -> Result<(), SiftError> {
    let sample_cx = sample_cx.into_raw();
    Ok(guard(|| unsafe {
        (crate::host::bindings().crt.sift_mem_delete_release)(sample_cx);
        sift_bl_note_init_lsn(pg::GetXLogInsertRecPtr());
        (crate::host::bindings().crt.sift_progress_build_phase)(c"scan".as_ptr(), 0);
        sift_f2_progress_heap(heap);
        sift_f2_progress_phase(SIFT_F2_PHASE_SCAN);
    })?)
}

pub unsafe fn sift_r3_bld_ambuild_epilogue_try(
    heap: &HostRel,
    index: &HostRel,
    info: &mut sift_pg_sys::pg::IndexInfo,
    res_in: &CIndexBuildResult,
    start: i64,
    choices: SiftF2Choices,
    tiny: bool,
    fused: u32,
) -> Result<(), SiftError> {
    unsafe {
        let (scoped, standby_blocks) = build_scopes(heap, index, info.ii_Concurrent, fused)?;
        sift_fsm_mark_clean_init(index);
        if tiny || scoped {
            let _ = sift_compact_pack_tails(index.as_ptr());
        }
        if standby_blocks {
            reclaim_rel(index, false, false)?;
        }
        tail_shrink(index, false)?;
        if info.ii_Concurrent {
            crate::f2::manifest::core_f2_wrap::sift_f2_pg_point(c"sift-col-index-build-done")?;
        }
        finish_index(heap, index, info.ii_Concurrent, res_in, start, choices)?;
        if !info.ii_Concurrent {
            request_derived(index, BaseChange::REBUILT)?;
        }
        Ok(())
    }
}

/// Builds the scope summaries that the build has not written with the parts, and says whether the index has any and
/// whether a standby holds back the blocks at the end of the relation.
unsafe fn build_scopes(
    heap: &HostRel,
    index: &HostRel,
    concurrent: bool,
    fused: u32,
) -> Result<(bool, bool), SiftError> {
    Ok(guard(|| unsafe {
        let pending = (crate::host::bindings().scope.sift_f2_scoped)(index.as_ptr())
            && !pg::IsBinaryUpgrade
            && (crate::host::bindings().scope.sift_f2_scope_pending)(index.as_ptr(), fused);
        if pending && (!concurrent || (crate::host::bindings().scope.sift_f2_scope_prebuildable)(index.as_ptr())) {
            sift_f2_progress_scopes(heap.as_ptr(), index.as_ptr());
            if concurrent {
                (crate::host::bindings().scope.sift_f2_scope_prebuild)(heap.as_ptr(), index.as_ptr(), fused);
            } else {
                (crate::host::bindings().scope.sift_f2_scope_build)(heap.as_ptr(), index.as_ptr(), fused);
            }
            sift_f2_progress_scopes_done(heap.as_ptr(), index.as_ptr());
        }
        (
            (crate::host::bindings().scope.sift_f2_scoped)(index.as_ptr()),
            (crate::host::bindings().maint.sift_maint_standby_blocks_tail)(),
        )
    })?)
}

/// Reports the build, installs change tracking and connects the index.
unsafe fn finish_index(
    heap: &HostRel,
    index: &HostRel,
    concurrent: bool,
    result: &CIndexBuildResult,
    start: i64,
    choices: SiftF2Choices,
) -> Result<(), SiftError> {
    guard(|| unsafe {
        (crate::host::bindings().agg.sift_col_plan_synopsis_refresh)(index.as_ptr(), false, false);
        if concurrent {
            let mode = pg::ShareRowExclusiveLock as pg::LOCKMODE;
            sift_bl_note_cic_tail(pg::CheckRelationLockedByMe(heap.as_ptr().cast(), mode, true));
        }
        sift_f2_say_build(heap, index, start, result.index_tuples as u64, choices);
    })?;
    call_host(|err| unsafe { sift_bl_build_gate_try(err) })?;
    Ok(guard(|| unsafe {
        if concurrent && (crate::host::bindings().scope.sift_f2_scoped)(index.as_ptr()) {
            sift_scope_resolve(heap.as_ptr(), index.as_ptr(), true, SIFT_JOURNAL_EMPTY);
        }
        sift_scope_start(heap.as_ptr(), index.as_ptr(), concurrent);
        if (crate::host::bindings().f1.sift_col_track_on)(index.as_ptr()) && !sift_col_track_awaits_update() {
            (crate::host::bindings().crt.sift_progress_build_phase)(c"track".as_ptr(), 0);
            sift_f2_progress_phase(SIFT_F2_PHASE_TRACK);
            sift_f2_track_install(heap, index, concurrent);
            if !concurrent {
                sift_f2_track_seal(heap, index);
            }
        }
        sift_f2_connect_build(heap.as_ptr(), index.as_ptr());
        (crate::host::bindings().maint.sift_maint_record_build)(index.oid());
        (crate::host::bindings().crt.sift_progress_build_end)();
    })?)
}

pub unsafe fn sift_r3_bld_ambuildempty_try(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let f = sift_f2_rel(index.as_ptr());
        let facts = index_facts(index)?;
        let deferred = facts.paths_pending || facts.auto_pending;
        let pending = if deferred { SIFT_META_FLAG_AUTO_PENDING } else { 0 };
        let flags = (if (*f).nkey() == 0 { SIFT_META_FLAG_UNKEYED } else { 0 }) | pending;
        Ok(guard(|| {
            sift_col_meta_init_fork(index.as_ptr(), SIFT_AM_COL, facts.track_deletes, facts.schema_hash, flags)
        })?)
    }
}
