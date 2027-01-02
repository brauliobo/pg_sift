//! The scan of the heap that a build reads, and the sample it takes to choose its options.

use crate::f2::manifest::fsm::rt_release::sift_fsm_cache_discard_rel;
use crate::f2::manifest::mf::rt_parts::sift_manifest_anchor_forget;
use crate::f2::storage::build::bl::sift_bl_note_sample_bytes;
use crate::f2::storage::build::core::build::CColSample;
use crate::f2::storage::l0::gbuf::pin_cache::sift_f2_gbuf_forget;
use crate::f2::storage::l0::ops::stage_exports::sift_r3_stage_discard;
use crate::f2::storage::l0::uniq::cache::sift_uniq_filters_forget;
use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
use crate::f2::storage::root::cache::sift_plan_cache_forget;
use crate::f2::storage::root::plan::order::sift_col_sample_visit;
use crate::f2::storage::root::tail::prims::sift_tail_invalidate;
use crate::f2::storage::tier::policy::sift_tier_refs_forget;
use crate::guard::call_host;
use crate::storage::build::core::build::{Build, BuildSample, ScanRow};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{RelFields as _, guard};
use sift_pg_sys::pg;

pub fn sift_r3_bld_table_index_scan_try(
    heap: &HostRel,
    index: &HostRel,
    info: &mut sift_pg_sys::pg::IndexInfo,
    progress: bool,
    build: &mut Build<'_>,
    scan: Option<&sift_abi::HostIndexScan>,
) -> Result<f64, SiftError> {
    Ok(guard(|| unsafe {
        let (heap, index) = (heap.as_ptr().cast(), index.as_ptr().cast());
        let scan = scan.map_or(ptr::null_mut(), sift_abi::HostIndexScan::as_ptr);
        pg::table_index_build_scan(
            heap,
            index,
            ptr::from_mut(info),
            progress,
            Some(build_tuple),
            ptr::from_mut(build).cast(),
            scan.cast(),
        )
    })?)
}

unsafe extern "C-unwind" fn build_tuple(
    _: pg::Relation,
    tid: pg::ItemPointer,
    values: *mut pg::Datum,
    isnull: *mut bool,
    alive: bool,
    build: *mut c_void,
) {
    unsafe {
        let build = &mut *build.cast::<Build<'_>>();
        let n = (*build.index).column_count();
        let row = ScanRow {
            tid: &*tid.cast(),
            values: crate::guard::opt_slice(values.cast(), n),
            isnull: crate::guard::opt_slice(isnull, n),
        };
        pg_global::result(|| build.add(row, alive));
    }
}

/// The size of the heap and of its TOAST table, and how many rows the planner expects.
pub fn sift_r3_bld_sample_plan_try(
    heap: &HostRel,
    pages_out: &mut u32,
    tuples_out: &mut f64,
    toast_pages_out: &mut u32,
) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        let rel: pg::Relation = heap.as_ptr().cast();
        let (mut estimate, mut visible) = (0, 0.0);
        pg::table_relation_estimate_size(rel, &mut estimate, tuples_out, &mut visible);
        *pages_out = pg::RelationGetNumberOfBlocks(rel);
        *toast_pages_out = 0;
        let toast = (*(*rel).rd_rel).reltoastrelid;
        if toast != pg::InvalidOid {
            let toasted = pg::table_open(toast, pg::AccessShareLock as pg::LOCKMODE);
            *toast_pages_out = pg::RelationGetNumberOfBlocks(toasted);
            pg::table_close(toasted, pg::AccessShareLock as pg::LOCKMODE);
        }
    })?)
}

struct SampleContext<'a, 'b, 'r> {
    sample: &'a mut BuildSample<'b, 'r>,
    info: &'a mut pg::IndexInfo,
    estate: *mut pg::EState,
    econtext: *mut pg::ExprContext,
    predicate: *mut pg::ExprState,
}

pub fn sift_r3_bld_sample_visit_try(
    heap: &HostRel,
    info: &mut sift_pg_sys::pg::IndexInfo,
    plan: &CColSample,
    sample: &mut BuildSample<'_, '_>,
    sample_cx: &sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        let estate = pg::CreateExecutorState();
        let econtext = pg::GetPerTupleExprContext(estate);
        let predicate = pg::ExecPrepareQual((*info).ii_Predicate, estate);
        let mut context = SampleContext { sample, info, estate, econtext, predicate };
        sift_col_sample_visit(
            heap.as_ptr(),
            ptr::from_ref(plan).cast(),
            sample_slot,
            ptr::from_mut(&mut context).cast(),
        );
        pg::FreeExecutorState(estate);
        (*info).ii_ExpressionsState = ptr::null_mut();
        sift_bl_note_sample_bytes(sample_cx.as_ptr());
    })?)
}

/// Adds the key of a row of the sample; says whether the row is one of the index.
unsafe extern "C" fn sample_slot(slot: *mut c_void, range: c_int, context: *mut c_void) -> bool {
    unsafe {
        let context = &mut *context.cast::<SampleContext<'_, '_, '_>>();
        let slot: *mut pg::TupleTableSlot = slot.cast();
        let mut values: [pg::Datum; pg::INDEX_MAX_KEYS as usize] = [0; pg::INDEX_MAX_KEYS as usize];
        let mut isnull = [false; pg::INDEX_MAX_KEYS as usize];
        (*context.econtext).ecxt_scantuple = slot;
        pg::MemoryContextReset((*context.econtext).ecxt_per_tuple_memory);
        if !pg::ExecQual(context.predicate, context.econtext) {
            return false;
        }
        pg::FormIndexDatum(context.info, slot, context.estate, values.as_mut_ptr(), isnull.as_mut_ptr());
        let n = context.sample.width();
        let row = ScanRow {
            tid: &*(&raw const (*slot).tts_tid).cast(),
            values: crate::guard::opt_slice(values[..n].as_ptr().cast(), n),
            isnull: &isnull[..n],
        };
        pg_global::result(|| context.sample.add(row, range as usize));
        true
    }
}

pub fn sift_r3_bld_forget_file_try(rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let loc = (*rel.as_ptr()).locator();
        sift_r3_stage_discard(rel)?;
        sift_f2_gbuf_forget(rel);
        sift_fsm_cache_discard_rel(rel);
        sift_manifest_anchor_forget();
        sift_uniq_filters_forget(&loc);
        sift_uniq_shm_release(&loc);
        guard(|| {
            sift_plan_cache_forget(&raw const loc);
            (crate::host::bindings().runtime.sift_shm_manifest_invalidate)((&raw const loc).cast());
        })?;
        call_host(|err| sift_tail_invalidate(rel.as_ptr(), err))?;
        Ok(guard(|| {
            (crate::host::bindings().agg.sift_agg_colstat_forget)((&raw const loc).cast());
            sift_tier_refs_forget(&raw const loc);
            (crate::host::bindings().scope.sift_scope_hot_cache_forget)((&raw const loc).cast());
        })?)
    }
}
