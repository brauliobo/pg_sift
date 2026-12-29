use super::*;
use crate::plan::join::pg::u64_p;
use sift_pg_base::pg::pg_try_call;
pub fn exists_split_else(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    // SAFETY: `a` is a live `CSiftAggExistsSplit` pointer from the planner.
    Ok(crate::ile::exists_split::split_else_impl(unsafe { &*a.cast() })?.cast_mut())
}
pub fn quals_sel(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::cost_scan::quals_sel_rs(a.cast(), b.cast(), 0)?.to_bits())
}
pub fn reads_other_score(a: *mut sift_abi::PgNode, b: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::pb::gsets::reads_other_score_rs(
        a.cast(),
        b as u32,
    )?))
}
pub fn quals_in_order(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64_p(crate::plan::unnest::plan::quals_in_order_inner(
        a.cast(),
        b.cast(),
    )?))
}
pub fn guarded_qual(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64_p(unsafe {
        pg_try_call(|| {
            (sift_agg_guarded_qual(a.cast(), b.cast(), value0.cast())).cast::<sift_abi::PgNode>()
        })
    }?))
}
pub fn exists_main_unique(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::exists_split::exists_main_unique_impl(a.cast(), b.cast())?,
    ))
}
pub fn exists_in_stmt(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe {
        sift_agg_exists_in_stmt(
            (a).cast_const().cast(),
            (b).cast_const().cast(),
            (value0).cast_const().cast(),
        )
    }
    .map(u64::from)?)
}
pub fn exists_join_clause(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            u64::from(sift_agg_exists_join_clause(
                a.cast(),
                b.cast(),
                value0.cast(),
            ))
        })
    }?)
}
pub fn exists_test_subplan(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(crate::ile::exists_split::exists_test_subplan_impl(a.cast(), b.cast(), value0)?.cast_mut())
}
pub fn exists_join(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe { sift_agg_exists_join(a.cast(), b.cast(), value0.cast()) }.map(u64::from)?)
}
pub fn exists_test_dim(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::exists_split::run_test_dim(
        a.cast(),
        b.cast(),
        value0,
        ptr::null(),
        crate::ile::exists_split::SAGG_TEST_ROW_FILTER,
    )?))
}
pub fn exists_subplan(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(
        crate::ile::exists_plan::exists_subplan_impl(a as usize as *const sift_abi::PgNode)?
            .cast_mut(),
    )
}
pub fn exists_exists_split(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe {
        pg_try_call(|| u64::from(sift_agg_exists_split(a.cast(), b.cast(), value0.cast())))
    }?)
}
pub fn exists_test_dim_of(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(
        crate::ile::exists_split::exists_test_dim_of_impl(a.cast(), b)?
            .cast_mut()
            .cast(),
    )
}
