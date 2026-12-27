use super::client::SiftApArgs;
use super::{exec, scope};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) type Operation = fn(&mut SiftApArgs) -> Result<(), SiftError>;
macro_rules! pg_operation {
    ($name:ident, $ffi:ident) => {
        unsafe extern "C" {
            fn $ffi(a: *mut SiftApArgs, err: *mut SiftErrBuf) -> SiftStatus;
        }
        #[inline]
        pub(crate) fn $name(a: &mut SiftApArgs) -> Result<(), SiftError> {
            unsafe { sift_pg_base::host_result!($ffi(a)) }
        }
    };
}
pg_operation!(pg_unnest_plan, sift_ap_unnest_plan);
#[inline]
pub(crate) fn unnest_plan(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if scope::run::unnest_plan(a)? || scope::shape::unnest_plan(a)? {
        Ok(())
    } else {
        pg_unnest_plan(a)
    }
}
pg_operation!(ext_piped, sift_ap_cte_ext_piped);
pg_operation!(index_relation, sift_ap_cte_index_relation);
pg_operation!(runs_agg, sift_ap_cte_runs_agg);
pg_operation!(relation_stats, sift_ap_cte_relation_stats);
pg_operation!(column_scale, sift_ap_cte_column_scale);
pg_operation!(pg_cte_columns, sift_ap_cte_columns);
#[inline]
pub(crate) fn cte_columns(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if scope::shape::cte_columns(a)? {
        Ok(())
    } else {
        pg_cte_columns(a)
    }
}
pg_operation!(pg_cte_host, sift_ap_cte_host);
#[inline]
pub(crate) fn cte_host(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if scope::run::cte_host(a)? || scope::shape::cte_host(a)? {
        Ok(())
    } else {
        pg_cte_host(a)
    }
}
pg_operation!(pg_scope_catalog, sift_ap_scope_catalog);
#[inline]
pub(crate) fn scope_catalog(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if scope::run::tail::scope_catalog(a)? || scope::compose::scope_catalog(a)? {
        Ok(())
    } else {
        pg_scope_catalog(a)
    }
}
pg_operation!(pg_star_plan, sift_ap_star_plan);
#[inline]
pub(crate) fn star_plan(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if scope::run::params_and_results::star_plan(a)? || scope::compose::star_plan(a)? {
        Ok(())
    } else {
        pg_star_plan(a)
    }
}
pg_operation!(pg_plan_hooks, sift_ap_plan_hooks);
#[inline]
pub(crate) fn plan_hooks(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if scope::run::params_and_results::plan_hooks(a)? || scope::compose::plan_hooks(a)? {
        Ok(())
    } else {
        pg_plan_hooks(a)
    }
}
pg_operation!(pg_scope_exec, sift_ap_scope_exec);
#[inline]
pub(crate) fn scope_exec(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if exec::runtime::scope_join::scope_exec(a)? {
        Ok(())
    } else {
        pg_scope_exec(a)
    }
}
pg_operation!(pg_join_exec, sift_ap_join_exec);
#[inline]
pub(crate) fn join_exec(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if exec::runtime::scope_join::join_exec(a)? {
        Ok(())
    } else {
        pg_join_exec(a)
    }
}
pg_operation!(pg_star_build, sift_ap_star_build);
#[inline]
pub(crate) fn star_build(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if exec::aggregate::handle(a)? || exec::leaf::star_build(a)? {
        Ok(())
    } else {
        pg_star_build(a)
    }
}
pg_operation!(pg_star_exec, sift_ap_star_exec);
#[inline]
pub(crate) fn star_exec(a: &mut SiftApArgs) -> Result<(), SiftError> {
    if exec::leaf::star_exec(a)? || exec::hybrid::handle(a)? {
        Ok(())
    } else {
        pg_star_exec(a)
    }
}
