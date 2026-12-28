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
pub(crate) struct Bm25aCscanBeginLeafTryArgs<'a0, 'a1> {
    pub(crate) node: *mut sift_abi::PgNode,
    pub(crate) estate: *mut sift_abi::PgExecutorState,
    pub(crate) eflags: c_int,
    pub(crate) info_out: *mut Bm25aCScanPlanInfo,
    pub(crate) pg_handles_out: *mut *mut crate::index_access::scan_exec::CScanHead,
    pub(crate) cols_out: *mut Bm25aColDesc,
    pub(crate) cols_cap: c_int,
    pub(crate) limit_vals_out: *mut i64,
    pub(crate) limit_nulls_out: *mut bool,
    pub(crate) limit_n_out: &'a0 mut c_int,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_cscan_begin_leaf_try(
    Bm25aCscanBeginLeafTryArgs {
        node,
        estate,
        eflags,
        info_out,
        pg_handles_out,
        cols_out,
        cols_cap,
        limit_vals_out,
        limit_nulls_out,
        limit_n_out,
        err,
    }: Bm25aCscanBeginLeafTryArgs<'_, '_>,
) -> SiftStatus {
    let mut a = sift_pg_base::req!(requests::InitScan; node: node.cast(), estate: estate.cast(), scan: info_out.cast(), context: cols_out.cast(), index: limit_vals_out.cast(), heap: limit_nulls_out.cast());
    a.flags = i64::from(eflags);
    a.count = i64::from(cols_cap);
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
    let request = sift_pg_base::req!(requests::FillSlot; score: f64::from(score), max_score: f64::from(max_score), scan: pg_handles.cast());
    let a = unsafe { request.invoke() }?;
    Ok(a.slot.cast())
}
pub(crate) unsafe fn bm25a_cscan_count_slot_try(
    pg_handles: *mut crate::index_access::scan_exec::CScanHead,
    grouped: bool,
    gcounts: *const CSiftGroupCounts,
    idx: c_int,
    scalar_n: i64,
) -> Result<*mut c_void, SiftError> {
    let request = sift_pg_base::req!(requests::CountSlot; index: i64::from(idx), count: scalar_n, found: grouped, scan: pg_handles.cast(), counts: gcounts.cast_mut().cast());
    let a = unsafe { request.invoke() }?;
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
    let request = sift_pg_base::req!(requests::FetchEpq; scan: pg_handles.cast());
    let a = unsafe { request.invoke() }?;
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
    let mut a = sift_pg_base::req!(requests::PlanClauses; root: root.cast(), relation: rel.cast(), clauses: clauses.cast(), security_levels: levels.cast(), pseudo: pseudo.cast(), reads_score: rscore.cast());
    a.capacity = i64::from(cap);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *n_out = a.count as c_int;
    }
    st
}
pub(crate) struct Bm25aFbPublishLeafTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) root: *mut HostPlannerInfo,
    pub(crate) rel: *mut HostRelOptInfo,
    pub(crate) seq_total_out: &'a0 mut f64,
    pub(crate) rel_tuples_out: &'a1 mut f64,
    pub(crate) rel_rows_out: &'a2 mut f64,
    pub(crate) cpu_op_out: &'a3 mut f64,
    pub(crate) cpu_tuple_out: &'a4 mut f64,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_fb_publish_leaf_try(
    Bm25aFbPublishLeafTryArgs {
        root,
        rel,
        seq_total_out,
        rel_tuples_out,
        rel_rows_out,
        cpu_op_out,
        cpu_tuple_out,
        err,
    }: Bm25aFbPublishLeafTryArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        requests::CostScan::run(
            err,
            |a| {
                a.root = root.cast();
                a.relation = rel.cast();
            },
            |a| {
                *seq_total_out = a.total_cost;
                *rel_tuples_out = a.tuples;
                *rel_rows_out = a.rows;
                *cpu_op_out = a.operator_cost;
                *cpu_tuple_out = f64::from_bits(a.tuple_cost_bits);
            },
        )
    }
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
