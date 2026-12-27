//! Unified `agg_plan_pg_{a,b,c,d,e}.c` backend for `agg::plan::scope::pg_leaf`.
//! Replaces `sift_scope_pg_cb`, `sift_pg_scope_cat`, and `sift_pg_scope_exec`
//! from the retired `src/host_pg/agg_plan_pg_scope.c`.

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
use crate::plan::host::inlines::{host_op, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::pg_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{
    SiftApArgs, fd_batch, fd_get, fd_set, list_length, list_ptr, node_tags, read,
};
use crate::plan::host::fields::*;

use crate::plan::scope::pg::nodes::{scope_expr, scope_node, scope_struct};

#[inline]
pub fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

#[inline]
pub fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

pub fn scope_tag_code(n: *const c_void) -> u64 {
    if n.is_null() {
        return 0;
    }
    let (_, ast, plan, path, _) = node_tags(n, false);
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

pub fn pg_raw_ap(ctx: *mut c_void, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        1 => {
            let (_, _, _, _, stripped) = node_tags(u2p(a), b == 1);
            out[1] = p2u(stripped);
            out[0] = scope_tag_code(stripped);
        }
        2 => {
            let l = u2p(a);
            out[0] = if c >= 0 {
                match b {
                    1 => crate::plan::host::client::list_int(l, c.into()),
                    2 => crate::plan::host::client::list_oid(l, c.into()),
                    _ => crate::plan::host::client::list_ptr(l, c.into()),
                }
            } else {
                match c {
                    -1 => list_length(l),
                    -2 => pg_leaf::append(l, u2p(b))? as usize as u64,
                    -3 => {
                        pg_leaf::free_list(l)?;
                        0
                    }
                    -4 => pg_leaf::concat(l, u2p(b))? as usize as u64,
                    -5 => pg_leaf::concat_copy(l, u2p(b))? as usize as u64,
                    -6 => pg_leaf::list1(l)? as usize as u64,
                    -7 => pg_leaf::list_member(l, u2p(b))?,
                    -8 => crate::plan::host::client::contains_int(l, b as i64),
                    -9 => pg_leaf::copy_list(l)? as usize as u64,
                    -10 => pg_leaf::delete_ptr(l, u2p(b))? as usize as u64,
                    -12 => pg_leaf::prepend(l, u2p(b))? as usize as u64,
                    -13 => pg_leaf::append_int(l, b as i64)? as usize as u64,
                    -14 => pg_leaf::append_oid(l, b)? as usize as u64,
                    -15 => crate::plan::host::client::contains_oid(l, b),
                    -16 => pg_leaf::unique_oid(l, b)? as usize as u64,
                    -17 => pg_leaf::copy_tail(l, b as i64)? as usize as u64,
                    -18 => crate::plan::host::client::contains_ptr(l, u2p(b)),
                    -19 => {
                        crate::plan::host::client::list_replace(l, 0, u2p(b));
                        0
                    }
                    _ => pg_leaf::int_list(a as i64)? as usize as u64,
                }
            };
        }
        3 => {
            let bs = u2p(a);
            out[0] = match c {
                0 => crate::plan::host::client::bitmap(bs).next((b as i64) as i32) as u64,
                1 => u64::from(crate::plan::host::client::bitmap(bs).member((b as i64) as i32)),
                2 => pg_leaf::bms_add_member(bs, b as i64)? as usize as u64,
                3 => u64::from(
                    crate::plan::host::client::bitmap(bs)
                        .overlaps(crate::plan::host::client::bitmap(u2p(b))),
                ),
                4 => u64::from(
                    crate::plan::host::client::bitmap(bs)
                        .subset(crate::plan::host::client::bitmap(u2p(b))),
                ),
                5 => {
                    pg_leaf::bms_free(bs)?;
                    0
                }
                6 => crate::plan::host::client::bitmap(bs).count(),
                7 => pg_leaf::bms_del_member(bs, b as i64)? as usize as u64,
                8 => pg_leaf::bms_copy(bs)? as usize as u64,
                9 => pg_leaf::bms_union(bs, u2p(b))? as usize as u64,
                10 => pg_leaf::bms_intersect(bs, u2p(b))? as usize as u64,
                11 => pg_leaf::bms_singleton(a as i64)? as usize as u64,
                12 => u64::from(bs.is_null()),
                13 => crate::plan::host::client::bitmap(bs).membership(),
                14 => crate::plan::host::client::bitmap(bs).next(-1) as u64,
                15 => pg_leaf::bms_add_range(ptr::null_mut(), a as i64, b as i64)? as usize as u64,
                _ => u64::from(
                    crate::plan::host::client::bitmap(bs)
                        .equals(crate::plan::host::client::bitmap(u2p(b))),
                ),
            };
        }
        4 => {
            if c == 0 {
                out = fd_batch(
                    u2p(a),
                    [
                        FD_VAR_VARNO,
                        FD_VAR_VARATTNO,
                        FD_VAR_VARLEVELSUP,
                        FD_VAR_VARNULLINGRELS,
                    ],
                );
            } else {
                read_fields!(
                    u2p(a),
                    ty = FD_VAR_VARTYPE,
                    tm = FD_VAR_VARTYPMOD,
                    co = FD_VAR_VARCOLLID
                );
                out = [ty, tm, co, 0];
            }
        }
        5 => {
            read_fields!(
                u2p(a),
                nl = FD_CONST_CONSTISNULL,
                ty = FD_CONST_CONSTTYPE,
                val = FD_CONST_CONSTVALUE,
                bv = FD_CONST_CONSTBYVAL,
                len = FD_CONST_CONSTLEN,
                co = FD_CONST_CONSTCOLLID
            );
            out = [
                if c == 1 { co } else { u64::from(nl != 0) },
                ty,
                val,
                u64::from(bv != 0) | ((len & 0xFFFF) << 16),
            ];
        }
        6 => out[0] = scope_expr(a, b, c, &mut out)?,
        7 => scope_node(a, b, c, &mut out),
        8 => {
            out = match c {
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
                        && fd_get(u2p(jt), FD_FROMEXPR_QUALS) == 0;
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
            };
        }
        9 => {
            out = match c {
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
            };
        }
        10 => {
            let p = u2p(a);
            if c >= 100 {
                out[0] = inspect::simple_rel(p, i64::from(c - 100));
            } else if c == 0 {
                read_fields!(
                    p,
                    rid = FD_RELOPTINFO_RELID,
                    bri = FD_RELOPTINFO_BASERESTRICTINFO,
                    lrel = FD_RELOPTINFO_LATERAL_RELIDS,
                    hej = FD_RELOPTINFO_HAS_ECLASS_JOINS
                );
                out = [rid, bri, lrel, u64::from(hej != 0)];
            } else if c == 3 {
                read_fields!(
                    p,
                    rok = FD_RELOPTINFO_RELOPTKIND,
                    rk = FD_RELOPTINFO_RTEKIND,
                    cp = FD_RELOPTINFO_CONSIDER_PARALLEL,
                    ma = FD_RELOPTINFO_MAX_ATTR,
                    rids = FD_RELOPTINFO_RELIDS,
                    ji = FD_RELOPTINFO_JOININFO,
                    ctp = FD_RELOPTINFO_CHEAPEST_TOTAL_PATH
                );
                out = [
                    u64::from(rok == 0)
                        | (if rk == 1 {
                            2
                        } else if rk == 0 {
                            4
                        } else {
                            0
                        })
                        | (u64::from(cp != 0) << 3)
                        | ((ma & 0xFFFF) << 16),
                    rids,
                    ji,
                    ctp,
                ];
            } else if c == 4 {
                out = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_ROWS,
                        FD_RELOPTINFO_PAGES,
                        FD_RELOPTINFO_INDEXLIST,
                        FD_RELOPTINFO_SUBROOT,
                    ],
                );
            } else if c == 5 {
                out = fd_batch(
                    p,
                    [
                        FD_RELOPTINFO_RELTARGET,
                        FD_RELOPTINFO_PATHLIST,
                        FD_RELOPTINFO_NOTNULLATTNUMS,
                        FD_RELOPTINFO_TUPLES,
                    ],
                );
            } else if c == 9 {
                out[0] = if b == 0 {
                    let mut ap = SiftApArgs::default();
                    host_op!(ap, unnest_plan, u = [12, 32], p = [p, ctx])?;
                    ap.p[0]
                } else {
                    pg_leaf::planner_rte(p, b)?
                } as u64;
            } else if c == 1 {
                let [ec, ji] = fd_batch(
                    p,
                    [FD_PLANNERINFO_EQ_CLASSES, FD_PLANNERINFO_JOIN_INFO_LIST],
                );
                out = [ec, ji, 0, 0];
            } else if c == 2 {
                let ji = u2p(fd_get(p, FD_PLANNERINFO_JOIN_INFO_LIST));
                let n = list_length(ji);
                let mut non_is = 0u64;
                for idx in 0..n as i64 {
                    let sj = u2p(list_ptr(ji, idx));
                    let jt = fd_get(sj, FD_SPECIALJOININFO_JOINTYPE);
                    if jt != 0 && jt != 4 {
                        non_is = 1;
                    }
                }
                out = [n, non_is, 0, 0];
            } else if c == 6 {
                out = fd_batch(
                    p,
                    [
                        FD_PLANNERINFO_PARSE,
                        FD_PLANNERINFO_ALL_BASERELS,
                        FD_PLANNERINFO_PROCESSED_GROUPCLAUSE,
                        FD_PLANNERINFO_PARENT_ROOT,
                    ],
                );
            } else if c == 7 {
                let u_ga = inspect::upper_target(p, 2);
                let u_ord = inspect::upper_target(p, 6);
                let [gpk, spk] = fd_batch(
                    p,
                    [FD_PLANNERINFO_GROUP_PATHKEYS, FD_PLANNERINFO_SORT_PATHKEYS],
                );
                out = [u_ga, u_ord, gpk, spk];
            } else {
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
                out = [
                    (qsl & 0xFFFF_FFFF) | (u64::from(pmok != 0) << 32) | ((sz & 0xFFFF_FFFF) << 33),
                    lt,
                    rm,
                    arl,
                ];
            }
        }
        11 => {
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
            }
        }
        12 => scope_struct(a, b, c, &mut out)?,
        _ => {}
    }
    Ok(out)
}

/// Direct C-ABI export `sift_scope_pg_cb` invoked by `sift_scope_run` -> `sift_rs_scope_ops_run`.
///
/// # Safety
/// `out` must point to 4 writable `u64`s; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_pg_cb(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let res = pg_raw_ap(ctx, op, a, b, c)?;
        if !out.is_null() {
            // SAFETY: caller passes a 4-element writable output array.
            unsafe { ptr::copy_nonoverlapping(res.as_ptr(), out, 4) };
        }
        Ok(())
    })
}
