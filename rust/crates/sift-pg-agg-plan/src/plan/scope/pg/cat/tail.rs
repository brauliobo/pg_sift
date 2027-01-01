use super::super::Root;
use super::*;
use crate::pg::NodeOpt;
use crate::plan::cost::model::sift_card_scope_rows;
use crate::plan::host::client::read;
use crate::plan::host::inlines::host_op;
use crate::plan::host::scope::summary;
use crate::plan::host::{inspect, operations, pg};
use crate::plan::star::run_exports::sift_agg_star_dim_try;
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::PgRefOpt;
pub fn aggregate_kind(a: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 0;
    ap.object = a.as_ptr().cast();
    ap.flags = 0;
    operations::scope_catalog(&mut ap)?;
    Ok((ap.action, ap.lookup))
}
pub fn unfiltered_aggregate_kind(a: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 0;
    ap.object = a.as_ptr().cast();
    ap.flags = 1;
    operations::scope_catalog(&mut ap)?;
    Ok((ap.action, ap.lookup))
}
pub fn type_operators(a: u64, value0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [1, a, value0], i = [8])?;
    Ok((ap.action, ap.lookup, (ap.object) as usize as u64, (ap.descriptor) as usize as u64))
}
pub fn foreign_keys(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    let out = cat_ops::foreign_keys(a)?;
    Ok(out[0])
}
pub fn foreign_key_enforced(a: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [1, a], i = [5])?;
    Ok(ap.action)
}
pub fn lax_jsonpath_filter(a: u64, b: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = match_lax_jsonpath_filter(a, b, &mut out)?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn attribute_type(a: u64, value0: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];

    let ap = pg::attribute_type(a, value0 as i64)?;
    out[0] = ap;
    Ok(out)
}
pub fn catalog_state() -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let mut args = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = core::ptr::null_mut();
    ap.flags = 100;
    ap.context = args.as_mut_ptr().cast();
    operations::scope_catalog(&mut ap)?;
    Ok((ap.action, ap.lookup, ap.flags, ap.type_id))
}
pub fn array_is_empty(a: u64) -> Result<u64, SiftError> {
    let ap = pg::array_info(a)?;
    Ok(u64::from(ap.dimensions == 0 || ap.count == 0))
}
pub fn widen(a: u64) -> Result<u64, SiftError> {
    let ap = pg::widen(a)?;
    Ok(ap.to_bits())
}
pub fn compare_values(value0: u64, value1: u64, value2: u64, value3: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, value2, value3, 0, 0, 0, 0, 0];
    ap.action = 3;
    ap.kind = 8;
    host_op!(ap, scope_catalog, u[1] = [0], p[2] = [args.as_ptr() as *mut PgNode])?;
    Ok(ap.action)
}
pub fn estimate_groups(a: Root<'_>, value0: u64, value1: u64) -> Result<u64, SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    let ap = pg::estimate_groups(a, u2p(value0), f64::from_bits(value1))?;
    Ok(ap.to_bits())
}
pub fn attribute_layout(a: u64, value0: u64) -> Result<(u64, u64, u64), SiftError> {
    let ap = pg::attribute_layout(a, value0 as i64)?;
    Ok((ap.ty, ap.typmod as u64, ap.collation))
}
pub fn check_constraints(
    rel: &sift_abi::HostRel,
) -> Result<sift_pg_base::pg::borrow::PgListRef<'_, sys::Node>, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [1], i = [0], p = [rel.as_ptr()])?;
    Ok(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ap.object.cast()) })
}
pub fn lookup_index(a: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let ap = pg::lookup_index(a, 0)?;
    if ap.found != 0 {
        let fl = ap.flags;
        out[1] = ap.first as u64;
        out[0] = u64::from(
            (fl & 4) != 0 && (fl & 8) != 0 && (fl & 1) != 0 && (fl & 2) != 0 && ap.keys == 1 && (fl & 16) != 0,
        );
    }
    Ok((out[0], out[1]))
}
pub fn relation_shape(rel: &sift_abi::HostRel) -> Result<(u64, u64, u64, u64), SiftError> {
    let a = rel.as_ptr().cast::<PgNode>();
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    host_op!(ap, scope_catalog, u = [1], i = [1], p = [a])?;
    Ok((ap.action, ap.lookup, ap.flags, (ap.object) as usize as u64))
}
pub fn integer_key(a: u64, value0: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, 0, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 3;
    ap.kind = 5;
    host_op!(ap, scope_catalog, u[1] = [a], p[2] = [args.as_ptr() as *mut PgNode])?;
    Ok(ap.action)
}
pub fn copy_interval(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let ca = crate::plan::host::operations::ApScopeCatalog { action: 12, ..Default::default() };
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
pub fn type_cache(a: u64) -> Result<u64, SiftError> {
    unsafe {
        let out;

        let ap = pg::type_cache(a, 0x800)?;
        let rngelem = ap.element;
        if rngelem.is_null() {
            out = 0;
        } else {
            let ety = core::ptr::read_unaligned(rngelem.cast::<u32>());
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
            let ety = core::ptr::read_unaligned(rngelem.cast::<u32>());
            out[0] = u64::from(ety);
            let ra = pg::range_bounds(a, value0)?;
            out[1] = ra.flags;
            out[2] = ra.lo;
            out[3] = ra.hi;
        }
        Ok((out[1], out[2], out[3]))
    }
}
pub fn jsonb_equal(value0: u64, value1: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 3;
    ap.kind = 6;
    host_op!(ap, scope_catalog, u[1] = [0], p[2] = [args.as_ptr() as *mut PgNode])?;
    Ok(ap.action)
}
pub fn target_list_add(
    list: &mut sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::TargetEntry>,
    expr: u64,
) -> Result<(), SiftError> {
    let mut head = list.as_ptr().cast();
    crate::plan::host::inlines::sift_agg_tlist_add(&mut head, crate::pg::node_ptr(expr), core::ptr::null_mut(), false)?;
    // SAFETY: the host appended one target entry in the planner context.
    *list = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(head.cast()) };
    Ok(())
}
pub fn report_candidate(a: u64, value0: u64, value1: u64, value2: u64, value3: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let args = [value0, value1, value2, value3, 0, 0, 0, 0, 0];
    host_op!(ap, scope_catalog, u = [6, a], i = [3], p[2] = [args.as_ptr() as *mut PgNode])?;
    Ok(())
}
pub fn planner_parse(a: Root<'_>, value1: u64) -> Result<(), SiftError> {
    let q = read::planner_parse(a).cast::<c_void>();
    if let Some(dest) = unsafe { q.cast::<pg_type::Query>().as_mut() } {
        dest.targetList = crate::pg::node_ptr(value1).cast();
    }
    Ok(())
}
pub fn open_relation_name(rel: &sift_abi::HostRel) -> Result<u64, SiftError> {
    let a = rel.as_ptr().cast::<PgNode>();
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
pub fn watched_snapshot<'a>() -> Result<Option<PgRef<'a, sift_abi::HostSnap>>, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let mut args = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = core::ptr::null_mut();
    ap.flags = 101;
    ap.context = args.as_mut_ptr().cast();
    operations::scope_catalog(&mut ap)?;
    Ok(unsafe { PgRef::from_raw(ap.object.cast()) })
}
pub unsafe fn card_scope_rows(a: NodeOpt<'_>, keys: &[i64]) -> f64 {
    let mut exact = false;
    unsafe {
        sift_card_scope_rows(&*a.as_ptr().cast(), crate::guard::opt_slice(keys.as_ptr().cast(), keys.len()), &mut exact)
    }
}
pub fn array_sort_keys(elem: u64, datum: u64) -> Result<sift_host::StackVec<i64, 64>, SiftError> {
    let array = pg::array_info(datum)?;
    let data = sift_pg_base::pg::planner::deconstruct(unsafe { sift_pg_base::pg::planner::live(array.array)? })?;
    let n = data.count as usize;
    let nulls = unsafe { guard::opt_slice(data.nulls.cast::<bool>(), n) };
    let mut keys = sift_host::StackVec::with_capacity(n);
    for (i, &is_null) in nulls.iter().enumerate() {
        if !is_null {
            let value = unsafe { data.values.cast::<u64>().add(i).read_unaligned() };
            keys.push(integer_key(elem, value)? as i64);
        }
    }
    if !data.values.is_null() {
        pg::free(data.values.cast())?;
    }
    if !data.nulls.is_null() {
        pg::free(data.nulls.cast())?;
    }
    if array.array != crate::pg::node_ptr(datum) {
        pg::free(array.array)?;
    }
    let unique = sift_abi::sorted::sort_dedup(&mut keys);
    keys.truncate(unique);
    Ok(keys)
}
pub fn spec_route_fields(a: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let out = cat_ops::aggspec_route_fields(a)?;
    Ok((out[0], out[1], out[2]))
}
pub unsafe fn star_dimension(a: NodeOpt<'_>, dim: i32) -> (bool, u64, u64) {
    let Some(d) = (unsafe { sift_agg_star_dim_try(a.as_ptr().cast(), dim).as_ref() }) else { return (false, 0, 0) };
    let shape = &d.shape;
    let plain = shape.null_safe == 0 && shape.date_to_ts_mask == 0 && shape.dim_date_to_ts_mask == 0;
    (shape.kcls[0] == 0 && plain && !d.exact.is_null(), crate::pg::p2u(d.exact), u64::from(d.nexact))
}
pub fn relation_must_exist(a: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    ap.action = 6;
    ap.kind = 5;
    ap.flags = 26;
    host_op!(ap, scope_catalog, u[1] = [a], p = [u2p(a)])?;
    Ok(ap.action)
}
pub fn relation_name_of(oid: u64) -> Result<String, SiftError> {
    let name = pg::relation_name(oid)?;
    Ok(unsafe { crate::guard::cstr_or_empty(name.cast()) }.to_owned())
}
pub fn relation_attr(rel: &sift_abi::HostRel, value0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let a = rel.as_ptr().cast();
    let relation_attr = inspect::relation_attr(a, value0 as i64);
    let tid = relation_attr.ty;
    let ta = pg::type_layout(tid as u32)?;
    let mut ra = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(ra, scope_catalog, u = [1], i = [1], p = [a])?;
    Ok((tid, ta.len as u64, u64::from(ta.byval != 0) | ((ta.align & 0xFF) << 8), ra.type_id))
}
pub fn column_statistics(a: u64, value0: u64, value1: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    if value1.is_some() {
        host_op!(ap, scope_catalog, u = [1], i = [1], p = [value1.as_ptr()])?;
        out[2] = ap.rows.to_bits();
    }
    let ap = pg::lookup_column_stats(a, i64::from(value0 as i16), 0)?;
    if ap.found != 0 {
        out[0] = 1;
        out[1] = ap.distinct_count.to_bits();
    }
    Ok((out[0], out[1], out[2]))
}
pub fn member_array_bytes(rel: &sift_abi::HostRel, members: &[usize], value2: u64) -> Result<u64, SiftError> {
    let a = rel.as_ptr();
    let value0 = members.as_ptr().cast_mut();
    let value1 = members.len() as u64;
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let mut args = [core::ptr::null_mut::<PgNode>(); 9];
    args[..3].copy_from_slice(&[value0.cast(), crate::pg::node_ptr(value1).cast(), crate::pg::node_ptr(value2).cast()]);
    ap.action = 3;
    ap.kind = 1;
    ap.object = a.cast();
    ap.context = args.as_mut_ptr().cast();
    operations::scope_catalog(&mut ap)?;
    Ok(ap.action)
}

