#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::{inspect, pg};
use core::ptr;
use sift_host::SiftError;
use std::ffi::CString;
pub fn deterministic(value3: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    out[1] = 0;
    out[2] = if value3 == 0 {
        0
    } else {
        pg::deterministic(value3 as u32)?
    };
    out[3] = 0;
    Ok(out[2])
}
pub fn function_info(value0: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 {
        let a = pg::function_info(value0)?;
        out[0] = (a.name) as usize as u64;
        out[1] = a.namespace;
        out[2] = a.result_type;
    }
    Ok((out[0], out[1], out[2]))
}
pub fn lookup_aggregate(value1: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let a = pg::lookup_aggregate(value1, ptr::null_mut())?;
    if a.found != 0 {
        out[0] = 1;
        out[1] = a.transition;
    }
    Ok((out[0], out[1]))
}
pub fn type_cache(value0: u64, value1: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let a = pg::type_cache(value0, value1 as i64)?;
    out[0..4].copy_from_slice(&[a.eq, a.lt, a.gt, a.btree_family]);
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn pg_try_cat_type_cache(value0: u64, value1: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let a = pg::type_cache(value0, value1 as i64)?;
    out[0] = a.hash_proc;
    out[1] = (a.cache) as usize as u64;
    out[2] = a.collation;
    Ok((out[0], out[1]))
}
pub fn sort_operators(value0: u64, value1: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let a = pg::sort_operators(value0, value1, 1)?;
    out[0..3].copy_from_slice(&[a.sort, a.eq, a.hashable]);
    Ok(out)
}
pub fn check_stack() -> Result<(), SiftError> {
    pg::ast_check_stack()?;
    Ok(())
}
pub fn lookup_operator(
    value0: u64,
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
) -> Result<u64, SiftError> {
    Ok(pg::lookup_operator(
        value2,
        value3,
        u64::from(value0 != 0),
        value1,
    )?)
}
pub fn operator_info(value0: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 {
        let a = pg::operator_info(value0)?;
        out = [a.function, a.strict, a.commutator, a.negator];
    }
    Ok(out)
}
pub fn lookup_function(value0: *mut sift_abi::PgNode, value1: u64) -> Result<u64, SiftError> {
    Ok(pg::lookup_function(value1, value0)?)
}
pub fn call_unary(value1: u64, value2: u64, value3: u64) -> Result<u64, SiftError> {
    Ok(pg::call_unary(value1, value2, value3)?)
}
pub fn call_binary_bool(
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
) -> Result<u64, SiftError> {
    Ok(pg::call_binary_bool(value1, value2, value3, value4)?)
}
pub fn datum_equal(value1: u64, value2: u64, value3: u64, value4: u64) -> Result<u64, SiftError> {
    Ok(pg::datum_equal(
        value1,
        value2,
        i64::from(value3 != 0),
        value4 as i64,
    )?)
}
pub fn compatible_equality(value0: u64, value1: u64) -> Result<u64, SiftError> {
    Ok(pg::compatible_equality(value0, value1)?)
}
pub fn lookup_procedure(value1: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let a = pg::lookup_procedure(value1)?;
    if a.found != 0 {
        out[0] = 1;
        out[1] = (a.flags >> 1) & 1;
        out[2] = (a.flags >> 4) & 1;
        out[3] = a.namespace;
    }
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn type_array(value0: u64) -> Result<u64, SiftError> {
    Ok(if value0 == 0 {
        0
    } else {
        pg::type_array(value0 as u32)?
    })
}
pub fn family_member(value0: u64, value1: u64, value2: u64, value3: u64) -> Result<u64, SiftError> {
    Ok(pg::family_member(value0, value1, value2, value3 as i64)?)
}
pub fn operator_strategy(
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 && value1 != 0 {
        out[0] = pg::operator_strategy(value0, value1)?;
        out[1] = pg::in_family(value0, value1)?;
    }
    if value0 != 0 && value2 != 0 {
        let a = pg::join_support(value0, value2)?;
        out[2] = (a.flags >> 1) & 1;
        out[3] = a.flags & 1;
    }
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn pg_try_cat_function_info(value1: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    out[2] = pg::function_info(value1)?.strict;
    out[3] = 0;
    Ok(out[2])
}
pub fn attribute_type(value0: u64, value1: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 && value1 != 0 {
        out[0] = pg::attribute_type(value0, value1 as i64)?;
    }
    out[1] = 0;
    out[2] = 0;
    out[3] = if value0 == 0 {
        0
    } else {
        pg::has_subclass(value0)?
    };
    Ok((out[0], out[3]))
}
pub fn type_base(value0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 {
        let oid = value0 as u32;
        out = [
            pg::type_base(oid)?,
            pg::type_element(oid)?,
            pg::type_array(oid)?,
            pg::type_row(oid)?,
        ];
    }
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn pg_try_cat_function_info_0_71(value2: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    out[2] = pg::function_info(0)?.strict;
    out[3] = if value2 == 0 {
        0
    } else {
        pg::opclass_family(value2 as u32)?
    };
    Ok(out[3])
}
pub fn binary_coercible(value0: u64, value1: u64) -> Result<u64, SiftError> {
    Ok(pg::binary_coercible(value0 as u32, value1 as u32)?)
}
pub fn packed_bytes(value0: u64) -> Result<(u64, u64), SiftError> {
    let a = pg::packed_bytes(value0)?;
    Ok(((a.data) as usize as u64, a.len))
}
pub fn implied(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(pg::ast_implied(value0, value1, 0)?)
}
pub fn relation_name(value0: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 {
        out[0] = (pg::relation_name(value0)?) as usize as u64;
        out[1] = pg::relation_kind(value0)?;
    }
    Ok((out[0], out[1]))
}
pub fn pg_try_cat_operator_info(value0: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 {
        let a = pg::operator_info(value0)?;
        out[..2].copy_from_slice(&[(a.name) as usize as u64, a.restriction]);
    }
    out[2] = pg::function_info(0)?.strict;
    out[3] = 0;
    Ok((out[0], out[1]))
}
pub fn planner_rte(
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::planner_rte(value1.cast(), value0)?.cast())
}
pub fn attribute_layout(value0: u64, value1: u64) -> Result<(u64, u64, u64), SiftError> {
    let a = pg::attribute_layout(value0, value1 as i64)?;
    Ok((a.ty, a.typmod as u64, a.collation))
}
pub fn actual_clauses(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_actual_clauses(value0, 0)?)
}
pub fn nulls_equal(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(pg::nulls_equal(value0)?)
}
pub fn base_rel(
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::base_rel(value0, value1 as i64)?)
}
pub fn clamp_rows(value0: u64) -> Result<u64, SiftError> {
    Ok(pg::clamp_rows(f64::from_bits(value0))?.to_bits())
}
pub fn compare_total(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(pg::compare_total(value0, value1)? as u64)
}
pub fn sort_path(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (root, rel, path, arg) = (value0, value1, value2, value3);
    Ok(pg::sort_path(root, rel, path, arg, f64::from_bits(value4))?)
}
pub fn grouping_path(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: u64,
    value5: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::grouping_path(
        value0, value1, value2, value3, value4, value5,
    )?)
}
pub fn project_path(
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let (root, rel, path, arg) = (value0, u2p(value1), value2, value3);
    Ok((pg::project_path(root, rel, path, arg)?) as usize as u64)
}
pub fn pathkeys_contained(value0: u64, value1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(pg::pathkeys_contained(u2p(value0), value1)?)
}
pub fn group_hashable(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(pg::group_hashable(value0)?)
}
pub fn copy_target(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::copy_target(value0)?)
}
pub fn cost_target(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::cost_target(value0, value1)?;
    Ok(())
}
pub fn aggregate_path(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: u64,
    value5: *mut sift_abi::PgNode,
    value6: *mut sift_abi::PgNode,
    value7: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::aggregate_path(
        value0,
        value1,
        value2,
        value3,
        value4,
        value5,
        value6,
        f64::from_bits(value7),
    )?)
}
pub fn cheapest(value0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::cheapest(value0)?;
    Ok(())
}
pub fn explain_text(
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::explain_text(value3, value1, value2)?;
    Ok(())
}
pub fn explain_integer(
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::explain_integer(value3, value1, value2 as i64)?;
    Ok(())
}
pub fn add_path(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::add_path(value0, value1)?;
    Ok(())
}
pub fn type_collatable(value2: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    out[1] = if value2 == 0 {
        0
    } else {
        pg::type_collatable(value2 as u32)?
    };
    out[2] = 0;
    out[3] = 0;
    Ok(out[1])
}
pub fn constraint_info(
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
    value6: u64,
    value7: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let a = pg::constraint_info(
        i64::from(value0 != 0),
        value1,
        value2 as i64,
        value3,
        value4 as i64,
        value5,
        value6,
        value7,
    )?;
    out[0..3].copy_from_slice(&[a.ok, a.family, a.collation]);
    Ok((out[0], out[1], out[2]))
}
pub fn hash_limit(value0: u64, value1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut out = ptr::null_mut::<sift_abi::PgNode>();
    let a = pg::hash_limit()?;
    let lim_kb = a / 1024;
    let msg = format!(
        "{:.0} groups need {:.0} kB, a hash aggregate gets {lim_kb} kB",
        f64::from_bits(value0),
        f64::from_bits(value1)
    );
    if let Ok(cs) = CString::new(msg) {
        out = pg::duplicate(cs.as_ptr().cast_mut().cast())?.cast();
    }
    Ok(out.cast())
}
pub fn adjust_appendrel(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_adjust_appendrel(value1, value0, value2, value3)?)
}
pub fn range_empty(value1: u64) -> Result<u64, SiftError> {
    Ok(pg::range_empty(value1)?)
}
pub fn compare_range(
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
) -> Result<u64, SiftError> {
    Ok(pg::compare_range(value1, value2, value3)? as u64)
}
pub fn make_range(
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
    value3: u64,
) -> Result<u64, SiftError> {
    Ok(pg::make_range(value0, value1, value2, value3)?)
}
pub fn type_layout(value0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let a = pg::type_layout(value0 as u32)?;
    Ok((a.len as u64, a.byval, a.align, a.width as u64))
}
pub fn datum_hash(value0: u64, value1: u64, value2: u64) -> Result<u64, SiftError> {
    Ok(pg::datum_hash(
        value0,
        i64::from(value1 != 0),
        value2 as i64,
    )?)
}
pub fn construct_array(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::construct_array(
        value0,
        value1,
        value3,
        value5,
        value2 as i64,
        value4 as i64,
    )?)
}
pub fn text_with_len(
    value1: *mut sift_abi::PgNode,
    value2: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::text_with_len(value1, value2 as i64)?)
}
pub fn image_hash(value1: u64, value2: u64, value3: u64) -> Result<u64, SiftError> {
    Ok(pg::image_hash(
        value1,
        i64::from(value2 != 0),
        value3 as i64,
    )?)
}
pub fn image_equal(value1: u64, value2: u64, value3: u64, value4: u64) -> Result<u64, SiftError> {
    Ok(pg::image_equal(
        value1,
        value2,
        i64::from(value3 != 0),
        value4 as i64,
    )?)
}
pub fn pg_try_cat_construct_array(
    value0: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::construct_array(
        value0,
        ptr::null_mut(),
        value3,
        value5,
        value2 as i64,
        value4 as i64,
    )?)
}
pub fn sort_pathkeys(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::sort_pathkeys(value0, value1, value2)?)
}
pub fn copy_custom(value0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::copy_custom(value0)?)
}
pub fn disabled_sort_cost() -> Result<u64, SiftError> {
    Ok(pg::disabled_sort_cost()?.to_bits())
}
pub fn sort_operator(value0: *mut sift_abi::PgNode, value1: u64) -> Result<u64, SiftError> {
    Ok(pg::sort_operator(value0, value1)?)
}
pub fn adjust_disabled(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::adjust_disabled(value0, value1, value2)?;
    Ok(())
}
pub fn subquery_path(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: u64,
    value4: *mut sift_abi::PgNode,
    value5: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (root, rel, path) = (value0, value1, value2);
    Ok(pg::subquery_path(
        root,
        rel,
        path,
        u64::from(value3 != 0),
        value4,
        value5,
    )?)
}
pub fn upper_rel(
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::upper_rel(value0, value1, ptr::null_mut())?)
}
pub fn format_string(value1: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::format_string(c"%s() OVER is not an aggregate: only aggregates over the whole set are computed with the top-N".as_ptr().cast_mut().cast(),value1)?)
}
pub fn pg_try_cat_format_string(
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let msg = {
        c"%s OVER () is not an aggregate the scan computes over its arguments and filter"
            .as_ptr()
            .cast_mut()
            .cast()
    };
    Ok(pg::format_string(msg, value1)?)
}
pub fn outer_nulling(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::outer_nulling(value0, value1)?)
}
pub fn placeholder_eval(value0: u64, value1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::placeholder_eval(u2p(value0), u2p(value1))?)
}
pub fn add_nulling(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_add_nulling(value0, value1, value2)?)
}
pub fn equivalent_members(
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::equivalent_members(value0, value1 as i64)?)
}
pub fn pathkeys_prefix(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let a = pg::pathkeys_prefix(value0, value1)?;
    Ok((a.contained, a.prefix as u64))
}
pub fn incremental_sort(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: u64,
    value5: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (root, rel, path, arg) = (value0, value1, value2, value3);
    Ok(pg::incremental_sort(
        root,
        rel,
        path,
        arg,
        value4 as i64,
        f64::from_bits(value5),
    )?)
}
pub fn sort_cost(
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
    value6: u64,
) -> Result<(u64, u64), SiftError> {
    let a = pg::sort_cost(
        value0,
        f64::from_bits(value1),
        f64::from_bits(value2),
        value3 as i64,
        f64::from_bits(value4),
        value5 as i64,
        f64::from_bits(value6),
    )?;
    Ok((a.startup.to_bits(), a.total.to_bits()))
}
pub fn page_costs(value0: u64) -> Result<u64, SiftError> {
    Ok(pg::page_costs(value0)?.random.to_bits())
}
pub fn equality_operator(value0: u64) -> Result<(u64, u64), SiftError> {
    let a = pg::equality_operator(value0)?;
    Ok((a.eq, a.reverse))
}
pub fn estimate_groups(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: u64,
) -> Result<u64, SiftError> {
    Ok(pg::estimate_groups(value0, value1, f64::from_bits(value2))?.to_bits())
}
pub fn qual_cost(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let a = pg::qual_cost(value0, value1, 0)?;
    Ok((a.startup.to_bits(), a.per_tuple.to_bits()))
}
pub fn disabled(value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(inspect::disabled(value0))
}
pub fn index_open(value1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::index_open(value1, 1)?)
}
pub fn index_close(value1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::index_close(value1, 0)?;
    Ok(())
}
pub fn join_rel(
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::join_rel(value0, value1)?)
}
pub fn explain_list(
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::explain_list(value3, value1, value2)?;
    Ok(())
}
