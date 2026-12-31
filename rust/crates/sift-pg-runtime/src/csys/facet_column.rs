use super::store::sift_store_ops_may_own;
use crate::crt::host::store::sift_store_ops_for_oid;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_agg_exec::abi::spec::{CSiftHybridBatch, CSiftHybridOps, CSiftHybridScan};
use sift_pg_agg_exec::abi::win_topn::{CSiftStoreOps, CSiftStoreSchema};
use sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined;
use sift_pg_agg_plan_cold::plan::quarantine::orch::sift_quarantine_planned;
use sift_pg_base::abi::engine::SiftTidBridge;
use sift_pg_base::abi::shared_types::CColView;
use sift_pg_bm25::bm25::{FacetBatch, FacetStore, FacetVisit};
use sift_pg_col::am::index_api::sift_col_rel;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::host::types::SiftColSchema;
use sift_pg_sys::pg;

/// The store of a relation, when a scan of one of its columns can look up the rows of a search.
unsafe fn facet_ops(relation: u32, is_table: bool) -> Option<&'static CSiftStoreOps> {
    // SAFETY: the tables of a store are statics.
    unsafe {
        let ops = sift_store_ops_for_oid(relation, is_table).cast::<CSiftStoreOps>().as_ref()?;
        let hybrid = ops.hybrid.cast::<CSiftHybridOps>().as_ref()?;
        (hybrid.facet_docvalues && hybrid.scan.is_some() && hybrid.fold_begin.is_some()).then_some(ops)
    }
}

unsafe fn holds_text(schema: *const SiftColSchema, leaf: c_int) -> bool {
    // SAFETY: the caller passes a column of the schema.
    unsafe { (*schema).col(leaf as usize).is_some_and(|c| c.store == SIFT_COLS_STR) }
}

/// The column of a table that stores the texts of `attribute`. Its predicates go to `cx`.
///
/// # Safety
/// The table is open, `attribute` is one of its columns, and the call is one that may raise.
pub unsafe fn sift_facet_column_of_table(
    table: *mut HostRel,
    attribute: i16,
    cx: *mut HostMemCtx,
) -> Option<FacetStore> {
    // SAFETY: as the caller promises, and a schema that is there has an entry for each column.
    unsafe {
        if sift_index_quarantined(table) {
            return None;
        }
        let id = (*table.cast::<pg::RelationData>()).rd_id;
        let ops = facet_ops(id, true)?;
        let compile = ops.zone.as_ref()?.compile_quals?;
        let mut schema = CSiftStoreSchema::default();
        if !ops.schema?(id, true, &raw mut schema) || c_int::from(attribute) > schema.natts {
            return None;
        }
        let leaf = *schema.att_first.add(attribute as usize);
        if leaf < 0 || !holds_text(schema.leaves.cast(), leaf) {
            return None;
        }
        let quals = compile(table.cast(), ptr::null_mut(), ptr::null_mut(), cx);
        Some(FacetStore { ops: ptr::from_ref(ops).cast(), quals, leaf })
    }
}

/// The column of an index that stores the texts of `attribute` of its table.
///
/// # Safety
/// The index is open, and the call is one that may raise.
pub unsafe fn sift_facet_column_of_index(index: *mut HostRel, attribute: i16) -> Option<FacetStore> {
    let relation = index.cast::<pg::RelationData>();
    // SAFETY: as the caller promises, and an index has a key and a first column for each attribute.
    unsafe {
        let form = (*relation).rd_index;
        if !(*form).indisvalid
            || !(*form).indisready
            || !pg::heap_attisnull((*relation).rd_indextuple, pg::Anum_pg_index_indpred as c_int, ptr::null_mut())
            || !sift_store_ops_may_own((*(*relation).rd_rel).relam, false)
        {
            return None;
        }
        if sift_index_quarantined(index) {
            sift_quarantine_planned(index);
            return None;
        }
        let ops = facet_ops((*relation).rd_id, false)?;
        let keys = (&raw const (*form).indkey.values).cast::<i16>();
        let columns = sift_col_rel(index).cast::<CSiftColRel>();
        (0..(*form).indnatts as usize)
            .map(|at| (*keys.add(at), *(*columns).first.add(at + 1)))
            .find(|&(key, leaf)| key == attribute && holds_text((*columns).schema, leaf))
            .map(|(_, leaf)| FacetStore { ops: ptr::from_ref(ops).cast(), quals: ptr::null_mut(), leaf })
    }
}

struct Visit<'a, 'v> {
    leaf: usize,
    visit: &'a mut FacetVisit<'v>,
}

unsafe extern "C" fn visit_batch(visit: *mut c_void, batch: *const CSiftHybridBatch) {
    // SAFETY: the scan passes what it got, and a batch whose columns live for the call.
    unsafe {
        let (visit, batch) = (&mut *visit.cast::<Visit<'_, '_>>(), &*batch);
        let column = &*batch.cols.cast::<CColView>().add(visit.leaf);
        (visit.visit)(&FacetBatch { count: batch.n.max(0) as usize, rows: batch.tid, live: batch.live, column });
    }
}

/// Reads the column for the rows of `rows`, with the active snapshot.
///
/// # Safety
/// `store` is a column of the open index, or of the table without one, and the call is one that may raise.
pub unsafe fn sift_facet_scan_column(
    table: *mut HostRel,
    index: *mut HostRel,
    store: &FacetStore,
    rows: *const SiftTidBridge,
    mut visit: FacetVisit<'_>,
) {
    let mut visit = Visit { leaf: store.leaf as usize, visit: &mut visit };
    // SAFETY: as the caller promises, and a store with such a column has a scan.
    unsafe {
        let scan = CSiftHybridScan {
            heap: table,
            index,
            snap: pg::GetActiveSnapshot().cast(),
            keys: ptr::null_mut(),
            nkeys: 0,
            ext_preds: ptr::null(),
            n_ext_preds: 0,
            leaves: &raw const store.leaf,
            nleaves: 1,
            bridge: rows,
            granules_seen: ptr::null_mut(),
            granules_skipped: ptr::null_mut(),
            parts_skipped: ptr::null_mut(),
            heap_decide: false,
            quals: store.quals.cast(),
        };
        let hybrid = (*store.ops.cast::<CSiftStoreOps>()).hybrid.cast::<CSiftHybridOps>();
        if let Some(run) = (*hybrid).scan {
            run(&raw const scan, visit_batch, (&raw mut visit).cast());
        }
    }
}
