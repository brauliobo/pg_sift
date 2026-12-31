use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::plan::bridge_ast::PgAstBridge;
pub fn root_pg_call(op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
    #[cfg(feature = "host-pg")]
    return crate::ile::root_pg_cb::ile_root_pg_cb(op, a, b, c);
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (op, a, b, c);
        Ok([0u64; 8])
    }
}
pub unsafe fn sift_agg_root_pg_cb(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    out: *mut u64,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe {
        let _f = || {
            let v = root_pg_call(op, a, b, c)?;
            sift_pg_base::guard::copy_opt(v.as_ptr(), out, 8);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
macro_rules! forward_pg_ast_methods {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {$(
        fn $name(&mut self, $($arg: $ty),*) -> Result<$ret, Self::Err> { self.0.$name($($arg),*) }
    )*};
}
pub(crate) use forward_pg_ast_methods;
macro_rules! impl_pg_ast_host_forward {
    ($ty:ty) => {
        impl sift_agg_vexpr::ast::PgAstHost for $ty {
            type Err = sift_host::SiftError;
            $crate::plan::bridge::ast::forward_pg_ast_methods! {
            expr_kind(n: u64) -> u32;
            strip_relabel(n: u64) -> u64;
            equal_nodes(a: u64, b: u64) -> bool;
            expr_type(n: u64) -> u32;
            base_type(oid: u32) -> u32;
            coll_det(collid: u32) -> bool;
            list_len(l: u64) -> usize;
            list_nth(l: u64, i: usize) -> u64;
            list_nth_int(l: u64, i: usize) -> i32;
            list_nth_oid(l: u64, i: usize) -> u32;
            list_append(l: u64, p: u64) -> u64;
            list_concat(a: u64, b: u64) -> u64;
            list_copy(l: u64) -> u64;
            list_copy_tail(l: u64, skip: usize) -> u64;
            list_cons(p: u64, l: u64) -> u64;
            list_free(l: u64) -> ();
            var_info(v: u64) -> sift_agg_vexpr::ast::VarInfo;
            op_or_func_info(n: u64) -> sift_agg_vexpr::ast::OpOrFuncInfo;
            not_arg(n: u64) -> u64;
            bool_args(n: u64) -> u64;
            nulltest_info(n: u64) -> (bool, bool, u64);
            const_text_eq(n: u64, want: &str) -> bool;
            const_is_empty_jsonb(n: u64) -> bool;
            cstr_eq(a: u64, b: u64) -> bool;
            doc_chain(expr: u64) -> (u64, u64);
            query_rtable(q: u64) -> u64;
            query_tlist(q: u64) -> u64;
            query_ctelist(q: u64) -> u64;
            query_has_setops(q: u64) -> bool;
            query_has_sublinks(q: u64) -> bool;
            rte_info(rte: u64) -> sift_agg_vexpr::ast::RteInfo;
            rtf_single_funcexpr(functions: u64) -> u64;
            cte_info(cte: u64) -> (u64, bool, u64);
            tle_by_resno(tlist: u64, resno: i16) -> (bool, u64);
            rte_clear_functions(rte: u64) -> ();
            }
        }
    };
}
pub(crate) use impl_pg_ast_host_forward;