pub fn hash_value(value0: NodeOpt<'_>, value2: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let mut args = [(value0.as_ptr()) as usize as u64, 950, value2, 0, 0, 0, 0, 0, 0];
    ap.action = 3;
    ap.kind = 7;
    host_op!(ap, scope_catalog, u[1] = [0], p[2] = [args.as_mut_ptr().cast::<PgNode>()])?;
    Ok(ap.action)
}
pub fn snapshot_is_mvcc(snapshot: Option<&sift_abi::HostSnap>) -> Result<bool, SiftError> {
    let mut ap = operations::ApScopeCatalog::default();
    let mut args = [0u64; 9];
    ap.action = 2;
    ap.object = snapshot.map_or(core::ptr::null_mut(), |s| s.as_ptr().cast());
    ap.flags = 102;
    ap.context = args.as_mut_ptr().cast();
    operations::scope_catalog(&mut ap)?;
    Ok(ap.action != 0)
}
pub fn dependent_objects(a: NodeOpt<'_>, b: u64, value0: u64, value1: u64, value2: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let mut args = [value0, value1, value2, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = a.as_ptr().cast();
    ap.flags = b;
    ap.context = args.as_mut_ptr().cast();
    operations::scope_catalog(&mut ap)?;
    if a.is_none() && b != 101 {
        out = [ap.action, ap.lookup, ap.flags, ap.type_id];
    } else if b == 102 {
        out[0] = ap.action;
    } else {
        out[0] = (ap.object) as usize as u64;
    }
    Ok(out[0])
}
pub fn access_method_dependents(a: NodeOpt<'_>, value0: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();

    let mut args = [value0, 2753, 0, 0, 0, 0, 0, 0, 0];
    ap.action = 2;
    ap.object = a.as_ptr().cast();
    ap.flags = 2601;
    ap.context = args.as_mut_ptr().cast();
    operations::scope_catalog(&mut ap)?;
    if a.is_none() && 2601 != 101 {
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
pub(crate) use pg::{index_predicate, relation_indexes, relation_name, text_to_cstring};
pub fn image_equal(value0: u64, value1: u64, value2: u64, value3: u64) -> Result<u64, SiftError> {
    pg::image_equal(value0, value1, i64::from(value2 != 0), value3 as i64)
}
pub fn has_subclass(a: u64) -> Result<u64, SiftError> {
    pg::has_subclass(a)
}
pub fn attribute_name(oid: u64, column: i16) -> Result<String, SiftError> {
    let name = pg::attribute_name(oid, column.into(), 0)?;
    Ok(unsafe { crate::guard::cstr_or_empty(name.cast()) }.to_owned())
}
pub fn function_info(a: u64) -> Result<u64, SiftError> {
    Ok(pg::function_info(a)?.namespace)
}
pub fn index_relation(a: u64) -> Result<u64, SiftError> {
    pg::index_relation(a, 0)
}
pub fn attribute_type_of(a: u64, value0: u64) -> Result<u64, SiftError> {
    pg::attribute_type(a, value0 as i64)
}
pub fn text_datum(key: &core::ffi::CStr) -> Result<u64, SiftError> {
    pg::text_datum(key.as_ptr().cast_mut().cast())
}
pub fn set_targets(
    root: PgRef<'_, sys::PlannerInfo>,
    relation: PgRef<'_, sys::RelOptInfo>,
    target: Option<PgRef<'_, sys::PathTarget>>,
    upper: Option<PgRef<'_, sys::PathTarget>>,
) {
    let group = sys::UpperRelationKind::UPPERREL_GROUP_AGG.0 as usize;
    unsafe {
        (*relation.as_ptr()).reltarget = target.as_ptr();
        (*root.as_ptr()).upper_targets[group] = upper.as_ptr();
    }
}
pub fn set_grouppathextradata_havingqual(
    value1: crate::plan::scope::pg_leaf::GroupExtra<'_>,
    value2: u64,
) -> Result<(), SiftError> {
    if let Some(extra) = value1 {
        unsafe { sift_pg_sys::pg_set_group_extra_having(extra.as_ptr().cast(), crate::pg::node_ptr(value2).cast()) };
    }
    Ok(())
}
pub fn distinct_key_of_row(a: NodeOpt<'_>, value0: NodeOpt<'_>) -> Result<u64, SiftError> {
    summary::distinct_key_of_row(a, value0)
}

use sift_pg_sys::pg as pg_type;
