use super::*;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::read;
use crate::plan::host::inlines::host_op;
use crate::plan::host::scope::summary;
use crate::plan::host::{inspect, operations, pg};
use core::ffi::c_void;
use sift_pg_base::guard;
pub fn aggregate_kind(a: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 0;
    ap.object = a.cast();
    ap.flags = 0;
    operations::scope_catalog(&mut ap)?;
    Ok((ap.action, ap.lookup))
}
pub fn unfiltered_aggregate_kind(a: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 0;
    ap.object = a.cast();
    ap.flags = 1;
    operations::scope_catalog(&mut ap)?;
    Ok((ap.action, ap.lookup))
}
pub fn json_measure_leaf(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, value2, 0, 0, 0, 0, 0, 0];
    ap.action = 4;
    ap.object = a.cast();
    ap.descriptor = u2p(b).cast();
    ap.flags = b;
    ap.context = args.as_ptr().cast_mut().cast();
    operations::scope_catalog(&mut ap)?;
    Ok((ap.action, ap.lookup, ap.flags, ap.type_id))
}
pub fn type_operators(a: u64, value0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [1, a, value0], i = [8])?;
    Ok((
        ap.action,
        ap.lookup,
        (ap.object) as usize as u64,
        (ap.descriptor) as usize as u64,
    ))
}
pub fn foreign_keys(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let out = cat_ops::foreign_keys(a)?;
    Ok(out[0])
}
pub fn foreign_key_info(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let out = cat_ops::foreign_key_info(a)?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn foreign_key_enforced(a: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [1, a], i = [5])?;
    Ok(ap.action)
}
pub fn pack_scope_joins(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut args = [core::ptr::null_mut(); 9];
    args[..1].copy_from_slice(&[value0.cast()]);
    let out = cat_ops::scope_pack_sjs(a, &args)?;
    Ok((out[0], out[1]))
}
pub fn lax_jsonpath_filter(a: u64, b: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = match_lax_jsonpath_filter(a, b, &mut out)?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn schema_col(a: *mut sift_abi::PgNode, b: u64, value0: u64) -> Result<[u64; 4], SiftError> {
    let out = cat_ops::schema_col(a, b, value0 as i64)?;
    Ok(out)
}
pub fn text_cstring(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::text_cstring(a)?;
    Ok(ap)
}
pub fn case_count_predicate(
    a: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();

    host_op!(
        ap,
        unnest_plan,
        u = [11],
        i = [0, i64::from(value0 != 0)],
        p = [a]
    )?;
    Ok((ap.root.cast(), ap.relation.cast()))
}
pub fn attribute_type(a: u64, value0: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];

    let ap = pg::attribute_type(a, value0 as i64)?;
    out[0] = ap;
    Ok(out)
}
pub fn catalog_state() -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = core::ptr::null_mut();
    ap.flags = 100;
    ap.context = args.as_ptr().cast_mut().cast();
    operations::scope_catalog(&mut ap)?;
    Ok((ap.action, ap.lookup, ap.flags, ap.type_id))
}
pub fn array_info(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let out;

    let ap = pg::array_info(a)?;
    let arr = ap.array;
    let ndim = ap.dimensions;
    if 1 == 1 && ndim != 1 {
        out = [u64::from(ndim <= 1), 0, 0, 0];
    } else {
        let da = pg::array_values(arr, 25, -1, 0, { i64::from(b'i') })?;
        out = [
            { 1 },
            da.count as u64,
            (da.values) as usize as u64,
            (da.nulls) as usize as u64,
        ];
    }
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn cte_columns(a: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApCteColumns::default();

    host_op!(ap, cte_columns, u = [8], p[2] = [a])?;
    Ok((ap.kind, ap.numeric_paths))
}
pub fn array_is_empty(a: u64) -> Result<u64, SiftError> {
    let ap = pg::array_info(a)?;
    Ok(u64::from(ap.dimensions == 0 || ap.count == 0))
}
pub fn function_name(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 5;
    ap.flags = 25;
    host_op!(ap, scope_catalog, u[1] = [a], p = [u2p(a)])?;
    Ok(ap.action as usize as *mut sift_abi::PgNode)
}
pub fn widen(a: u64) -> Result<u64, SiftError> {
    let ap = pg::widen(a)?;
    Ok(ap.to_bits())
}
pub fn compare_values(
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, value2, value3, 0, 0, 0, 0, 0];
    ap.action = 3;
    ap.kind = 8;
    host_op!(
        ap,
        scope_catalog,
        u[1] = [0],
        p[2] = [args.as_ptr().cast_mut().cast::<sift_abi::PgNode>()]
    )?;
    Ok(ap.action)
}
pub fn image_equal(value0: u64, value1: u64, value2: u64, value3: u64) -> Result<u64, SiftError> {
    let ap = pg::image_equal(value0, value1, i64::from(value2 != 0), value3 as i64)?;
    Ok(ap)
}
pub fn text_datum(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ap = pg::text_datum(a)?;
    Ok(ap)
}
pub fn estimate_groups(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
) -> Result<u64, SiftError> {
    let ap = pg::estimate_groups(a, u2p(value0), f64::from_bits(value1))?;
    Ok(ap.to_bits())
}
pub fn attribute_layout(a: u64, value0: u64) -> Result<(u64, u64, u64), SiftError> {
    let ap = pg::attribute_layout(a, value0 as i64)?;
    Ok((ap.ty, ap.typmod as u64, ap.collation))
}
pub fn check_constraints(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [1], i = [0], p = [a])?;
    Ok(ap.object.cast())
}
pub fn has_subclass(a: u64) -> Result<u64, SiftError> {
    Ok(pg::has_subclass(a)?)
}
pub fn attribute_name(a: u64, value0: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::attribute_name(a, value0 as i64, 0)?;
    Ok(ap)
}
pub fn relation_name(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::relation_name(a)?;
    Ok(ap)
}
pub fn set_query_jointree_fields(
    a: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let jt = field_pointer(a, FD_QUERY_JOINTREE);
    fd_set_ptr(jt, FD_FROMEXPR_QUALS, value1);
    Ok(())
}
pub fn relation_indexes(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::relation_indexes(a)?)
}
pub fn lookup_index(a: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let ap = pg::lookup_index(a, 0)?;
    if ap.found != 0 {
        let fl = ap.flags;
        out[1] = ap.first as u64;
        out[0] = u64::from(
            (fl & 4) != 0
                && (fl & 8) != 0
                && (fl & 1) != 0
                && (fl & 2) != 0
                && ap.keys == 1
                && (fl & 16) != 0,
        );
    }
    Ok((out[0], out[1]))
}
pub fn relation_shape(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [1], i = [1], p = [a])?;
    Ok((ap.action, ap.lookup, ap.flags, (ap.object) as usize as u64))
}
pub fn integer_key(a: u64, value0: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, 0, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 3;
    ap.kind = 5;
    host_op!(
        ap,
        scope_catalog,
        u[1] = [a],
        p[2] = [args.as_ptr().cast_mut().cast::<sift_abi::PgNode>()]
    )?;
    Ok(ap.action)
}
pub fn copy_interval(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let mut ca = crate::plan::host::operations::ApScopeCatalog::default();
    ca.action = 12;
    let mut fake_c = [0u64; 8];
    pg::copy_interval(a, fake_c.as_mut_ptr().cast())?;
    let time = fake_c[0] as i64;
    let day = (fake_c[1] & 0xFFFF_FFFF) as i32;
    let month = (fake_c[1] >> 32) as i32;
    let not_fin = (time == i64::MIN && day == i32::MIN && month == i32::MIN)
        || (time == i64::MAX && day == i32::MAX && month == i32::MAX);
    out[0] = u64::from(!not_fin);
    out[1] = u64::from(month as u32) | (u64::from(day as u32) << 32);
    out[2] = time as u64;
    let _ = ca;
    Ok((out[0], out[1], out[2]))
}
pub fn function_info(a: u64) -> Result<u64, SiftError> {
    Ok(pg::function_info(a)?.namespace)
}
pub fn type_cache(a: u64) -> Result<u64, SiftError> {
    unsafe {
        let out;

        let ap = pg::type_cache(a, 0x800)?;
        let rngelem = ap.element;
        if rngelem.is_null() {
            out = 0;
        } else {
            let ety = *rngelem.cast::<u32>();
            out = u64::from(ety);
        }
        Ok(out)
    }
}
pub fn range_bounds(a: u64, value0: u64) -> Result<(u64, u64, u64), SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        let ap = pg::type_cache(a, 0x800)?;
        let rngelem = ap.element;
        if rngelem.is_null() {
            out[0] = 0;
        } else {
            let ety = *rngelem.cast::<u32>();
            out[0] = u64::from(ety);
            let ra = pg::range_bounds(a, value0)?;
            out[1] = ra.flags;
            out[2] = ra.lo;
            out[3] = ra.hi;
        }
        Ok((out[1], out[2], out[3]))
    }
}
pub fn parse_date(a: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [3], i = [3], p = [a])?;
    Ok((ap.action, ap.lookup))
}
pub fn timestamp_plus_interval(
    a: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, value2, 0, 0, 0, 0, 0, 0];
    host_op!(
        ap,
        scope_catalog,
        u = [3, a],
        i = [4],
        p[2] = [args.as_ptr().cast_mut().cast::<sift_abi::PgNode>()]
    )?;
    Ok((ap.action, ap.lookup))
}
pub fn jsonb_equal(value0: u64, value1: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 3;
    ap.kind = 6;
    host_op!(
        ap,
        scope_catalog,
        u[1] = [0],
        p[2] = [args.as_ptr().cast_mut().cast::<sift_abi::PgNode>()]
    )?;
    Ok(ap.action)
}
pub fn target_list_add(a: *mut sift_abi::PgNode, value0: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, 0, 0, 0, 0, 0, 0, 0, 0];
    host_op!(
        ap,
        scope_catalog,
        u = [6, (a) as usize as u64, 2],
        i = [5],
        p = [a],
        p[2] = [args.as_ptr().cast_mut().cast::<sift_abi::PgNode>()]
    )?;
    ap.action;
    Ok(())
}
pub fn relation_info(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];

    let relation_info = inspect::relation_info(a);
    out[0] = relation_info.oid;
    Ok(out)
}
pub fn plan_cost_op(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
    value4: u64,
) -> Result<(u64, u64), SiftError> {
    let args = [
        value0,
        (value1) as usize as u64,
        value2,
        value3,
        value4,
        0,
        0,
        0,
        0,
    ];
    let out = cat_ops::plan_cost_op(a, 3, &args)?;
    Ok((out[0], out[1]))
}
pub fn plan_scan_cost(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let args = [value0, value1, 0, 0, 0, 0, 0, 0, 0];
    let out = cat_ops::plan_cost_op(a, 2, &args)?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn report_candidate(
    a: u64,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, value2, value3, 0, 0, 0, 0, 0];
    host_op!(
        ap,
        scope_catalog,
        u = [6, a],
        i = [3],
        p[2] = [args.as_ptr().cast_mut().cast::<sift_abi::PgNode>()]
    )?;
    Ok(())
}
pub fn index_relation(a: u64) -> Result<u64, SiftError> {
    Ok(pg::index_relation(a, 0)?)
}
pub fn group_plan_cost(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let args = [value0, value1, value2, 0, 0, 0, 0, 0, 0];
    let out = cat_ops::plan_cost_op(a, 1, &args)?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn planner_parse(a: *mut sift_abi::PgNode, value1: u64) -> Result<(), SiftError> {
    let q = read::planner_parse(a).cast::<c_void>();
    fd_set_ptr(
        q.cast(),
        FD_QUERY_TARGETLIST,
        value1 as usize as *mut sift_abi::PgNode,
    );
    Ok(())
}
pub fn set_pathtarget_exprs(value1: *mut sift_abi::PgNode, value2: u64) -> Result<(), SiftError> {
    fd_set(value1, FD_PATHTARGET_EXPRS, value2);
    Ok(())
}
pub fn set_reloptinfo_reltarget(
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set_ptr(value1, FD_RELOPTINFO_RELTARGET, value2);
    Ok(())
}
pub fn set_plannerinfo_upper_targets_upperrel_group_agg(
    a: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set_ptr(a, FD_PLANNERINFO_UPPER_TARGETS_UPPERREL_GROUP_AGG, value1);
    Ok(())
}
pub fn set_grouppathextradata_havingqual(
    value1: *mut sift_abi::PgNode,
    value2: u64,
) -> Result<(), SiftError> {
    fd_set(value1, FD_GROUPPATHEXTRADATA_HAVINGQUAL, value2);
    Ok(())
}
pub fn compile_scan_fact(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let mut args = [core::ptr::null_mut::<sift_abi::PgNode>(); 9];
    args[..2].copy_from_slice(&[value0.cast(), value1.cast()]);
    ap.action = 5;
    ap.object = a.cast();
    ap.flags = 0;
    ap.context = args.as_ptr().cast_mut().cast();
    operations::scope_catalog(&mut ap)?;
    Ok(ap.action)
}
pub fn collect_spec_params(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let args = [(value0) as usize as u64, 0, 0, 0, 0, 0, 0, 0, 0];
    cat_ops::plan_cost_op(a, 4, &args)?;
    Ok(())
}
pub fn index_part_count(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let args = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    let out = cat_ops::plan_cost_op(a, 5, &args)?;
    Ok(out[0])
}
pub fn distinct_key_of_row(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    summary::distinct_key_of_row(a, value0)
}
pub fn open_relation_name(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 5;
    ap.flags = 27;
    host_op!(ap, scope_catalog, u[1] = [(a) as usize as u64], p = [a])?;
    Ok(ap.action)
}
pub fn plan_memo_state() -> Result<(u64, u64, u64), SiftError> {
    let out = cat_ops::col_plan_memo()?;
    Ok((out[0], out[1], out[2]))
}
pub fn watched_snapshot() -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = core::ptr::null_mut();
    ap.flags = 101;
    ap.context = args.as_ptr().cast_mut().cast();
    operations::scope_catalog(&mut ap)?;
    Ok(ap.object.cast())
}
pub fn card_scope_rows(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<u64, SiftError> {
    let mut args = [core::ptr::null_mut(); 9];
    args[..2].copy_from_slice(&[
        value0.cast(),
        (value1 as usize as *mut sift_abi::PgNode).cast(),
    ]);
    let out = cat_ops::card_scope_rows(a, &args)?;
    Ok(out[0])
}
pub fn set_aggplan_route_why(a: u64, value0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    fd_set_ptr(u2p(a), FD_AGGPLAN_ROUTE_WHY, value0);
    Ok(())
}
pub fn set_plan_spec_fields(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut args = [core::ptr::null_mut(); 9];
    args[..4].copy_from_slice(&[
        (value0 as usize as *mut sift_abi::PgNode).cast(),
        (value1 as usize as *mut sift_abi::PgNode).cast(),
        (value2 as usize as *mut sift_abi::PgNode).cast(),
        value3.cast(),
    ]);
    cat_ops::set_aggplan_spec_fields(a, &args)?;
    Ok(())
}
pub fn set_aggplan_spec_route(a: u64, value0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    fd_set_ptr(u2p(a), FD_AGGPLAN_SPEC_ROUTE, value0);
    Ok(())
}
pub fn set_aggplan_spec_key_share_fields(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
) -> Result<(), SiftError> {
    fd_set(a, FD_AGGPLAN_SPEC_KEY_SHARE, value0);
    fd_set(a, FD_AGGPLAN_SPEC_KEY_RUNS, value1);
    Ok(())
}
pub fn array_sort_keys(
    a: u64,
    b: u64,
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<(u64, u64), SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        let ap = pg::array_info(b)?;
        let arr = ap.array;
        let ety = ap.element;
        let nitems = ap.count as usize;
        let da = crate::plan::host::inlines::array_elements(arr, ety)?;
        let elems = da.values.cast::<u64>();
        let nulls = da.nulls.cast::<bool>();
        let ne = da.count as usize;
        let mut ks = value0.cast::<i64>();
        let mut cap = value1 as usize;
        let mut n = 0usize;
        for (idx, &is_null) in guard::opt_slice(nulls, ne).iter().enumerate() {
            if !is_null {
                if n == cap {
                    cap = nitems.max(n + 1);
                    let new_ks = pg::alloc((cap * 8) as u64)?.cast::<i64>();
                    ptr::copy_nonoverlapping(value0.cast::<i64>(), new_ks, n);
                    ks = new_ks;
                }
                let d = *elems.add(idx);
                let mut ka = crate::plan::host::operations::ApScopeCatalog::default();
                let k_in = [d];
                host_op!(
                    ka,
                    scope_catalog,
                    u = [3, a],
                    i = [5],
                    p[2] = [k_in.as_ptr().cast_mut().cast::<sift_abi::PgNode>()]
                )?;
                *ks.add(n) = ka.action as i64;
                n += 1;
            }
        }
        if !elems.is_null() {
            pg::free(elems.cast())?;
        }
        if !nulls.is_null() {
            pg::free(nulls.cast())?;
        }
        if arr != b as usize as *mut sift_abi::PgNode {
            pg::free(arr)?;
        }
        out[0] = n as u64;
        out[1] = (ks.cast::<c_void>()) as usize as u64;
        Ok((out[0], out[1]))
    }
}
pub fn spec_route_fields(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64), SiftError> {
    let out = cat_ops::aggspec_route_fields(a)?;
    Ok((out[0], out[1], out[2]))
}
pub fn scan_source_router(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut args = [core::ptr::null_mut(); 9];
    args[..3].copy_from_slice(&[
        (value0 as usize as *mut sift_abi::PgNode).cast(),
        (value1 as usize as *mut sift_abi::PgNode).cast(),
        value2.cast(),
    ]);
    let out = cat_ops::set_aggscansrc_router_fields(a, &args)?;
    Ok((out[0], out[1], out[2]))
}
pub fn star_dimension(a: *mut sift_abi::PgNode, value0: u64) -> Result<(u64, u64, u64), SiftError> {
    let args = [value0, 0, 0, 0, 0, 0, 0, 0, 0];
    let out = cat_ops::star_dim_try(a, &args)?;
    Ok((out[0], out[1], out[2]))
}
pub fn relation_must_exist(a: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 5;
    ap.flags = 26;
    host_op!(ap, scope_catalog, u[1] = [a], p = [u2p(a)])?;
    Ok(ap.action)
}
pub fn relation_name_of(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 5;
    ap.flags = 24;
    host_op!(ap, scope_catalog, u[1] = [a], p = [u2p(a)])?;
    Ok(ap.action as usize as *mut sift_abi::PgNode)
}
pub fn relation_attr(a: u64, value0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let relation_attr = inspect::relation_attr(u2p(a), value0 as i64);
    let tid = relation_attr.ty;
    let ta = pg::type_layout(tid as u32)?;
    let mut ra = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(ra, scope_catalog, u = [1], i = [1], p = [u2p(a)])?;
    Ok((
        tid,
        ta.len as u64,
        u64::from(ta.byval != 0) | ((ta.align & 0xFF) << 8),
        ra.type_id,
    ))
}
pub fn type_layout(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let ap = pg::type_layout(a as u32)?;
    Ok((ap.len as u64, ap.byval, ap.align))
}
pub fn array_values(
    a: u64,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let ap = pg::array_info(a)?;
    let arr = ap.array;
    let da = pg::array_values(
        arr,
        value0,
        value1 as i64,
        { i64::from(value2 != 0) },
        value3 as i64,
    )?;
    Ok((
        da.count as u64,
        (da.values) as usize as u64,
        (da.nulls) as usize as u64,
    ))
}
pub fn column_statistics(
    a: u64,
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    if !value1.is_null() {
        host_op!(ap, scope_catalog, u = [1], i = [1], p = [value1])?;
        out[2] = ap.rows.to_bits();
    }
    let ap = pg::lookup_column_stats(a, i64::from(value0 as i16), 0)?;
    if ap.found != 0 {
        out[0] = 1;
        out[1] = ap.distinct_count.to_bits();
    }
    Ok((out[0], out[1], out[2]))
}
pub fn member_array_bytes(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let mut args = [core::ptr::null_mut::<sift_abi::PgNode>(); 9];
    args[..3].copy_from_slice(&[
        value0.cast(),
        (value1 as usize as *mut sift_abi::PgNode).cast(),
        (value2 as usize as *mut sift_abi::PgNode).cast(),
    ]);
    ap.action = 3;
    ap.kind = 1;
    ap.object = a.cast();
    ap.context = args.as_ptr().cast_mut().cast();
    operations::scope_catalog(&mut ap)?;
    Ok(ap.action)
}
pub fn construct_array(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::construct_array(
        a,
        core::ptr::null_mut(),
        value0,
        u64::from(value2 != 0) | ((value3 & 0xFF) << 8),
        value4 as i64,
        value1 as i64,
    )?;
    Ok(ap)
}
pub fn hash_value(value0: *mut sift_abi::PgNode, value2: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [(value0) as usize as u64, 950, value2, 0, 0, 0, 0, 0, 0];
    ap.action = 3;
    ap.kind = 7;
    host_op!(
        ap,
        scope_catalog,
        u[1] = [0],
        p[2] = [args.as_ptr().cast_mut().cast::<sift_abi::PgNode>()]
    )?;
    Ok(ap.action)
}
pub fn text_with_len(
    a: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::text_with_len(a, value0 as i64)?;
    Ok(ap)
}
pub fn snapshot_is_mvcc(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = a.cast();
    ap.flags = 102;
    ap.context = args.as_ptr().cast_mut().cast();
    operations::scope_catalog(&mut ap)?;
    if a.is_null() && 102 != 101 {
        out = [ap.action, ap.lookup, ap.flags, ap.type_id];
    } else {
        out[0] = ap.action;
    }
    Ok(out[0])
}
pub fn relation_blocks(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let out = cat_ops::relation_blocks(a)?;
    Ok(out[0])
}
pub fn index_predicate(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::index_predicate(a)?)
}
pub fn dependent_objects(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, value2, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = a.cast();
    ap.flags = b;
    ap.context = args.as_ptr().cast_mut().cast();
    operations::scope_catalog(&mut ap)?;
    if a.is_null() && b != 101 {
        out = [ap.action, ap.lookup, ap.flags, ap.type_id];
    } else if b == 102 {
        out[0] = ap.action;
    } else {
        out[0] = (ap.object) as usize as u64;
    }
    Ok(out[0])
}
pub fn access_method_dependents(a: *mut sift_abi::PgNode, value0: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, 2753, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = a.cast();
    ap.flags = 2601;
    ap.context = args.as_ptr().cast_mut().cast();
    operations::scope_catalog(&mut ap)?;
    if a.is_null() && 2601 != 101 {
        out = [ap.action, ap.lookup, ap.flags, ap.type_id];
    } else {
        out[0] = (ap.object) as usize as u64;
    }
    Ok(out[0])
}
pub fn lookup_class(a: u64) -> Result<u64, SiftError> {
    let mut out = 0u64;

    let ap = pg::lookup_class(a)?;
    if ap.found != 0 {
        let am = ap.am;
        let ap = pg::relation_kind(a)?;
        out = if ap == u64::from(b'i') { am } else { 0 };
    }
    Ok(out)
}
pub fn text_to_cstring(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::text_cstring(a)?;
    Ok(ap)
}
pub fn attribute_type_of(a: u64, value0: u64) -> Result<u64, SiftError> {
    let ap = pg::attribute_type(a, value0 as i64)?;
    Ok(ap)
}
pub fn cstring_to_text(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ap = pg::text_datum(a)?;
    Ok(ap)
}
