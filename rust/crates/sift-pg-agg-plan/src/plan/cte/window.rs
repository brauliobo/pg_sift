#![cfg(feature = "host-pg")]
use crate::plan::bridge::pg_ast::{PgCteHost, from_ptr, to_ptr};
use crate::plan::pb::backend::run::path_properties as pg;
use sift_host::SiftError;
use sift_plan_ir::cte::window_driver::{CteWindowHost, WinTleInfo};
use sift_plan_ir::pg_ast::{PgPtr, list_ptrs};
impl CteWindowHost for PgCteHost {
    fn has_outer_ref(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        pg::outer_ref(to_ptr(n).cast())
    }
    fn planner_replaces(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        pg::planner_replaces(to_ptr(n).cast())
    }
    fn tle_by_resno(&self, tlist: PgPtr, resno: i16) -> WinTleInfo {
        pg::window_target(to_ptr(tlist).cast(), resno)
    }
    fn sgc_expr(&mut self, sgc: PgPtr, tlist: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(from_ptr(pg::sort_expression(
            to_ptr(sgc).cast(),
            to_ptr(tlist).cast(),
        )?))
    }
    fn pull_vars(&mut self, n: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = from_ptr(pg::window_vars(to_ptr(n).cast())?);
        Ok(list_ptrs(self, lp).to_vec())
    }
    fn quals_ec_safe(&mut self, quals: PgPtr, flags: u8) -> Result<bool, SiftError> {
        pg::safe_quals(to_ptr(quals).cast(), flags)
    }
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = from_ptr(pg::and_clauses(to_ptr(quals).cast())?);
        Ok(list_ptrs(self, lp).to_vec())
    }
    fn contain_window_func(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        pg::contains_window(to_ptr(n).cast())
    }
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, SiftError> {
        pg::inlined(to_ptr(cte).cast())
    }
    fn folded_query_cached(&mut self, cache: PgPtr, q: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(from_ptr(pg::folded_query(to_ptr(cache), to_ptr(q).cast())?))
    }
}
