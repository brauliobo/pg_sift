//! C-ABI data shared by aggregate execution and `sift-ffi` (externs).

#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::SiftErrBuf;
#[cfg(feature = "host-pg")]
use sift_abi::SiftStatus;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch};
use sift_pg_core::sys::simd::col_kern::SiftColKernels;

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_f2e_pg_collate_is_c(collid: u32) -> bool;
    pub fn bms_copy(a: *const sift_abi::PgBitmapset) -> *mut sift_abi::PgBitmapset;
    pub fn bms_del_member(a: *mut sift_abi::PgBitmapset, x: c_int) -> *mut sift_abi::PgBitmapset;
    pub fn sift_apc_rank_cxt_new(
        parent: *mut c_void,
        name: *const core::ffi::c_char,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_tgv_gpu_built() -> bool;
    pub fn sift_gpu_pg_format(
        rel: *mut sift_abi::HostRel,
        table: bool,
        schema: *mut c_void,
        supported: *mut bool,
        gpu: *mut *mut c_void,
        rows: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_strategy(
        op: u64,
        family: u64,
        strategy: *mut i64,
        negated: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_order(
        op: u64,
        collation: u64,
        valid: *mut bool,
        binary: *mut bool,
        strategy: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_plan(
        q: *mut c_void,
        ctx: *mut c_void,
        plan: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_free(plan: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_keys(
        plan: *mut c_void,
        keys: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_load(
        plan: *mut c_void,
        start: u64,
        max_group: u64,
        limit: u64,
        resident: *mut c_void,
        ok: *mut bool,
        end: *mut u64,
        reason: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_tab_key(
        plan: *mut c_void,
        first: u64,
        last: u64,
        key: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_unload(plan: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_locate(
        plan: *mut c_void,
        index: u64,
        pid: *mut u64,
        generation: *mut u64,
        group: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_units(
        q: *mut c_void,
        plan: *mut c_void,
        ctx: *mut c_void,
        units: *mut *mut c_void,
        reason: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_fold(
        q: *mut c_void,
        plan: *mut c_void,
        units: *mut c_void,
        unit: *mut c_void,
        keys: *mut c_void,
        accs: *mut c_void,
        nulls: u64,
        count: u32,
        row: u32,
        emit: *mut c_void,
        ctx: *mut c_void,
        desc: *mut c_void,
        group: *mut *mut c_void,
        interrupts: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_group_new(
        spec: *mut c_void,
        ctx: *mut c_void,
        desc: *mut c_void,
        group: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_group_free(group: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_warn(message: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_error(message: *mut c_void, code: u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_log(message: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_attach(
        init: *mut c_void,
        shm: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_find(shm: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_register(
        extra: *mut c_void,
        bytes: u64,
        started: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_reset() -> SiftStatus;
    pub fn sift_gpu_pg_wait(timeout: i64, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_wait_reset(timeout: i64, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_gpu_pg_now(now: *mut i64) -> SiftStatus;
    pub fn sift_gpu_pg_cancelled(die_only: i64, cancelled: *mut bool) -> SiftStatus;
    pub fn sift_gpu_pg_idle(shm: *mut c_void, mask: u64) -> SiftStatus;
    pub fn sift_gpu_pg_pid(pid: *mut u64) -> SiftStatus;
    pub fn sift_gpu_pg_worker(
        extra: *mut c_void,
        bytes: u64,
        pid: *mut u64,
        number: *mut i64,
        ctx: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_on_exit(
        callback: *mut c_void,
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_serve(
        ctx: *mut c_void,
        callback: *mut c_void,
        arg: *mut c_void,
        error: *mut c_void,
        message: *mut *mut c_void,
        failed: *mut bool,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_exit(code: i64) -> SiftStatus;
    pub fn sift_gpu_pg_release(
        old: *mut c_void,
        ctx: *mut c_void,
        trim: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_own(
        ctx: *mut c_void,
        ptr: *mut c_void,
        release: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_topn(
        spec: *mut c_void,
        keys: *mut i64,
        att: *mut i64,
        ties: *mut bool,
        desc: *mut bool,
        nulls: *mut bool,
        typid: *mut u64,
        rows: *mut u64,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_predicate(
        node: *mut c_void,
        valid: *mut bool,
        var: *mut *mut c_void,
        att: *mut i64,
        value: *mut u64,
        any: *mut bool,
        op: *mut u64,
        collation: *mut u64,
        typid: *mut u64,
        constant: *mut u64,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_null_test(
        test: *mut c_void,
        valid: *mut bool,
        var: *mut *mut c_void,
        att: *mut i64,
        typid: *mut u64,
        is_null: *mut bool,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_elements(
        value: u64,
        typid: *mut u64,
        elems: *mut *mut c_void,
        nulls: *mut *mut c_void,
        count: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_gpu_pg_family(rel: *mut c_void, index: i64, family: *mut u64) -> SiftStatus;
    pub fn sift_gpu_pg_tag(node: *mut c_void, tag: *mut i64) -> SiftStatus;
    pub fn sift_gpu_pg_cursor(es: *const c_void, eflags: c_int) -> u32;

    pub fn sift_tgv_two_state_tail(st: *mut sift_abi::PgCustomScanState) -> *mut c_void;
}

unsafe extern "C" {
    pub static sift_colk: *const SiftColKernels;
}

#[cfg(feature = "host-pg")]
pub use sift_pg_bm25::pg_a::host_ranges::BufFileCreateTemp;

#[cfg(feature = "host-pg")]
pub use sift_pg_bm25::pg_b::pg_syms::{
    ExecEndNode, InitMaterializedSRF, add_column_to_pathtarget, create_empty_pathtarget,
    get_atttypetypmodcoll, get_opfamily_proc, lappend_oid, makeTargetEntry,
    set_pathtarget_cost_width, tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot,
    tuplesort_performsort, tuplesort_puttupleslot, tuplestore_begin_heap, tuplestore_end,
    tuplestore_puttupleslot,
};

#[cfg(feature = "host-pg")]
#[path = "vector.rs"]
mod vector;
#[cfg(feature = "host-pg")]
pub use vector::vector_leaf;

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) fn sift_ile_coercion(node: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(crate) fn sift_ile_state(
        node: u64,
        field: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_ile_cost_params(out: *mut u64) -> SiftStatus;
}

#[cfg(feature = "host-pg")]
#[path = "two_host.rs"]
mod two_host;
#[cfg(feature = "host-pg")]
pub use two_host::two_host;
