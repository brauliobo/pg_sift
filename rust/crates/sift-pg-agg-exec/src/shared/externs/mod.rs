//! C-ABI data shared by aggregate execution and `sift-ffi` (externs).
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
pub use sift_pg_col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
use sift_pg_core::sys::simd::col_kern::SiftColKernels;
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_f2e_pg_collate_is_c(collid: u32) -> bool;
    pub fn bms_copy(a: *const sift_abi::PgBitmapset) -> *mut sift_abi::PgBitmapset;
    pub fn bms_del_member(a: *mut sift_abi::PgBitmapset, x: c_int) -> *mut sift_abi::PgBitmapset;
    pub fn sift_tgv_gpu_built() -> bool;
    pub fn sift_gpu_pg_reset() -> SiftStatus;
    pub fn sift_gpu_pg_now(now: *mut i64) -> SiftStatus;
    pub fn sift_gpu_pg_cancelled(die_only: i64, cancelled: *mut bool) -> SiftStatus;
    pub fn sift_gpu_pg_idle(shm: *mut sift_abi::handles::SiftGpuShm, mask: u64) -> SiftStatus;
    pub fn sift_gpu_pg_pid(pid: *mut u64) -> SiftStatus;
    pub fn sift_gpu_pg_serve(
        ctx: *mut sift_abi::HostMemCtx,
        callback: *mut u8,
        arg: *mut u8,
        error: *mut SiftErrBuf,
        message: *mut *mut core::ffi::c_char,
        failed: *mut bool,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_exit(code: i64) -> SiftStatus;
    pub fn sift_gpu_pg_topn(
        spec: *const sift_abi::handles::SiftAggTopNSpec,
        keys: *mut i64,
        att: *mut i64,
        ties: *mut bool,
        desc: *mut bool,
        nulls: *mut bool,
        typid: *mut u64,
        rows: *mut u64,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_predicate(
        node: *mut sift_abi::PgNode,
        valid: *mut bool,
        var: *mut *mut sift_abi::handles::Var,
        att: *mut i64,
        value: *mut u64,
        any: *mut bool,
        op: *mut u64,
        collation: *mut u64,
        typid: *mut u64,
        constant: *mut u64,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_null_test(
        test: *mut sift_abi::handles::NullTest,
        valid: *mut bool,
        var: *mut *mut sift_abi::handles::Expr,
        att: *mut i64,
        typid: *mut u64,
        is_null: *mut bool,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_family(
        rel: *mut sift_abi::HostRel,
        index: i64,
        family: *mut u64,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_tag(node: *mut sift_abi::PgNode, tag: *mut i64) -> SiftStatus;
    pub fn sift_gpu_pg_cursor(es: *const sift_abi::handles::EState, eflags: c_int) -> u32;
    pub fn sift_tgv_two_state_tail(st: *mut sift_abi::PgCustomScanState) -> *mut u8;
}
#[cfg(feature = "host-pg")]
sift_pg_base::pg_status! {
    pub fn sift_apc_rank_cxt_new(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char, out: *mut *mut sift_abi::HostMemCtx);
    pub fn sift_gpu_pg_format(rel: *mut sift_abi::HostRel, table: bool, schema: *mut sift_abi::handles::SiftStoreSchema, supported: *mut bool, gpu: *mut *mut sift_abi::handles::SiftGpuOps, rows: *mut f64);
    pub fn sift_gpu_pg_strategy(op: u64, family: u64, strategy: *mut i64, negated: *mut i64);
    pub fn sift_gpu_pg_order(op: u64, collation: u64, valid: *mut bool, binary: *mut bool, strategy: *mut i64);
    pub fn sift_gpu_pg_plan(q: *const sift_abi::handles::SiftGpuQuery, ctx: *mut sift_abi::HostMemCtx, plan: *mut *mut sift_abi::handles::SiftGpuPlan);
    pub fn sift_gpu_pg_free(plan: *mut sift_abi::handles::SiftGpuPlan);
    pub fn sift_gpu_pg_keys(plan: *mut sift_abi::handles::SiftGpuPlan, keys: *mut sift_abi::handles::SiftVkKey);
    pub fn sift_gpu_pg_load(plan: *mut sift_abi::handles::SiftGpuPlan, start: u64, max_group: u64, limit: u64, resident: *mut u8, ok: *mut bool, end: *mut u64, reason: *mut *mut core::ffi::c_char);
    pub fn sift_gpu_pg_tab_key(plan: *mut sift_abi::handles::SiftGpuPlan, first: u64, last: u64, key: *mut sift_abi::handles::SiftVkTabKey);
    pub fn sift_gpu_pg_unload(plan: *mut sift_abi::handles::SiftGpuPlan);
    pub fn sift_gpu_pg_locate(plan: *const sift_abi::handles::SiftGpuPlan, index: u64, pid: *mut u64, generation: *mut u64, group: *mut u64);
    pub fn sift_gpu_pg_units(q: *const sift_abi::handles::SiftGpuQuery, plan: *mut sift_abi::handles::SiftGpuPlan, ctx: *mut sift_abi::HostMemCtx, units: *mut *mut sift_abi::handles::SiftGpuUnits, reason: *mut *mut core::ffi::c_char);
    pub fn sift_gpu_pg_fold(q: *const sift_abi::handles::SiftGpuQuery, plan: *mut sift_abi::handles::SiftGpuPlan, units: *mut sift_abi::handles::SiftGpuUnits, unit: *const sift_abi::handles::SiftGpuUnit, keys: *const i64, accs: *const sift_abi::handles::CGpuAccSlot, nulls: u64, count: u32, row: u32, emit: *mut sift_abi::handles::SiftGpuEmit, ctx: *mut sift_abi::HostMemCtx, desc: *mut sift_abi::PgTupleDesc, group: *mut *mut sift_abi::handles::SiftAggGroup, interrupts: bool);
    pub fn sift_gpu_pg_group_new(spec: *const sift_abi::handles::SiftAggSpec, ctx: *mut sift_abi::HostMemCtx, desc: *mut sift_abi::PgTupleDesc, group: *mut *mut sift_abi::handles::SiftAggGroup);
    pub fn sift_gpu_pg_group_free(group: *mut sift_abi::handles::SiftAggGroup);
    pub fn sift_gpu_pg_warn(message: *const core::ffi::c_char);
    pub fn sift_gpu_pg_error(message: *const core::ffi::c_char, code: u64);
    pub fn sift_gpu_pg_log(message: *const core::ffi::c_char);
    pub fn sift_gpu_pg_attach(init: *mut u8, shm: *mut *mut sift_abi::handles::SiftGpuShm);
    pub fn sift_gpu_pg_find(shm: *mut *mut sift_abi::handles::SiftGpuShm);
    pub fn sift_gpu_pg_register(extra: *const u8, bytes: u64, started: *mut bool);
    pub fn sift_gpu_pg_wait(timeout: i64);
    pub fn sift_gpu_pg_wait_reset(timeout: i64);
    pub fn sift_gpu_pg_worker(extra: *mut u8, bytes: u64, pid: *mut u64, number: *mut i64, ctx: *mut *mut sift_abi::HostMemCtx);
    pub fn sift_gpu_pg_on_exit(callback: *mut u8, arg: *mut sift_abi::handles::SiftGpuShm);
    pub fn sift_gpu_pg_release(old: *mut sift_abi::HostMemCtx, ctx: *mut sift_abi::HostMemCtx, trim: bool);
    pub fn sift_gpu_pg_own(ctx: *mut sift_abi::HostMemCtx, ptr: *mut u8, release: *mut u8);
    pub fn sift_gpu_pg_elements(value: u64, typid: *mut u64, elems: *mut *mut u64, nulls: *mut *mut bool, count: *mut i64);
}
unsafe extern "C" {
    pub static sift_colk: *const SiftColKernels;
}
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::{
    BufFileCreateTemp, ExecEndNode, InitMaterializedSRF, add_column_to_pathtarget,
    create_empty_pathtarget, get_atttypetypmodcoll, get_opfamily_proc, lappend_oid,
    makeTargetEntry, set_pathtarget_cost_width, tuplesort_begin_heap, tuplesort_end,
    tuplesort_gettupleslot, tuplesort_performsort, tuplesort_puttupleslot, tuplestore_begin_heap,
    tuplestore_end, tuplestore_puttupleslot,
};
#[cfg(feature = "host-pg")]
pub mod vector;
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) fn sift_ile_coercion(
        node: *mut sift_abi::handles::CoerceViaIO,
        out: *mut u64,
    ) -> SiftStatus;
    pub(crate) fn sift_ile_state(
        node: *mut sift_abi::PgNode,
        field: u64,
        arg2: u64,
        arg3: *mut u8,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_ile_cost_params(out: *mut u64) -> SiftStatus;
}
#[cfg(feature = "host-pg")]
mod two;
#[cfg(feature = "host-pg")]
pub(crate) use crate::shared::externs::two::*;
