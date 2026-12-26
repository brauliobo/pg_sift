//! Hooks into `sift-ffi`: sys crt.

crate::agg_plan_hooks! {
    sys_crt: SysCrtHooks;
    [extern "C" ] safe fn cachebudget_evict_sift_cache_limit_bytes() -> usize;
    [unsafe extern "C" ] unsafe fn sift_cache_register(kind: *const sift_pg_agg_abi::sys_crt_cachebudget::CCacheKind);
    [extern "C" ] safe fn cachebudget_evict_sift_cache_tick() -> u64;
    [extern "C" ] safe fn sift_cache_used_in_xact(tick: u64) -> bool;
    [unsafe extern "C" ] unsafe fn cachebudget_ops_sift_cache_delete_context(cx: *mut core::ffi::c_void);
    [extern "C" ] safe fn sift_syscache_register(cacheid: i32, fn_ptr: sift_pg_agg_abi::sys_crt_dispatch::CSyscacheCb, arg: usize);
    [extern "C" ] safe fn sift_xact_touch();
    [unsafe ] unsafe fn core_clear_saved_err(free_it: bool) -> (i32, *mut core::ffi::c_void);
    [unsafe ] unsafe fn core_ereport(level: i32, code: i32, msg: &core::ffi::CStr, hint: Option<&core::ffi::CStr>, detail: Option<&core::ffi::CStr>);
    [unsafe ] unsafe fn core_ereport_err(level: i32, code: i32, msg: &core::ffi::CStr, hint: Option<&core::ffi::CStr>, detail: Option<&core::ffi::CStr>, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn core_limits() -> [i64; 4];
    [unsafe ] unsafe fn core_op(op: u32, r: &mut sift_pg_agg_abi::sys_crt_entry_pg_ops::SiftCorePgReq);
    [unsafe ] unsafe fn core_op_err(op: u32, r: &mut sift_pg_agg_abi::sys_crt_entry_pg_ops::SiftCorePgReq, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn guc_enum(name: &'static core::ffi::CStr, short: &'static core::ffi::CStr, long: Option<&'static core::ffi::CStr>, var: *mut core::ffi::c_int, boot: i32, opts: *const sift_pg_agg_abi::sys_crt_entry_pg_ops::PgConfigEnumEntry, ctx: i32);
    [unsafe ] unsafe fn flip7_cache_create_context(name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_catalog() -> *const sift_pg_base::abi::sift_types::CSiftCatalog;
    [unsafe extern "C" ] unsafe fn sift_errctx_scope(relid: *mut u32, diagnostic: *mut bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_explain_begin(ln: *mut sift_pg_base::abi::engine::CExplainLine, es: *mut core::ffi::c_void, label: *const core::ffi::c_char);
    [unsafe extern "C" ] unsafe fn sift_explain_end(ln_ptr: *mut sift_pg_base::abi::engine::CExplainLine);
    [unsafe extern "C" ] unsafe fn sift_explain_int(ln_ptr: *mut sift_pg_base::abi::engine::CExplainLine, prop: *const core::ffi::c_char, unit: *const core::ffi::c_char, words: *const core::ffi::c_char, v: i64, flags: i32);
    [unsafe ] unsafe fn eval_one_row_pub(x: &mut sift_pg_agg_abi::sys_crt_expr_eval::CSiftAggPgExpr, inputs: *const *const sift_pg_agg_abi::vector::CSiftVec, r: u16, rcx: u64, to_cache: bool) -> Result<(u64, bool), sift_host::SiftError>;
    [unsafe ] unsafe fn expr_eval_dispatch(mode: core::ffi::c_int, x: *mut sift_pg_agg_abi::sys_crt_expr_eval::CSiftAggPgExpr, inputs: *const *const sift_pg_agg_abi::vector::CSiftVec, bs: *const sift_pg_agg_abi::vector::CSiftBatchSel, out: *mut sift_pg_agg_abi::core_expr_str::CSiftVxOut, mask_override: *const u64, row_or_nw: u16, all_valid_io: *mut bool, res_vec_type: u32) -> Result<(), sift_host::SiftError>;
    [] safe fn expr_num_derive(rs: u64, e: u64, max_factors: usize) -> Result<Option<(Vec<sift_col_am::expr_num::NumFactor>, Vec<sift_pg_agg_abi::core_expr_str::CSiftAggCol>, i32)>, sift_host::SiftError>;
    [] safe fn expr_num_rewrite(mode: core::ffi::c_int, node: u64, nonempty_groups: bool) -> Result<u64, sift_host::SiftError>;
    [unsafe ] unsafe fn expr_plan_run(mode: core::ffi::c_int, a: u64, b: u64, c: u64, flag: bool, pgx: *mut sift_pg_agg_abi::sys_crt_expr_eval::CSiftAggPgExpr) -> Result<(u64, u64, bool), sift_host::SiftError>;
    [unsafe extern "C" ] unsafe fn sift_mem_end(t: *mut sift_pg_base::abi::engine::CMemTracker);
    [unsafe extern "C" ] unsafe fn sift_mem_init_sub(t: *mut sift_pg_base::abi::engine::CMemTracker, name: *const core::ffi::c_char, cx: *mut core::ffi::c_void, owns_cx: bool, slice_bytes: usize);
    [extern "C" ] safe fn sift_mem_raw_bytes(cls: i32) -> usize;
    [extern "C" ] safe fn sift_mem_release_os(freed_bytes: usize);
    [extern "C" ] safe fn sift_mem_trim_os();
    [unsafe extern "C" ] unsafe fn sift_mem_used(t: *mut sift_pg_base::abi::engine::CMemTracker) -> usize;
    [] safe fn pg_list(items: &[u64]) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "testing")] [unsafe extern "C" ] unsafe fn sift_mem_assert_within(t_ptr: *mut core::ffi::c_void);
    [unsafe ] unsafe fn sift_rs_vx_ext_str_concat(bcx: *mut sift_abi::HostMemCtx, d: *mut sift_pg_agg_abi::vector::CSiftVec, a: *const sift_pg_agg_abi::vector::CSiftVec, b: *const sift_pg_agg_abi::vector::CSiftVec, strict: bool, act: *const u64, n: u16, fail_at: *mut core::ffi::c_int);
    [unsafe ] unsafe fn sift_rs_vx_ext_str_unary(bcx: *mut sift_abi::HostMemCtx, d: *mut sift_pg_agg_abi::vector::CSiftVec, a: *const sift_pg_agg_abi::vector::CSiftVec, upper: bool, c_ctype: bool, ascii_ok: bool, act: *const u64, n: u16, fail_at: *mut core::ffi::c_int, slow_ctx: *mut core::ffi::c_void, slow_cb: unsafe extern "C" fn( *mut core::ffi::c_void, *const u8, u32, bool, *mut *const u8, *mut u32, *mut sift_abi::SiftErrBuf, ) -> sift_abi::SiftStatus, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn sift_rs_vx_ext_substr_masks(d: *mut sift_pg_agg_abi::vector::CSiftVec, a: *const sift_pg_agg_abi::vector::CSiftVec, st: *const sift_pg_agg_abi::vector::CSiftVec, ln: *const sift_pg_agg_abi::vector::CSiftVec, has_cnt: bool, act: *const u64, n: u16, chk_out: *mut u64);
    [unsafe ] unsafe fn core_tranche_new(name: *const core::ffi::c_char) -> core::ffi::c_int;
    [unsafe ] unsafe fn core_tranche_register(tranche: core::ffi::c_int, name: *const core::ffi::c_char);
    [unsafe extern "C" ] unsafe fn sift_tranche_shared(name: *const core::ffi::c_char) -> core::ffi::c_int;
}
