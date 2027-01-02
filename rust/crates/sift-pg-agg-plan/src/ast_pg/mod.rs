//! PostgreSQL AST host helpers ported from `postgres/ast/` and `postgres/plan/join/`.
pub(crate) mod exec_leaf;
pub(crate) mod fast;
pub(crate) mod ile_node;
pub(crate) mod json;
pub(crate) mod node_ast;
pub(crate) mod node_exec;
pub(crate) mod node_inspect;
pub(crate) mod node_settings;
pub(crate) mod rank;

#[inline]
pub(crate) fn pg_try_status(err: *mut sift_abi::SiftErrBuf, f: impl FnOnce()) -> sift_abi::SiftStatus {
    match sift_pg_base::pg::pg_try_call(f) {
        Ok(()) => sift_abi::SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}
