pub mod requests;
use super::{exec, scope};
use crate::guard::call_host;
pub(crate) use requests::*;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
macro_rules! pg_operation {
    ($name:ident, $ffi:ident,$request:ty) => {
        unsafe extern "C" {
            fn $ffi(a: *mut $request, err: *mut SiftErrBuf) -> SiftStatus;
        }
        #[inline]
        pub(crate) fn $name(a: &mut $request) -> Result<(), SiftError> {
            call_host(|err| unsafe { $ffi(a, err) })
        }
    };
}
#[inline]
pub(crate) fn index_relation(a: &mut ApCtePredicate) -> Result<(), SiftError> {
    crate::plan_path_pg::hybrid::cte_explain::cte_index_relation(a)
}
#[inline]
pub(crate) fn runs_agg(a: &mut ApCtePredicate) -> Result<(), SiftError> {
    crate::plan_path_pg::hybrid::cte_explain::cte_runs_agg(a)
}
#[inline]
pub(crate) fn column_scale(a: &mut ApCtePredicate) -> Result<(), SiftError> {
    crate::plan_path_pg::hybrid::cte_explain::cte_column_scale(a)
}
#[inline]
pub(crate) fn pg_scope_catalog(a: &mut ApScopeCatalog) -> Result<(), SiftError> {
    crate::plan_path_pg::hybrid::scope_cat::scope_catalog(a)
}
#[inline]
pub(crate) fn scope_catalog(a: &mut ApScopeCatalog) -> Result<(), SiftError> {
    if scope::run::scope_catalog(a)? || scope::compose::scope_catalog(a)? { Ok(()) } else { pg_scope_catalog(a) }
}
#[inline]
pub(crate) fn pg_star_plan(a: &mut ApStarPlan) -> Result<(), SiftError> {
    crate::plan_path_pg::hybrid::star_plan::star_plan(a)
}
#[inline]
pub(crate) fn star_plan(a: &mut ApStarPlan) -> Result<(), SiftError> {
    if scope::run::params_and_results::star_plan(a)? || scope::compose::star_plan(a)? {
        Ok(())
    } else {
        pg_star_plan(a)
    }
}
pg_operation!(pg_star_build, sift_ap_star_build, ApStarBuild);
#[inline]
pub(crate) fn star_build(a: &mut ApStarBuild) -> Result<(), SiftError> {
    if exec::aggregate::handle(a)? || exec::leaf::star_build(a)? { Ok(()) } else { pg_star_build(a) }
}
#[inline]
pub(crate) fn pg_star_exec(a: &mut ApStarExec) -> Result<(), SiftError> {
    crate::plan_path_pg::cte::semi_hyb::star_exec(a)
}
#[inline]
pub(crate) fn star_exec(a: &mut ApStarExec) -> Result<(), SiftError> {
    if exec::leaf::star_exec(a)? || exec::hybrid::handle(a)? { Ok(()) } else { pg_star_exec(a) }
}
