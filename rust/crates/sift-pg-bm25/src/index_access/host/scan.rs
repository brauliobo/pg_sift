use crate::eval_abi::CSiftGroupCounts;
use crate::index_access::host::build::{Bm25aCScanPlanInfo, Bm25aColDesc};
pub(crate) use crate::index_access::host::facet::*;
use crate::index_access::host::system::{Bm25aCall, leaf_try};
use core::ffi::{c_int, c_void};
use sift_abi::{HostPlannerInfo, HostRel, HostRelOptInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
unsafe extern "C" {
    pub(crate) fn bm25a_leaf_cscan(
        op: c_int,
        a: *mut Bm25aCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_leaf_fb(op: c_int, a: *mut Bm25aCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn bm25a_leaf_facet(
        op: c_int,
        a: *mut Bm25aCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_cscan_exec_leaf_try(
        node: *mut c_void,
        indexoid: u32,
        pg_handles: *mut c_void,
        scan_next_cb: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        epq_cb: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        epq_active_out: *mut bool,
        slot_out: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
/* ---- CScan / Keyed / Fallback leaves (bm25a_leaf_cscan) ---- */
pub(crate) struct Bm25aCscanBeginLeafTryArgs<'a0, 'a1, 'a2> {
    pub(crate) node: *mut c_void,
    pub(crate) estate: *mut sift_abi::PgExecutorState,
    pub(crate) eflags: c_int,
    pub(crate) info_out: *mut Bm25aCScanPlanInfo,
    pub(crate) pg_handles_out: &'a0 mut *mut c_void,
    pub(crate) cols_out: *mut Bm25aColDesc,
    pub(crate) cols_cap: c_int,
    pub(crate) limit_vals_out: *mut i64,
    pub(crate) limit_nulls_out: *mut bool,
    pub(crate) limit_n_out: &'a1 mut c_int,
    pub(crate) err: &'a2 mut SiftErrBuf,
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
    }: Bm25aCscanBeginLeafTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut a = Bm25aCall::new((
            node,
            estate,
            info_out,
            cols_out,
            limit_vals_out,
            limit_nulls_out,
        ));
        a.i[0] = i64::from(eflags);
        a.i[1] = i64::from(cols_cap);
        let st = bm25a_leaf_cscan(0, &mut a, err);
        if st == SiftStatus::Ok {
            *pg_handles_out = a.p[6];
            *limit_n_out = a.i[2] as i32;
        }
        st
    }
}
pub(crate) unsafe fn bm25a_cscan_rescan_leaf(pg_handles: *mut c_void, node: *mut c_void) {
    let a = Bm25aCall::new((pg_handles, node));
    unsafe { a.invoke_infallible(bm25a_leaf_cscan, 2) };
}
pub(crate) unsafe fn bm25a_cscan_fill_slot_try(
    pg_handles: *mut c_void,
    score: f32,
    max_score: f32,
) -> Result<*mut c_void, SiftError> {
    let a = unsafe {
        Bm25aCall::new((pg_handles,))
            .floats([f64::from(score), f64::from(max_score)])
            .invoke(bm25a_leaf_cscan, 5)
    }?;
    Ok(a.p[1])
}
pub(crate) unsafe fn bm25a_cscan_count_slot_try(
    pg_handles: *mut c_void,
    grouped: bool,
    gcounts: *const CSiftGroupCounts,
    idx: c_int,
    scalar_n: i64,
) -> Result<*mut c_void, SiftError> {
    let a = unsafe {
        Bm25aCall::new((pg_handles, gcounts.cast_mut()))
            .flags([grouped])
            .ints([i64::from(idx), scalar_n])
            .invoke(bm25a_leaf_cscan, 14)
    }?;
    Ok(a.p[2])
}
pub(crate) unsafe fn bm25a_cscan_count_tuples(pg_handles: *mut c_void, n: i64) {
    let a = Bm25aCall::new((pg_handles,)).ints([n]);
    unsafe { a.invoke_infallible(bm25a_leaf_cscan, 15) };
}
pub(crate) unsafe fn bm25a_cscan_epq_fetch_try(pg_handles: *mut c_void) -> Result<bool, SiftError> {
    let a = unsafe { Bm25aCall::new((pg_handles,)).invoke(bm25a_leaf_cscan, 16) }?;
    Ok(a.b[0])
}
pub(crate) unsafe fn bm25a_cscan_attr_append(
    pg_handles: *mut c_void,
    col: c_int,
    set: *mut i64,
    nset: c_int,
) {
    let a = Bm25aCall::new((pg_handles, set)).ints([i64::from(col), i64::from(nset)]);
    unsafe { a.invoke_infallible(bm25a_leaf_fb, 20) };
}
pub(crate) use crate::index_access::scan_exec::cscan_keyed_row_bytes_rs as bm25a_cscan_keyed_row_bytes;
pub(crate) use crate::rank_search::sift_rank_next_k as bm25a_cscan_rank_next_k;
pub(crate) struct Bm25aFbPlanLeafTryArgs<'a0, 'a1> {
    pub(crate) root: *mut HostPlannerInfo,
    pub(crate) rel: *mut HostRelOptInfo,
    pub(crate) best: *mut c_void,
    pub(crate) tlist: *mut c_void,
    pub(crate) clauses: *mut c_void,
    pub(crate) n_out: &'a0 mut c_int,
    pub(crate) levels: *mut u32,
    pub(crate) pseudo: *mut bool,
    pub(crate) rscore: *mut bool,
    pub(crate) cap: c_int,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_fb_plan_leaf_try(
    Bm25aFbPlanLeafTryArgs {
        root,
        rel,
        best,
        tlist,
        clauses,
        n_out,
        levels,
        pseudo,
        rscore,
        cap,
        err,
    }: Bm25aFbPlanLeafTryArgs<'_, '_>,
) -> SiftStatus {
    let mut a = Bm25aCall::new((root, rel, best, tlist, clauses, levels, pseudo, rscore));
    a.i[0] = i64::from(cap);
    let st = unsafe { bm25a_leaf_fb(27, &mut a, err) };
    if st == SiftStatus::Ok {
        *n_out = a.i[1] as i32;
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
        leaf_try(
            bm25a_leaf_fb,
            29,
            err,
            |a| {
                a.p[0] = root.cast();
                a.p[1] = rel.cast();
            },
            |a| {
                *seq_total_out = a.f[0];
                *rel_tuples_out = a.f[1];
                *rel_rows_out = a.f[2];
                *cpu_op_out = a.f[3];
                *cpu_tuple_out = f64::from_bits(a.u[0]);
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
        Bm25aCall::new((rel,))
            .floats([startup, total])
            .invoke(bm25a_leaf_fb, 30)
    }?;
    Ok(())
}
