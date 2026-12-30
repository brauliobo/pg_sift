use crate::eval_abi::CSiftGroupCounts;
use crate::index_access::host::build::{Bm25aCScanPlanInfo, Bm25aColDesc};
pub(crate) use crate::index_access::host::facet::*;
use crate::index_access::requests;
use crate::index_access::requests::Request;
use core::ffi::{c_int, c_void};
use sift_abi::{HostPlannerInfo, HostRel, HostRelOptInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[repr(C)]
pub(crate) struct CScanPg {
    _private: [u8; 0],
}
unsafe extern "C" {
    fn bm25a_csc_fill_slot(h: *mut CScanPg, sc: f32, max_sc: f32) -> *mut sift_abi::HostSlot;
    pub(crate) fn bm25a_cscan_exec_leaf_try(
        node: *mut sift_abi::PgNode,
        indexoid: u32,
        pg_handles: *mut CScanPg,
        scan_next_cb: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        epq_cb: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        epq_active_out: *mut bool,
        slot_out: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_begin_leaf_try(
    node: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
    info_out: *mut Bm25aCScanPlanInfo,
    pg_handles_out: *mut *mut crate::index_access::scan_exec::CScanHead,
    cols_out: *mut Bm25aColDesc,
    cols_cap: c_int,
    limit_vals_out: *mut i64,
    limit_nulls_out: *mut bool,
    limit_n_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = requests::InitScan {
        flags: i64::from(eflags),
        count: i64::from(cols_cap),
        node: node.cast(),
        estate: estate.cast(),
        scan: info_out.cast(),
        context: cols_out.cast(),
        index: limit_vals_out.cast(),
        heap: limit_nulls_out.cast(),
        ..Default::default()
    };
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *pg_handles_out = a.slot.cast();
            *limit_n_out = a.limit as c_int;
        }
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_rescan_leaf(
    pg_handles: *mut crate::index_access::scan_exec::CScanHead,
    node: *mut sift_abi::PgNode,
) {
    let a = requests::Rescan {
        scan: pg_handles.cast(),
        state: node.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_cscan_fill_slot_try(
    pg_handles: *mut crate::index_access::scan_exec::CScanHead,
    score: f32,
    max_score: f32,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `pg_handles` is the head of a live `CScanPg`; `bm25a_csc_fill_slot` runs inside `guarded_call`.
    crate::index_access::guarded_call(|| unsafe {
        bm25a_csc_fill_slot(pg_handles.cast(), score, max_score).cast()
    })
}
pub(crate) unsafe fn bm25a_cscan_count_slot_try(
    pg_handles: *mut crate::index_access::scan_exec::CScanHead,
    grouped: bool,
    gcounts: *const CSiftGroupCounts,
    idx: c_int,
    scalar_n: i64,
) -> Result<*mut c_void, SiftError> {
    let a = unsafe {
        requests::CountSlot {
            index: i64::from(idx),
            count: scalar_n,
            found: grouped,
            scan: pg_handles.cast(),
            counts: crate::host::ffi_input(gcounts),
            ..Default::default()
        }
        .invoke()
    }?;
    Ok(a.slot.cast())
}
pub(crate) unsafe fn bm25a_cscan_count_tuples(
    pg_handles: *mut crate::index_access::scan_exec::CScanHead,
    n: i64,
) {
    let a = requests::CountTuples {
        count: n,
        scan: pg_handles.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_cscan_epq_fetch_try(
    pg_handles: *mut crate::index_access::scan_exec::CScanHead,
) -> Result<bool, SiftError> {
    let a = unsafe {
        requests::FetchEpq {
            scan: pg_handles.cast(),
            ..Default::default()
        }
        .invoke()
    }?;
    Ok(a.found)
}
pub(crate) unsafe fn bm25a_cscan_attr_append(
    pg_handles: *mut crate::index_access::scan_exec::CScanHead,
    col: c_int,
    set: *mut i64,
    nset: c_int,
) {
    let a = requests::AppendAttribute {
        column: i64::from(col),
        kind: i64::from(nset),
        scan: pg_handles.cast(),
        data: set.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) use crate::index_access::scan_exec::cscan_keyed_row_bytes_rs as bm25a_cscan_keyed_row_bytes;
pub(crate) use crate::rank_search::sift_rank_next_k as bm25a_cscan_rank_next_k;
pub(crate) unsafe fn bm25a_fb_plan_leaf_try(
    root: *mut HostPlannerInfo,
    rel: *mut HostRelOptInfo,
    _best: *mut c_void,
    _tlist: *mut c_void,
    clauses: *mut sift_abi::PgList,
    n_out: &mut c_int,
    levels: *mut u32,
    pseudo: *mut bool,
    rscore: *mut bool,
    cap: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = requests::PlanClauses {
        capacity: i64::from(cap),
        root: root.cast(),
        relation: rel.cast(),
        clauses: clauses.cast(),
        security_levels: levels.cast(),
        pseudo: pseudo.cast(),
        reads_score: rscore.cast(),
        ..Default::default()
    };
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *n_out = a.count as c_int;
    }
    st
}
pub(crate) unsafe fn bm25a_fb_publish_leaf_try(
    root: *mut HostPlannerInfo,
    rel: *mut HostRelOptInfo,
) -> Result<(f64, f64, f64, f64, f64), SiftError> {
    let a = unsafe {
        requests::CostScan::run_ok(|a| {
            a.root = root.cast();
            a.relation = rel.cast();
        })
    }?;
    Ok((
        a.total_cost,
        a.tuples,
        a.rows,
        a.operator_cost,
        f64::from_bits(a.tuple_cost_bits),
    ))
}
pub(crate) unsafe fn bm25a_fb_publish_finish_try(
    rel: *mut HostRel,
    startup: f64,
    total: f64,
) -> Result<(), SiftError> {
    unsafe {
        requests::PublishPath {
            startup,
            total,
            relation: rel.cast(),
        }
        .invoke()
    }?;
    Ok(())
}
