#[cfg(feature = "host-pg")]
pub mod cat;
#[cfg(feature = "host-pg")]
pub mod cat_ops;
#[cfg(feature = "host-pg")]
pub mod cat_walk;
#[cfg(feature = "host-pg")]
pub mod exec;
#[cfg(feature = "host-pg")]
pub mod nodes;
use crate::plan::consts::LIMIT_OPTION_COUNT;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::{fd_batch, fd_get, list_length, list_ptr, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::fields::{
    FD_QUERY_LIMITCOUNT, FD_QUERY_LIMITOFFSET, FD_QUERY_ROWMARKS, FD_QUERY_RTABLE,
    FD_QUERY_TARGETLIST, FD_RANGETBLENTRY_CTENAME, FD_RANGETBLENTRY_FUNCTIONS,
    FD_RANGETBLENTRY_JOINALIASVARS, FD_RANGETBLENTRY_SUBQUERY, FD_RANGETBLENTRY_VALUES_LISTS,
    FD_RELOPTINFO_BASERESTRICTINFO, FD_RELOPTINFO_LATERAL_RELIDS, FD_VAR_VARNULLINGRELS,
};
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
#[inline]
pub fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}
pub use crate::pg::p2u;
const SCOPE_AST_MAP: [u8; 62] = {
    let mut t = [0u8; 62];
    t[6] = 1;
    t[7] = 2;
    t[9] = 3;
    t[10] = 4;
    t[14] = 5;
    t[11] = 6;
    t[12] = 7;
    t[15] = 8;
    t[8] = 9;
    t[30] = 10;
    t[31] = 11;
    t[33] = 12;
    t[18] = 13;
    t[16] = 14;
    t[13] = 15;
    t[32] = 16;
    t[38] = 17;
    t[39] = 18;
    t[27] = 19;
    t[28] = 20;
    t[17] = 21;
    t[29] = 22;
    t[22] = 23;
    t[21] = 24;
    t[60] = 25;
    t[61] = 26;
    t[1] = 27;
    t[20] = 28;
    t[52] = 29;
    t[53] = 29;
    t[54] = 29;
    t[46] = 30;
    t[37] = 31;
    t[4] = 32;
    t[3] = 33;
    t[2] = 34;
    t[44] = 39;
    t[40] = 40;
    t[34] = 41;
    t[50] = 42;
    t[36] = 43;
    t[35] = 44;
    t[51] = 45;
    t[58] = 46;
    t[59] = 47;
    t[5] = 48;
    t[19] = 49;
    t
};

const SCOPE_PLAN_MAP: [u8; 32] = {
    let mut t = [0u8; 32];
    t[7] = 50;
    t[21] = 51;
    t[22] = 52;
    t[23] = 53;
    t[24] = 54;
    t[3] = 55;
    t[1] = 56;
    t[2] = 57;
    t[17] = 58;
    t[31] = 59;
    t[18] = 60;
    t[19] = 61;
    t[25] = 62;
    t[26] = 63;
    t[27] = 64;
    t[20] = 65;
    t
};

