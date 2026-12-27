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
use crate::plan::host::client::{fd_batch, fd_get, fd_set, list_length, list_ptr, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::read_fields;
use crate::plan::host::{inspect, pg};
use crate::plan::scope::pg::nodes::{scope_expr, scope_node, scope_struct};
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
#[inline]
pub fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}
pub use crate::pg::p2u;
fn scope_code(ast: u8, plan: u8, path: u8) -> u64 {
    match ast {
        6 | 7 => u64::from(ast - 5),
        9 | 10 => u64::from(ast - 6),
        14 => 5,       // ScalarArrayOpExpr
        11 => 6,       // NullTest
        12 => 7,       // BoolExpr
        15 => 8,       // SubLink
        8 => 9,        // Param
        30 => 10,      // CaseExpr
        31 => 11,      // CaseWhen
        33 => 12,      // CoerceViaIO
        18 => 13,      // CoalesceExpr
        16 => 14,      // RelabelType
        13 => 15,      // BooleanTest
        32 => 16,      // CaseTestExpr
        38 => 17,      // DistinctExpr
        39 => 18,      // NullIfExpr
        27 => 19,      // SubPlan
        28 => 20,      // AlternativeSubPlan
        17 => 21,      // Aggref
        29 => 22,      // WindowFunc
        22 => 23,      // GroupingFunc
        21 => 24,      // PlaceHolderVar
        60 => 25,      // CurrentOfExpr
        61 => 26,      // NextValueExpr
        1 => 27,       // Query
        20 => 28,      // List
        52..=54 => 29, // IntList / OidList / XidList
        46 => 30,      // ArrayExpr
        37 => 31,      // SubscriptingRef
        4 => 32,       // JoinExpr
        3 => 33,       // FromExpr
        2 => 34,       // RangeTblRef
        44 => 39,      // MinMaxExpr
        40 => 40,      // RowCompareExpr
        34 => 41,      // CoerceToDomain
        50 => 42,      // CollateExpr
        36 => 43,      // FieldSelect
        35 => 44,      // ArrayCoerceExpr
        51 => 45,      // RowExpr
        58 => 46,      // ConvertRowtypeExpr
        59 => 47,      // NamedArgExpr
        5 => 48,       // SetOperationStmt
        19 => 49,      // TargetEntry
        _ => match plan {
            7 => 50,  // SubqueryScan
            21 => 51, // Append
            22 => 52, // MergeAppend
            23 => 53, // BitmapAnd
            24 => 54, // BitmapOr
            3 => 55,  // NestLoop
            1 => 56,  // HashJoin
            2 => 57,  // MergeJoin
            17 => 58, // SeqScan
            31 => 59, // SampleScan
            18 => 60, // IndexScan
            19 => 61, // IndexOnlyScan
            25 => 62, // BitmapHeapScan
            26 => 63, // TidScan
            27 => 64, // TidRangeScan
            20 => 65, // CustomScan
            _ => match path {
                10 => 35, // CustomPath
                20 => 36, // GatherPath
                11 => 37, // NestPath
                _ => 38,
            },
        },
    }
}
pub fn node_tag(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let (_, ast, plan, path, stripped) = node_tags(u2p(a), b == 1);
    out[1] = p2u(stripped);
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
    Ok(list_ptr(l as *const _, i.into()))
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
    Ok(pg::append(u2p(l), u2p(v))? as u64)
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
    Ok(pg::concat(u2p(a), u2p(b))? as u64)
}
#[inline]
pub fn list_make1(a: u64) -> Result<u64, SiftError> {
    Ok(pg::list1(u2p(a))? as u64)
}
#[inline]
pub fn list_member(l: u64, v: u64) -> Result<bool, SiftError> {
    Ok(l != 0 && pg::list_member(u2p(l), u2p(v))? != 0)
}
#[inline]
pub fn list_copy(l: u64) -> Result<u64, SiftError> {
    Ok(pg::copy_list(u2p(l))? as u64)
}
#[inline]
pub fn list_delete_ptr(l: u64, v: u64) -> Result<u64, SiftError> {
    Ok(pg::delete_ptr(u2p(l), u2p(v))? as u64)
}
#[inline]
pub fn lcons(v: u64, l: u64) -> Result<u64, SiftError> {
    Ok(pg::prepend(u2p(l), u2p(v))? as u64)
}
#[inline]
pub fn lappend_int(l: u64, v: i32) -> Result<u64, SiftError> {
    Ok(pg::append_int(u2p(l), i64::from(v))? as u64)
}
#[inline]
pub fn lappend_oid(l: u64, v: u32) -> Result<u64, SiftError> {
    Ok(pg::append_oid(u2p(l), u64::from(v))? as u64)
}
#[inline]
pub fn list_member_oid(l: u64, v: u32) -> Result<bool, SiftError> {
    Ok(l != 0 && ap_host::contains_oid(l as *const _, u64::from(v)) != 0)
}
#[inline]
pub fn list_append_unique_oid(l: u64, v: u32) -> Result<u64, SiftError> {
    Ok(pg::unique_oid(u2p(l), u64::from(v))? as u64)
}
#[inline]
pub fn list_copy_tail(l: u64, nskip: i32) -> Result<u64, SiftError> {
    Ok(pg::copy_tail(u2p(l), i64::from(nskip))? as u64)
}
#[inline]
pub fn list_member_ptr(l: u64, v: u64) -> Result<bool, SiftError> {
    Ok(l != 0 && ap_host::contains_ptr(l as *const _, u2p(v)) != 0)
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
    Ok(pg::bms_add_member(u2p(b), i64::from(x))? as u64)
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
    Ok(pg::bms_del_member(u2p(b), i64::from(x))? as u64)
}
#[inline]
pub fn bms_copy(b: u64) -> Result<u64, SiftError> {
    Ok(pg::bms_copy(u2p(b))? as u64)
}
#[inline]
pub fn bms_union(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg::bms_union(u2p(a), u2p(b))? as u64)
}
#[inline]
pub fn bms_intersect(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg::bms_intersect(u2p(a), u2p(b))? as u64)
}
#[inline]
pub fn bms_singleton(x: i32) -> Result<u64, SiftError> {
    Ok(pg::bms_singleton(i64::from(x))? as u64)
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
pub fn bms_add_range(lo: i32, hi: i32) -> Result<u64, SiftError> {
    Ok(pg::bms_add_range(ptr::null_mut(), i64::from(lo), i64::from(hi))? as u64)
}
#[inline]
pub fn bms_equal(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(a as *const _).equals(ap_host::bitmap(b as *const _)))
}
pub fn list_concat_copy(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(pg::concat_copy(u2p(a), u2p(b))? as u64)
}
pub fn list_member_int(l: u64, x: i32) -> Result<bool, SiftError> {
    Ok(l != 0 && ap_host::contains_int(l as *const _, i64::from(x)) != 0)
}
pub fn list_make1_int(x: i32) -> Result<u64, SiftError> {
    Ok(pg::int_list(i64::from(x))? as u64)
}
pub fn bms_membership(b: u64) -> u64 {
    ap_host::bitmap(b as *const _).membership()
}
pub fn variable(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    Ok(if c == 0 {
        [
            read::var_no(a),
            read::var_attno(a),
            read::var_levelsup(a),
            read::var_nulling(a),
        ]
    } else {
        [
            read::var_type(a),
            read::var_typmod(a),
            read::var_collid(a),
            0,
        ]
    })
}
pub fn constant(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    Ok([
        if c == 1 {
            read::const_collid(a)
        } else {
            read::const_isnull(a)
        },
        read::const_type(a),
        read::const_value(a),
        read::const_byval(a) | ((read::const_len(a) & 0xffff) << 16),
    ])
}
pub fn expression(a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    out[0] = scope_expr(a, b, c, &mut out)?;
    Ok(out)
}
pub fn node_fields(a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    scope_node(a, b, c, &mut out);
    Ok(out)
}
pub fn query_fields(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    Ok(match c {
        0 => {
            let select = read::query_command_type(a) == 1;
            let jt = read::query_jointree(a);
            let base = select
                && read::query_has_aggs(a) == 0
                && read::query_has_window_funcs(a) == 0
                && read::query_has_target_srfs(a) == 0
                && read::query_has_modifying_cte(a) == 0
                && read::query_group_clause(a) == 0
                && read::query_grouping_sets(a) == 0
                && read::query_having_qual(a) == 0
                && read::query_distinct_clause(a) == 0
                && read::query_sort_clause(a) == 0
                && read::query_limit_count(a) == 0
                && read::query_limit_offset(a) == 0
                && read::query_row_marks(a) == 0;
            let vshape = base
                && read::query_has_distinct_on(a) == 0
                && read::query_has_sub_links(a) == 0
                && read::query_has_row_security(a) == 0
                && read::query_set_operations(a) == 0
                && read::query_cte_list(a) == 0
                && jt != 0
                && read::from_quals(jt) == 0;
            [
                u64::from(select) | (u64::from(vshape) << 1) | (u64::from(base) << 2),
                read::query_rtable(a),
                jt,
                read::query_target_list(a),
            ]
        }
        1 => [
            read::query_set_operations(a),
            read::query_cte_list(a),
            read::query_having_qual(a),
            read::query_sort_clause(a),
        ],
        2 => [
            read::query_has_aggs(a)
                | (read::query_has_window_funcs(a) << 1)
                | (read::query_has_target_srfs(a) << 2)
                | (read::query_has_row_security(a) << 3)
                | (read::query_has_distinct_on(a) << 4)
                | (read::query_has_sub_links(a) << 5)
                | (read::query_has_modifying_cte(a) << 6),
            read::query_group_clause(a),
            read::query_grouping_sets(a),
            read::query_distinct_clause(a),
        ],
        _ => [
            read::query_limit_count(a),
            read::query_limit_offset(a),
            u64::from(read::query_limit_option(a) == LIMIT_OPTION_COUNT),
            read::query_row_marks(a),
        ],
    })
}
pub fn range_table(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    Ok(match c {
        0 => {
            let k = match read::rte_kind(a) {
                5 => 1,
                1 => 2,
                6 => 3,
                3 => 4,
                0 => 5,
                2 => 6,
                _ => 0,
            };
            [
                k | (read::rte_lateral(a) << 4)
                    | (u64::from(read::rte_security_quals(a) != 0) << 5)
                    | (read::rte_self_reference(a) << 6)
                    | (read::rte_security_barrier(a) << 8),
                match k {
                    1 => read::rte_values_lists(a),
                    2 => read::rte_subquery(a),
                    _ => 0,
                },
                read::rte_ctelevelsup(a),
                0,
            ]
        }
        1 => [read::rte_relid(a), read::rte_relkind(a) & 0xFF, 0, 0],
        _ => [
            read::rte_inh(a)
                | (u64::from(read::rte_tablesample(a) != 0) << 1)
                | (read::rte_funcordinality(a) << 2)
                | ((read::rte_jointype(a) & 0xFFFF_FFFF) << 8),
            read::rte_functions(a),
            read::rte_ctename(a),
            read::rte_joinaliasvars(a),
        ],
    })
}
pub fn relation(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let out;
    let p = u2p(a);
    out = match c {
        0 => [
            read::relopt_relid(a),
            read::relopt_baserestrictinfo(a),
            read::relopt_lateral_relids(a),
            read::relopt_eclass(a),
        ],
        3 => {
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
                read::relopt_relids(a),
                read::relopt_joininfo(a),
                read::relopt_cheapest_total_path(a),
            ]
        }
        4 => [
            read::relopt_rows(a),
            read::relopt_pages(a),
            read::relopt_indexlist(a),
            read::relopt_subroot(a),
        ],
        5 => [
            read::relopt_reltarget(a),
            read::relopt_pathlist(a),
            read::relopt_notnullattnums(a),
            read::relopt_tuples(a),
        ],
        100.. => [inspect::simple_rel(p, i64::from(c - 100)), 0, 0, 0],
        1 => [read::planner_classes(a), read::planner_joins(a), 0, 0],
        2 => {
            let ji = u2p(read::planner_joins(a));
            let n = list_length(ji.cast());
            let non_is = (0..n as i64)
                .any(|idx| !matches!(read::special_join_type(list_ptr(ji.cast(), idx)), 0 | 4));
            [n, u64::from(non_is), 0, 0]
        }
        6 => [
            read::planner_parse(a),
            read::planner_baserels(a),
            read::planner_groups(a),
            read::planner_parent(a),
        ],
        7 => {
            let u_ga = inspect::upper_target(p, 2);
            let u_ord = inspect::upper_target(p, 6);
            [
                u_ga,
                u_ord,
                read::planner_group_keys(a),
                read::planner_sort_keys(a),
            ]
        }
        _ => {
            read_fields!(
                p,
                qsl = FD_PLANNERINFO_QUAL_SECURITY_LEVEL,
                glob = FD_PLANNERINFO_GLOB,
                sz = FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                lt = FD_PLANNERINFO_LIMIT_TUPLES,
                rm = FD_PLANNERINFO_ROWMARKS,
                arl = FD_PLANNERINFO_APPEND_REL_LIST
            );
            let pmok = fd_get(u2p(glob), FD_PLANNERGLOBAL_PARALLELMODEOK);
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
        read_fields!(
            p,
            bk = FD_EQUIVALENCECLASS_EC_BROKEN,
            hc = FD_EQUIVALENCECLASS_EC_HAS_CONST,
            hv = FD_EQUIVALENCECLASS_EC_HAS_VOLATILE,
            rids = FD_EQUIVALENCECLASS_EC_RELIDS,
            co = FD_EQUIVALENCECLASS_EC_COLLATION
        );
        out = [
            u64::from(bk != 0) | (u64::from(hc != 0) << 1) | (u64::from(hv != 0) << 2),
            inspect::parent_members(p)?,
            rids,
            co,
        ];
    } else if c == 1 {
        let [opf, ms] = fd_batch(
            p,
            [
                FD_EQUIVALENCECLASS_EC_OPFAMILIES,
                FD_EQUIVALENCECLASS_EC_MEMBERS,
            ],
        );
        out = [opf, ms, 0, 0];
    } else {
        read_fields!(
            p,
            ex = FD_EQUIVALENCEMEMBER_EM_EXPR,
            ic = FD_EQUIVALENCEMEMBER_EM_IS_CONST,
            ich = FD_EQUIVALENCEMEMBER_EM_IS_CHILD,
            rids = FD_EQUIVALENCEMEMBER_EM_RELIDS
        );
        out = [ex, u64::from(ic != 0) | (u64::from(ich != 0) << 1), rids, 0];
    };
    Ok(out)
}
pub fn plan_fields(a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    scope_struct(a, b, c, &mut out)?;
    Ok(out)
}
