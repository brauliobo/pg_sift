use crate::eval_abi::CSiftGroupCounts;
use crate::index_access::host::build::{Bm25aCScanPlanInfo, Bm25aColDesc};
use crate::index_access::requests;
use crate::index_access::requests::Request;
use crate::index_access::scan_exec::ScanHandles;
use core::ffi::{c_int, c_void};
use sift_abi::{HostPlannerInfo, HostRel, HostRelOptInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[repr(C)]
pub(crate) struct CScanPg {
    _changed_by_host: core::cell::UnsafeCell<[u8; 0]>,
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
pub(crate) unsafe fn bm25a_cscan_begin_leaf_try(
    node: &sift_abi::PgNode,
    estate: &sift_abi::PgExecutorState,
    eflags: c_int,
    info: &mut Bm25aCScanPlanInfo,
    cols: &mut [Bm25aColDesc],
    limits: &mut [i64; 2],
    nulls: &mut [bool; 2],
) -> Result<(ScanHandles, usize), SiftError> {
    let a = unsafe {
        requests::InitScan::run_ok(|r| {
            r.flags = i64::from(eflags);
            r.count = cols.len() as i64;
            r.node = node.as_ptr();
            r.estate = estate.as_ptr().cast();
            r.scan = core::ptr::from_mut(info).cast();
            r.context = cols.as_mut_ptr().cast();
            r.index = limits.as_mut_ptr().cast();
            r.heap = nulls.as_mut_ptr().cast();
        })
    }?;
    Ok((ScanHandles::new(a.slot.cast())?, a.limit.max(0) as usize))
}
pub(crate) unsafe fn bm25a_cscan_rescan_leaf(
    pg_handles: &ScanHandles,
    node: &sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe { requests::Rescan { scan: pg_handles.as_ptr().cast(), state: node.as_ptr().cast() }.invoke() }.map(drop)
}
pub(crate) unsafe fn bm25a_cscan_fill_slot_try(
    pg_handles: &ScanHandles,
    score: f32,
    max_score: f32,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `pg_handles` is the head of a live `CScanPg`; `bm25a_csc_fill_slot` runs inside `guarded_call`.
    crate::index_access::guarded_call(|| unsafe {
        bm25a_csc_fill_slot(pg_handles.as_ptr().cast(), score, max_score).cast()
    })
}
pub(crate) unsafe fn bm25a_cscan_count_slot_try(
    pg_handles: &ScanHandles,
    grouped: bool,
    gcounts: &CSiftGroupCounts,
    idx: c_int,
    scalar_n: i64,
) -> Result<*mut c_void, SiftError> {
    let a = unsafe {
        requests::CountSlot {
            index: i64::from(idx),
            count: scalar_n,
            found: grouped,
            scan: pg_handles.as_ptr().cast(),
            counts: crate::host::ffi_input(gcounts),
            ..Default::default()
        }
        .invoke()
    }?;
    Ok(a.slot.cast())
}
pub(crate) unsafe fn bm25a_cscan_count_tuples(pg_handles: &ScanHandles, n: i64) -> Result<(), SiftError> {
    let a = requests::CountTuples { count: n, scan: pg_handles.as_ptr().cast() };
    unsafe { a.invoke() }.map(drop)
}
pub(crate) unsafe fn bm25a_cscan_epq_fetch_try(pg_handles: &ScanHandles) -> Result<bool, SiftError> {
    let a = unsafe { requests::FetchEpq { scan: pg_handles.as_ptr().cast(), ..Default::default() }.invoke() }?;
    Ok(a.found)
}
pub(crate) unsafe fn bm25a_cscan_attr_append(
    pg_handles: &ScanHandles,
    col: c_int,
    set: sift_pg_base::pg::PgSlice<'_, i64>,
) -> Result<(), SiftError> {
    let a = requests::AppendAttribute {
        column: i64::from(col),
        kind: set.len() as i64,
        scan: pg_handles.as_ptr().cast(),
        data: set.into_raw().cast(),
    };
    unsafe { a.invoke() }.map(drop)
}
pub(crate) use crate::index_access::scan_exec::cscan_keyed_row_bytes_rs as bm25a_cscan_keyed_row_bytes;
pub(crate) use crate::rank_search::sift_rank_next_k as bm25a_cscan_rank_next_k;
pub(crate) unsafe fn bm25a_fb_plan_leaf_try(
    root: &HostPlannerInfo,
    rel: &HostRelOptInfo,
    clauses: Option<&sift_abi::PgList>,
    levels: &mut [u32],
    pseudo: &mut [bool],
    rscore: &mut [bool],
) -> Result<usize, SiftError> {
    let request = requests::PlanClauses {
        capacity: levels.len().min(pseudo.len()).min(rscore.len()) as i64,
        root: root.as_ptr().cast(),
        relation: rel.as_ptr().cast(),
        clauses: clauses.map_or(core::ptr::null_mut(), |list| list.as_ptr().cast()),
        security_levels: levels.as_mut_ptr().cast(),
        pseudo: pseudo.as_mut_ptr().cast(),
        reads_score: rscore.as_mut_ptr().cast(),
        ..Default::default()
    };
    Ok(unsafe { request.invoke() }?.count as usize)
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
    Ok((a.total_cost, a.tuples, a.rows, a.operator_cost, f64::from_bits(a.tuple_cost_bits)))
}
pub(crate) unsafe fn bm25a_fb_publish_finish_try(rel: &HostRel, startup: f64, total: f64) -> Result<(), SiftError> {
    unsafe { requests::PublishPath { startup, total, relation: rel.as_ptr().cast() }.invoke() }?;
    Ok(())
}
