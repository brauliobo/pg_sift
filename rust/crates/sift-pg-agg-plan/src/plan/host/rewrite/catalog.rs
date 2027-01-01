#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::plan::host::pg;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
use std::ffi::CString;
pub fn deterministic(value3: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    out[1] = 0;
    out[2] = if value3 == 0 { 0 } else { pg::deterministic(value3 as u32)? };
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
pub fn operator_info(value0: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 {
        let a = pg::operator_info(value0)?;
        out = [a.function, a.strict, a.commutator, a.negator];
    }
    Ok(out)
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
    Ok(if value0 == 0 { 0 } else { pg::type_array(value0 as u32)? })
}
pub fn operator_strategy(value0: u64, value1: u64, value2: u64) -> Result<(u64, u64, u64, u64), SiftError> {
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
    out[3] = if value0 == 0 { 0 } else { pg::has_subclass(value0)? };
    Ok((out[0], out[3]))
}
pub fn type_base(value0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    if value0 != 0 {
        let oid = value0 as u32;
        out = [pg::type_base(oid)?, pg::type_element(oid)?, pg::type_array(oid)?, pg::type_row(oid)?];
    }
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn pg_try_cat_function_info_0_71(value2: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    out[2] = pg::function_info(0)?.strict;
    out[3] = if value2 == 0 { 0 } else { pg::opclass_family(value2 as u32)? };
    Ok(out[3])
}
pub fn packed_bytes(value0: u64) -> Result<(u64, u64), SiftError> {
    let a = pg::packed_bytes(value0)?;
    Ok(((a.data) as usize as u64, a.len))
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
pub fn attribute_layout(value0: u64, value1: u64) -> Result<(u64, u64, u64), SiftError> {
    let a = pg::attribute_layout(value0, value1 as i64)?;
    Ok((a.ty, a.typmod as u64, a.collation))
}
pub fn type_collatable(value2: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    out[1] = if value2 == 0 { 0 } else { pg::type_collatable(value2 as u32)? };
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
pub fn hash_limit<'pg>(value0: u64, value1: u64) -> Result<Option<PgRef<'pg, core::ffi::c_char>>, SiftError> {
    let mut out = ptr::null_mut::<PgNode>();
    let a = pg::hash_limit()?;
    let lim_kb = a / 1024;
    let msg = format!(
        "{:.0} groups need {:.0} kB, a hash aggregate gets {lim_kb} kB",
        f64::from_bits(value0),
        f64::from_bits(value1)
    );
    if let Ok(cs) = CString::new(msg) {
        out = pg::duplicate(cs.as_ptr().cast())?.cast();
    }
    Ok(unsafe { PgRef::from_raw(out.cast()) })
}
pub fn type_layout(value0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let a = pg::type_layout(value0 as u32)?;
    Ok((a.len as u64, a.byval, a.align, a.width as u64))
}
pub fn pg_try_cat_format_string<'pg>(
    value1: Option<PgRef<'_, core::ffi::c_char>>,
) -> Result<Option<PgRef<'pg, core::ffi::c_char>>, SiftError> {
    let msg =
        { c"%s OVER () is not an aggregate the scan computes over its arguments and filter".as_ptr() as *mut PgNode };
    pg::format_string(msg, value1.as_ptr().cast::<PgNode>()).map(|p| unsafe { PgRef::from_raw(p.cast()) })
}
pub fn pathkeys_prefix(value0: NodeOpt<'_>, value1: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let a = pg::pathkeys_prefix(value0, value1)?;
    Ok((a.contained, a.prefix as u64))
}
pub fn sort_cost(
    value0: Option<PgRef<'_, sys::PlannerInfo>>,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
    value6: u64,
) -> Result<(u64, u64), SiftError> {
    let a = pg::sort_cost(
        value0.as_ptr().cast::<PgNode>(),
        f64::from_bits(value1),
        f64::from_bits(value2),
        value3 as i64,
        f64::from_bits(value4),
        value5 as i64,
        f64::from_bits(value6),
    )?;
    Ok((a.startup.to_bits(), a.total.to_bits()))
}
pub fn equality_operator(value0: u64) -> Result<(u64, u64), SiftError> {
    let a = pg::equality_operator(value0)?;
    Ok((a.eq, a.reverse))
}
pub fn qual_cost(
    value0: Option<PgRef<'_, sys::PlannerInfo>>,
    value1: PgListRef<'_, sift_pg_sys::Node>,
) -> Result<(u64, u64), SiftError> {
    let a = pg::qual_cost(value0.as_ptr().cast::<PgNode>(), value1.as_ptr().cast::<PgNode>(), 0)?;
    Ok((a.startup.to_bits(), a.per_tuple.to_bits()))
}
pub(crate) use pg::call_binary_bool;
pub(crate) use pg::call_unary;
pub fn datum_equal(value1: u64, value2: u64, value3: u64, value4: u64) -> Result<u64, SiftError> {
    Ok(pg::datum_equal(value1, value2, i64::from(value3 != 0), value4 as i64)?)
}
pub(crate) use pg::compatible_equality;
pub fn clamp_rows(value0: u64) -> Result<u64, SiftError> {
    Ok(pg::clamp_rows(f64::from_bits(value0))?.to_bits())
}
pub(crate) use pg::range_empty;
pub fn datum_hash(value0: u64, value1: u64, value2: u64) -> Result<u64, SiftError> {
    Ok(pg::datum_hash(value0, i64::from(value1 != 0), value2 as i64)?)
}
pub fn image_hash(value1: u64, value2: u64, value3: u64) -> Result<u64, SiftError> {
    Ok(pg::image_hash(value1, i64::from(value2 != 0), value3 as i64)?)
}
pub fn image_equal(value1: u64, value2: u64, value3: u64, value4: u64) -> Result<u64, SiftError> {
    Ok(pg::image_equal(value1, value2, i64::from(value3 != 0), value4 as i64)?)
}
pub fn disabled_sort_cost() -> Result<u64, SiftError> {
    Ok(pg::disabled_sort_cost()?.to_bits())
}
pub fn page_costs(value0: u64) -> Result<u64, SiftError> {
    Ok(pg::page_costs(value0)?.random.to_bits())
}
pub(crate) use pg::copy_target;
pub(crate) use pg::group_hashable;
pub(crate) use pg::grouping_path;
pub fn aggregate_path<'pg>(
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
    value2: NodeOpt<'_>,
    value3: NodeOpt<'_>,
    value4: u64,
    value5: NodeOpt<'_>,
    value6: NodeOpt<'_>,
    value7: u64,
) -> Result<Option<PgRef<'pg, sys::AggPath>>, SiftError> {
    Ok(unsafe {
        PgRef::from_raw(
            (pg::aggregate_path(value0, value1, value2, value3, value4, value5, value6, f64::from_bits(value7))?)
                .cast(),
        )
    })
}
pub fn explain_text(value1: NodeOpt<'_>, value2: NodeOpt<'_>, value3: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::explain_text(value3.as_ptr(), value1.as_ptr(), value2.as_ptr())?;
    Ok(())
}
pub fn explain_integer(value1: NodeOpt<'_>, value2: u64, value3: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::explain_integer(value3.as_ptr(), value1.as_ptr(), value2 as i64)?;
    Ok(())
}
pub fn compare_range(value1: NodeOpt<'_>, value2: u64, value3: u64) -> Result<u64, SiftError> {
    Ok(pg::compare_range(value1, value2, value3)? as u64)
}
pub(crate) use pg::copy_custom;
pub(crate) use pg::make_range;
pub(crate) use pg::sort_operator;
pub(crate) use pg::sort_pathkeys;
pub fn format_string<'pg>(
    value1: Option<PgRef<'_, core::ffi::c_char>>,
) -> Result<Option<PgRef<'pg, core::ffi::c_char>>, SiftError> {
    pg::format_string(
        c"%s() OVER is not an aggregate: only aggregates over the whole set are computed with the top-N".as_ptr()
            as *mut PgNode,
        value1.as_ptr().cast::<PgNode>(),
    )
    .map(|p| unsafe { PgRef::from_raw(p.cast()) })
}
pub(crate) use pg::ast_add_nulling as add_nulling;
pub(crate) use pg::outer_nulling;
pub fn estimate_groups(value0: NodeOpt<'_>, value1: NodeOpt<'_>, value2: u64) -> Result<u64, SiftError> {
    Ok(pg::estimate_groups(value0.as_ptr(), value1.as_ptr(), f64::from_bits(value2))?.to_bits())
}
pub(crate) use pg::join_rel;
