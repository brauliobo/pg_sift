//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_s1: PlanS1Hooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_clause_bind(cx: *mut core::ffi::c_void, q: *const core::ffi::c_void, s: *const core::ffi::c_void, o: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_has_float_sum_avg(spec: *const core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_derive(x: *mut core::ffi::c_void, inp: *const *const core::ffi::c_void, bs: *const core::ffi::c_void, out: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_derive_begin(x: *mut core::ffi::c_void, out: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_derive_end(x: *mut core::ffi::c_void, bs: *const core::ffi::c_void, all_valid: bool, out: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_derive_row(x: *mut core::ffi::c_void, inp: *const *const core::ffi::c_void, r: u16, out: *mut core::ffi::c_void, all_valid: *mut bool);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_exec(e: *const core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_open(cx: *mut core::ffi::c_void, ps: *mut core::ffi::c_void, e: *mut core::ffi::c_void, nin: core::ffi::c_int, inp: *const core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_renumber(e: *const core::ffi::c_void, relid: u32, elem_relid: u32, vars: *const core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_reset_cache(x: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_sourceless(s: *const core::ffi::c_void, d: *const core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_pgexpr_vars(e: *const core::ffi::c_void, relid: u32, elem_relid: u32, vars: *mut *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_spec_expr_serial_why(root: *mut sift_abi::HostPlannerInfo, s: *const core::ffi::c_void) -> *const core::ffi::c_char;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_spec_serial_why(root: *mut sift_abi::HostPlannerInfo, s: *const core::ffi::c_void) -> *const core::ffi::c_char;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_vn_derive(d: *const core::ffi::c_void, cond: *const *mut core::ffi::c_void, prefix: *const core::ffi::c_void, nprefix: core::ffi::c_int, bs: *const core::ffi::c_void, o: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [] safe fn pg_list_op(kind: i64, a: [u64; 6]) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn s1_ast_6(op: u32, a: [u64; 6], i0: i64, i1: i64) -> Result<[u64; 4], sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn s1_ast_q(op: u32, a0: u64, a1: u64, a2: u64, a3: u64, i0: i64) -> Result<[u64; 4], sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn s1_bms(sub: i64, a0: u64, a1: u64, i1: i64) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn s1_exec_6(op: u32, a: [u64; 6], i0: i64, i1: i64) -> Result<[u64; 4], sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn s1_exec_q(op: u32, a0: u64, a1: u64, a2: u64, a3: u64, i0: i64) -> Result<[u64; 4], sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn s1_tree_mut(node: u64, entry: u32, arg: u64, mode: i64) -> Result<u64, sift_host::SiftError>;
}