#[inline]
fn scope_code(ast: u8, plan: u8, path: u8) -> u64 {
    if let Some(&v) = SCOPE_AST_MAP.get(ast as usize)
        && v != 0
    {
        return u64::from(v);
    }
    if let Some(&v) = SCOPE_PLAN_MAP.get(plan as usize)
        && v != 0
    {
        return u64::from(v);
    }
    match path {
        10 => 35,
        20 => 36,
        11 => 37,
        _ => 38,
    }
}
pub fn node_tag(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let (_, ast, plan, path, stripped) = node_tags(u2p(a), b == 1);
    out[1] = (stripped) as usize as u64;
    out[0] = if stripped.is_null() {
        0
    } else {
        scope_code(ast, plan, path)
    };
    Ok(out)
}
#[inline]
pub fn list_len(l: u64) -> Result<i32, SiftError> {
    Ok(list_length(l as *const _) as i32)
}
#[inline]
pub fn list_nth(l: u64, i: i32) -> Result<u64, SiftError> {
    Ok((list_ptr(l as *const _, i.into())) as usize as u64)
}
#[inline]
pub fn list_nth_int(l: u64, i: i32) -> Result<i32, SiftError> {
    Ok(ap_host::list_int(l as *const _, i.into()) as i32)
}
#[inline]
pub fn list_nth_oid(l: u64, i: i32) -> Result<u32, SiftError> {
    Ok(ap_host::list_oid(l as *const _, i.into()) as u32)
}
#[inline]
pub fn lappend(l: u64, v: u64) -> Result<u64, SiftError> {
    Ok((pg::append(u2p(l), u2p(v))?) as usize as u64)
}
#[inline]
pub fn list_free(l: u64) -> Result<(), SiftError> {
    if l != 0 {
        pg::free_list(u2p(l))?;
    }
    Ok(())
}
#[inline]
pub fn list_concat(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok((pg::concat(u2p(a), u2p(b))?) as usize as u64)
}
#[inline]
pub fn list_make1(a: u64) -> Result<u64, SiftError> {
    Ok((pg::list1(u2p(a))?) as usize as u64)
}
#[inline]
pub fn list_member(l: u64, v: u64) -> Result<bool, SiftError> {
    Ok(l != 0 && pg::list_member(u2p(l), u2p(v))? != 0)
}
#[inline]
pub fn list_copy(l: *mut c_void) -> Result<u64, SiftError> {
    Ok((pg::copy_list(l)?) as usize as u64)
}
#[inline]
pub fn list_delete_ptr(l: *mut c_void, v: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(pg::delete_ptr(l, v)?)
}
#[inline]
pub fn lcons(v: u64, l: u64) -> Result<*mut c_void, SiftError> {
    Ok(pg::prepend(u2p(l), u2p(v))?)
}
#[inline]
pub fn lappend_int(l: *mut c_void, v: i32) -> Result<*mut c_void, SiftError> {
    Ok(pg::append_int(l, i64::from(v))?)
}
#[inline]
pub fn lappend_oid(l: u64, v: u32) -> Result<u64, SiftError> {
    Ok((pg::append_oid(u2p(l), u64::from(v))?) as usize as u64)
}
#[inline]
pub fn list_member_oid(l: u64, v: u32) -> Result<bool, SiftError> {
    Ok(l != 0 && ap_host::contains_oid(l as *const _, u64::from(v)) != 0)
}
#[inline]
pub fn list_append_unique_oid(l: *mut c_void, v: u32) -> Result<*mut c_void, SiftError> {
    Ok(pg::unique_oid(l, u64::from(v))?)
}
#[inline]
pub fn list_copy_tail(l: *mut c_void, nskip: i32) -> Result<*mut c_void, SiftError> {
    Ok(pg::copy_tail(l, i64::from(nskip))?)
}
#[inline]
pub fn list_member_ptr(l: *mut sift_abi::PgList, v: *mut c_void) -> Result<bool, SiftError> {
    Ok(!l.is_null() && ap_host::contains_ptr(l.cast_const(), v) != 0)
}
#[inline]
pub fn linitial_set(l: u64, v: u64) -> Result<(), SiftError> {
    ap_host::list_replace(l as *const _, 0, u2p(v));
    Ok(())
}
#[inline]
pub fn bms_next(b: u64, prev: i32) -> Result<i32, SiftError> {
    Ok(if b == 0 {
        -1
    } else {
        ap_host::bitmap(b as *const _).next(prev)
    })
}
#[inline]
pub fn bms_is_member(x: i32, b: u64) -> Result<bool, SiftError> {
    Ok(b != 0 && ap_host::bitmap(b as *const _).member(x))
}
#[inline]
pub fn bms_add(b: u64, x: i32) -> Result<u64, SiftError> {
    Ok((pg::bms_add_member(u2p(b), i64::from(x))?) as usize as u64)
}
#[inline]
pub fn bms_overlap(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(a != 0 && b != 0 && ap_host::bitmap(a as *const _).overlaps(ap_host::bitmap(b as *const _)))
}
#[inline]
pub fn bms_is_subset(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(a as *const _).subset(ap_host::bitmap(b as *const _)))
}
#[inline]
pub fn bms_free(b: u64) -> Result<(), SiftError> {
    if b != 0 {
        pg::bms_free(u2p(b))?;
    }
    Ok(())
}
#[inline]
pub fn bms_count(b: u64) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(b as *const _).count() as i32)
}
#[inline]
pub fn bms_del(b: u64, x: i32) -> Result<u64, SiftError> {
    Ok((pg::bms_del_member(u2p(b), i64::from(x))?) as usize as u64)
}
#[inline]
pub fn bms_copy(b: u64) -> Result<u64, SiftError> {
    Ok((pg::bms_copy(u2p(b))?) as usize as u64)
}
#[inline]
pub fn bms_union(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok((pg::bms_union(u2p(a), u2p(b))?) as usize as u64)
}
#[inline]
pub fn bms_intersect(a: u64, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64_p(pg::bms_intersect(u2p(a), b)?))
}
#[inline]
pub fn bms_singleton(x: i32) -> Result<*mut c_void, SiftError> {
    Ok(pg::bms_singleton(i64::from(x))?)
}
#[inline]
pub fn bms_is_empty(b: u64) -> Result<bool, SiftError> {
    Ok(b == 0)
}
#[inline]
pub fn bms_singleton_member(b: u64) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(b as *const _).next(-1))
}
#[inline]
pub fn bms_add_range(lo: i32, hi: i32) -> Result<*mut c_void, SiftError> {
    Ok(pg::bms_add_range(
        ptr::null_mut(),
        i64::from(lo),
        i64::from(hi),
    )?)
}
#[inline]
pub fn bms_equal(a: u64, b: *mut sift_abi::PgBitmapset) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(a as *const _).equals(ap_host::bitmap(b.cast_const())))
}
pub fn list_concat_copy(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(u64_p(pg::concat_copy(u2p(a), u2p(b))?))
}
pub fn list_member_int(l: u64, x: i32) -> Result<bool, SiftError> {
    Ok(l != 0 && ap_host::contains_int(l as *const _, i64::from(x)) != 0)
}
pub fn list_make1_int(x: i32) -> Result<u64, SiftError> {
    Ok(u64_p(pg::int_list(i64::from(x))?))
}
pub fn bms_membership(b: *mut sift_abi::PgBitmapset) -> u64 {
    ap_host::bitmap(b.cast_const()).membership()
}
pub fn variable(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let word = |id| crate::plan::host::client::fd_get(a as usize as *mut c_void, id);
    Ok(if c == 0 {
        [
            read::var_no(a as usize as *mut c_void),
            read::var_attno(a as usize as *mut c_void),
            read::var_levelsup(a as usize as *mut c_void),
            word(FD_VAR_VARNULLINGRELS),
        ]
    } else {
        [
            read::var_type(a as usize as *mut c_void),
            read::var_typmod(a as usize as *mut c_void),
            read::var_collid(a as usize as *mut c_void),
            0,
        ]
    })
}
pub fn constant(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    Ok([
        if c == 1 {
            read::const_collid(a as usize as *mut c_void)
        } else {
            read::const_isnull(a as usize as *mut c_void)
        },
        read::const_type(a as usize as *mut c_void),
        read::const_value(a as usize as *mut c_void),
        read::const_byval(a as usize as *mut c_void)
            | ((read::const_len(a as usize as *mut c_void) & 0xffff) << 16),
    ])
}
pub fn expression(a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    nodes::scope_expr(a, b, c)
}
pub fn node_fields(a: u64, _: u64, c: i32) -> Result<[u64; 4], SiftError> {
    nodes::scope_node(a as usize as *mut c_void, c)
}
pub fn query_shape(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let select = read::query_command_type(a) == 1;
    let jt = read::query_jointree(a);
    let base = select
        && read::query_has_aggs(a) == 0
        && read::query_has_window_funcs(a) == 0
        && read::query_has_target_srfs(a) == 0
        && read::query_has_modifying_cte(a) == 0
        && read::query_group_clause(a).is_null()
        && read::query_grouping_sets(a).is_null()
        && read::query_having_qual(a).is_null()
        && read::query_distinct_clause(a).is_null()
        && read::query_sort_clause(a).is_null()
        && read::query_limit_count(a).is_null()
        && read::query_limit_offset(a).is_null()
        && read::query_row_marks(a).is_null();
    let vshape = base
        && read::query_has_distinct_on(a) == 0
        && read::query_has_sub_links(a) == 0
        && read::query_has_row_security(a) == 0
        && read::query_set_operations(a).is_null()
        && read::query_cte_list(a).is_null()
        && !jt.is_null()
        && read::from_quals(jt).is_null();
    Ok([
        u64::from(select) | (u64::from(vshape) << 1) | (u64::from(base) << 2),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_QUERY_RTABLE),
        u64_p(jt),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_QUERY_TARGETLIST),
    ])
}
pub fn query_features(a: *mut c_void) -> Result<(u64, u64, u64, u64), SiftError> {
    Ok((
        read::query_has_aggs(a)
            | (read::query_has_window_funcs(a) << 1)
            | (read::query_has_target_srfs(a) << 2)
            | (read::query_has_row_security(a) << 3)
            | (read::query_has_distinct_on(a) << 4)
            | (read::query_has_sub_links(a) << 5)
            | (read::query_has_modifying_cte(a) << 6),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_QUERY_GROUPCLAUSE),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_QUERY_GROUPINGSETS),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_QUERY_DISTINCTCLAUSE),
    ))
}
pub fn query_clauses(
    a: *mut c_void,
) -> Result<(*mut c_void, *mut c_void, *mut c_void, *mut c_void), SiftError> {
    Ok((
        (read::query_set_operations(a)).cast::<c_void>(),
        (read::query_cte_list(a)).cast::<c_void>(),
        (read::query_having_qual(a)).cast::<c_void>(),
        (read::query_sort_clause(a)).cast::<c_void>(),
    ))
}
pub fn query_limits(a: *mut c_void) -> Result<(u64, u64, u64, u64), SiftError> {
    Ok((
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_QUERY_LIMITCOUNT),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_QUERY_LIMITOFFSET),
        u64::from(read::query_limit_option(a) == LIMIT_OPTION_COUNT),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_QUERY_ROWMARKS),
    ))
}
pub fn query_fields(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let word = |id| crate::plan::host::client::fd_get(a as usize as *mut c_void, id);
    Ok(match c {
        0 => {
            let select = read::query_command_type(a as usize as *mut c_void) == 1;
            let jt = read::query_jointree(a as usize as *mut c_void);
            let base = select
                && read::query_has_aggs(a as usize as *mut c_void) == 0
                && read::query_has_window_funcs(a as usize as *mut c_void) == 0
                && read::query_has_target_srfs(a as usize as *mut c_void) == 0
                && read::query_has_modifying_cte(a as usize as *mut c_void) == 0
                && read::query_group_clause(a as usize as *mut c_void).is_null()
                && read::query_grouping_sets(a as usize as *mut c_void).is_null()
                && read::query_having_qual(a as usize as *mut c_void).is_null()
                && read::query_distinct_clause(a as usize as *mut c_void).is_null()
                && read::query_sort_clause(a as usize as *mut c_void).is_null()
                && read::query_limit_count(a as usize as *mut c_void).is_null()
                && read::query_limit_offset(a as usize as *mut c_void).is_null()
                && read::query_row_marks(a as usize as *mut c_void).is_null();
            let vshape = base
                && read::query_has_distinct_on(a as usize as *mut c_void) == 0
                && read::query_has_sub_links(a as usize as *mut c_void) == 0
                && read::query_has_row_security(a as usize as *mut c_void) == 0
                && read::query_set_operations(a as usize as *mut c_void).is_null()
                && read::query_cte_list(a as usize as *mut c_void).is_null()
                && !jt.is_null()
                && read::from_quals(jt).is_null();
            [
                u64::from(select) | (u64::from(vshape) << 1) | (u64::from(base) << 2),
                word(FD_QUERY_RTABLE),
                u64_p(jt),
                word(FD_QUERY_TARGETLIST),
            ]
        }
        1 => nodes::fields(
            a as usize as *mut c_void,
            [
                crate::plan::host::fields::FD_QUERY_SETOPERATIONS,
                crate::plan::host::fields::FD_QUERY_CTELIST,
                crate::plan::host::fields::FD_QUERY_HAVINGQUAL,
                crate::plan::host::fields::FD_QUERY_SORTCLAUSE,
            ],
        ),
        _ => [
            word(FD_QUERY_LIMITCOUNT),
            word(FD_QUERY_LIMITOFFSET),
            u64::from(read::query_limit_option(a as usize as *mut c_void) == LIMIT_OPTION_COUNT),
            word(FD_QUERY_ROWMARKS),
        ],
    })
}
pub fn range_entry(a: *mut c_void) -> Result<(u64, u64, u64), SiftError> {
    let k = match read::rte_kind(a) {
        5 => 1,
        1 => 2,
        6 => 3,
        3 => 4,
        0 => 5,
        2 => 6,
        _ => 0,
    };
    Ok((
        k | (read::rte_lateral(a) << 4)
            | (u64::from(!read::rte_security_quals(a).is_null()) << 5)
            | (read::rte_self_reference(a) << 6)
            | (read::rte_security_barrier(a) << 8),
        match k {
            1 => crate::plan::host::client::fd_get(
                a,
                crate::plan::host::fields::FD_RANGETBLENTRY_VALUES_LISTS,
            ),
            2 => crate::plan::host::client::fd_get(
                a,
                crate::plan::host::fields::FD_RANGETBLENTRY_SUBQUERY,
            ),
            _ => 0,
        },
        read::rte_ctelevelsup(a),
    ))
}
pub fn range_details(a: *mut c_void) -> Result<(u64, u64, u64, u64), SiftError> {
    Ok((
        read::rte_inh(a)
            | (u64::from(!read::rte_tablesample(a).is_null()) << 1)
            | (read::rte_funcordinality(a) << 2)
            | ((read::rte_jointype(a) & 0xFFFF_FFFF) << 8),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RANGETBLENTRY_FUNCTIONS),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RANGETBLENTRY_CTENAME),
        crate::plan::host::client::fd_get(
            a,
            crate::plan::host::fields::FD_RANGETBLENTRY_JOINALIASVARS,
        ),
    ))
}
pub fn range_relation(a: *mut c_void) -> Result<(u64, u64), SiftError> {
    Ok((read::rte_relid(a), read::rte_relkind(a) & 0xFF))
}
pub fn range_table(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let word = |id| crate::plan::host::client::fd_get(a as usize as *mut c_void, id);
    Ok(match c {
        0 => {
            let k = match read::rte_kind(a as usize as *mut c_void) {
                5 => 1,
                1 => 2,
                6 => 3,
                3 => 4,
                0 => 5,
                2 => 6,
                _ => 0,
            };
            [
                k | (read::rte_lateral(a as usize as *mut c_void) << 4)
                    | (u64::from(!read::rte_security_quals(a as usize as *mut c_void).is_null())
                        << 5)
                    | (read::rte_self_reference(a as usize as *mut c_void) << 6)
                    | (read::rte_security_barrier(a as usize as *mut c_void) << 8),
                match k {
                    1 => word(FD_RANGETBLENTRY_VALUES_LISTS),
                    2 => word(FD_RANGETBLENTRY_SUBQUERY),
                    _ => 0,
                },
                read::rte_ctelevelsup(a as usize as *mut c_void),
                0,
            ]
        }
        1 => [
            read::rte_relid(a as usize as *mut c_void),
            read::rte_relkind(a as usize as *mut c_void) & 0xFF,
            0,
            0,
        ],
        _ => [
            read::rte_inh(a as usize as *mut c_void)
                | (u64::from(!read::rte_tablesample(a as usize as *mut c_void).is_null()) << 1)
                | (read::rte_funcordinality(a as usize as *mut c_void) << 2)
                | ((read::rte_jointype(a as usize as *mut c_void) & 0xFFFF_FFFF) << 8),
            word(FD_RANGETBLENTRY_FUNCTIONS),
            word(FD_RANGETBLENTRY_CTENAME),
            word(FD_RANGETBLENTRY_JOINALIASVARS),
        ],
    })
}
pub fn relation_base(a: *mut c_void) -> Result<(u64, u64, u64, u64), SiftError> {
    Ok((
        read::relopt_relid(a),
        crate::plan::host::client::fd_get(
            a,
            crate::plan::host::fields::FD_RELOPTINFO_BASERESTRICTINFO,
        ),
        crate::plan::host::client::fd_get(
            a,
            crate::plan::host::fields::FD_RELOPTINFO_LATERAL_RELIDS,
        ),
        read::relopt_eclass(a),
    ))
}
pub fn planner_query(
    a: *mut c_void,
) -> Result<(*mut c_void, *mut c_void, *mut c_void, *mut c_void), SiftError> {
    Ok((
        read::planner_parse(a).cast::<c_void>(),
        read::planner_baserels(a),
        read::planner_groups(a).cast::<c_void>(),
        read::planner_parent(a),
    ))
}
pub fn relation_paths(a: *mut c_void) -> Result<(u64, u64, u64, u64), SiftError> {
    Ok((
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_RELTARGET),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_PATHLIST),
        crate::plan::host::client::fd_get(
            a,
            crate::plan::host::fields::FD_RELOPTINFO_NOTNULLATTNUMS,
        ),
        read::relopt_tuples(a),
    ))
}
pub fn relation_size(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    Ok([
        read::relopt_rows(a),
        read::relopt_pages(a),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_INDEXLIST),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_SUBROOT),
    ])
}
pub fn planner_limits(a: *mut c_void) -> Result<(u64, u64, u64, u64), SiftError> {
    let out;
    let p = a;
    out = {
        let qsl = fd_get(p, FD_PLANNERINFO_QUAL_SECURITY_LEVEL);
        let glob = fd_ptr(p, FD_PLANNERINFO_GLOB);
        let sz = fd_get(p, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
        let lt = fd_get(p, FD_PLANNERINFO_LIMIT_TUPLES);
        let rm = fd_get(p, FD_PLANNERINFO_ROWMARKS);
        let arl = fd_get(p, FD_PLANNERINFO_APPEND_REL_LIST);
        let pmok = fd_get(glob, FD_PLANNERGLOBAL_PARALLELMODEOK);
        [
            (qsl & 0xFFFF_FFFF) | (u64::from(pmok != 0) << 32) | ((sz & 0xFFFF_FFFF) << 33),
            lt,
            rm,
            arl,
        ]
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn planner_join_info(a: *mut c_void) -> Result<(u64, u64), SiftError> {
    Ok((
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_PLANNERINFO_EQ_CLASSES),
        crate::plan::host::client::fd_get(
            a,
            crate::plan::host::fields::FD_PLANNERINFO_JOIN_INFO_LIST,
        ),
    ))
}
pub fn relation_shape(a: *mut c_void) -> Result<(u64, u64, u64, u64), SiftError> {
    let out;

    out = {
        let rok = read::relopt_reloptkind(a);
        let rk = read::relopt_rtekind(a);
        [
            u64::from(rok == 0)
                | (if rk == 1 {
                    2
                } else if rk == 0 {
                    4
                } else {
                    0
                })
                | (u64::from(read::relopt_parallel(a) != 0) << 3)
                | ((read::relopt_max_attr(a) & 0xFFFF) << 16),
            crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_RELIDS),
            crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_RELOPTINFO_JOININFO),
            crate::plan::host::client::fd_get(
                a,
                crate::plan::host::fields::FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
            ),
        ]
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn join_summary(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let out;

    out = {
        let ji = read::planner_joins(a).cast::<c_void>();
        let n = list_length(ji.cast());
        let non_is = (0..n as i64)
            .any(|idx| !matches!(read::special_join_type(list_ptr(ji.cast(), idx)), 0 | 4));
        [n, u64::from(non_is), 0, 0]
    };
    Ok(out)
}
pub fn upper_targets(
    a: *mut c_void,
) -> Result<(*mut c_void, *mut c_void, *mut c_void, *mut c_void), SiftError> {
    let out;
    let p = a;
    out = {
        let u_ga = inspect::upper_target(p, 2) as usize as *mut c_void;
        let u_ord = inspect::upper_target(p, 6) as usize as *mut c_void;
        [
            u_ga,
            u_ord,
            (read::planner_group_keys(a)).cast::<c_void>(),
            (read::planner_sort_keys(a)).cast::<c_void>(),
        ]
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn relation(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let word = |id| crate::plan::host::client::fd_get(a as usize as *mut c_void, id);
    let out;
    let p = u2p(a);
    out = match c {
        0 => [
            read::relopt_relid(a as usize as *mut c_void),
            word(FD_RELOPTINFO_BASERESTRICTINFO),
            word(FD_RELOPTINFO_LATERAL_RELIDS),
            read::relopt_eclass(a as usize as *mut c_void),
        ],
        100.. => [u64_p(inspect::simple_rel(p, i64::from(c - 100))), 0, 0, 0],
        1 => nodes::fields(
            a as usize as *mut c_void,
            [
                crate::plan::host::fields::FD_PLANNERINFO_EQ_CLASSES,
                crate::plan::host::fields::FD_PLANNERINFO_JOIN_INFO_LIST,
            ],
        ),
        2 => {
            let ji = read::planner_joins(a as usize as *mut c_void).cast::<c_void>();
            let n = list_length(ji.cast());
            let non_is = (0..n as i64)
                .any(|idx| !matches!(read::special_join_type(list_ptr(ji.cast(), idx)), 0 | 4));
            [n, u64::from(non_is), 0, 0]
        }
        _ => {
            let qsl = fd_get(p, FD_PLANNERINFO_QUAL_SECURITY_LEVEL);
            let glob = fd_ptr(p, FD_PLANNERINFO_GLOB);
            let sz = fd_get(p, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
            let lt = fd_get(p, FD_PLANNERINFO_LIMIT_TUPLES);
            let rm = fd_get(p, FD_PLANNERINFO_ROWMARKS);
            let arl = fd_get(p, FD_PLANNERINFO_APPEND_REL_LIST);
            let pmok = fd_get(glob, FD_PLANNERGLOBAL_PARALLELMODEOK);
            [
                (qsl & 0xFFFF_FFFF) | (u64::from(pmok != 0) << 32) | ((sz & 0xFFFF_FFFF) << 33),
                lt,
                rm,
                arl,
            ]
        }
    };
    Ok(out)
}
pub fn equivalence(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let out;
    let p = u2p(a);
    if c == 0 {
        let bk = fd_get(p, FD_EQUIVALENCECLASS_EC_BROKEN);
        let hc = fd_get(p, FD_EQUIVALENCECLASS_EC_HAS_CONST);
        let hv = fd_get(p, FD_EQUIVALENCECLASS_EC_HAS_VOLATILE);
        let rids = fd_get(p, FD_EQUIVALENCECLASS_EC_RELIDS);
        let co = fd_get(p, FD_EQUIVALENCECLASS_EC_COLLATION);
        out = [
            u64::from(bk != 0) | (u64::from(hc != 0) << 1) | (u64::from(hv != 0) << 2),
            inspect::parent_members(p)?,
            rids,
            co,
        ];
    } else if c == 1 {
        let opf = fd_get(p, FD_EQUIVALENCECLASS_EC_OPFAMILIES);
        let ms = fd_get(p, FD_EQUIVALENCECLASS_EC_MEMBERS);
        out = [opf, ms, 0, 0];
    } else {
        let ex = fd_get(p, FD_EQUIVALENCEMEMBER_EM_EXPR);
        let ic = fd_get(p, FD_EQUIVALENCEMEMBER_EM_IS_CONST);
        let ich = fd_get(p, FD_EQUIVALENCEMEMBER_EM_IS_CHILD);
        let rids = fd_get(p, FD_EQUIVALENCEMEMBER_EM_RELIDS);
        out = [ex, u64::from(ic != 0) | (u64::from(ich != 0) << 1), rids, 0];
    };
    Ok(out)
}
