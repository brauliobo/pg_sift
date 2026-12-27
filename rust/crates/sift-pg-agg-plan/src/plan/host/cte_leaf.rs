//! Unified `agg_plan_pg_{a,b,c,d}.c` backend for `agg::plan::cte::leaf::leaf`.
//! Replaces `sift_pg_pl_cte_leaf` from the retired `src/host_pg/agg_plan_pg_pl_cte.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::inlines::{copy_string, host_op};
use crate::plan::host::inspect;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use crate::abi::consts::{
    PVC_RECURSE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, PVC_RECURSE_WINDOWFUNCS,
};
use crate::plan::host::client as ap_host;
use crate::plan::host::client::SiftApArgs;

#[inline]
fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

fn eval_pred(sub: u64, a: &[u64; 8], out: &mut [u64; 8]) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    let p1 = u2p(a[1]);
    let p2 = u2p(a[2]);
    let p3 = u2p(a[3]);
    match sub {
        0 => out[0] = pg_leaf::ast_subplans(p1)?,
        1 => out[0] = pg_leaf::ast_agg(p1)?,
        2 => out[0] = pg_leaf::ast_aggs_at_level(p1, a[2] as i64)?,
        3 => out[0] = pg_leaf::ast_window(p1)?,
        4 => out[0] = pg_leaf::ast_returns_set(p1)?,
        5 | 6 | 10 | 11 | 12 | 22 | 29 | 107 | 108 => {
            ap.u[0] = 10;
            ap.i[0] = match sub {
                5 => 9,
                6 => 10,
                10 => 11,
                11 => 12,
                12 => 13,
                22 => 1,
                29 => 8,
                107 => 4,
                _ => 0,
            };
            host_op!(ap, unnest_plan, p = [p1, p2], i[1] = [a[2] as i64])?;
            out[0] = ap.u[0];
        }
        40 => out[0] = pg_leaf::ast_leader_only(p1)?,
        41 => {
            let l1 = pg_leaf::list1(p1)?;
            out[0] = pg_leaf::ast_refuted(l1, p2, 0)?;
        }
        42 => {
            let ap = pg_leaf::sort_expression(p1, p2)?;
            out[0] = ap as usize as u64;
        }
        43 => {
            let [gs, gd] = ap_host::fd_batch(
                p1,
                [
                    crate::plan::host::fields::FD_QUERY_GROUPINGSETS,
                    crate::plan::host::fields::FD_QUERY_GROUPDISTINCT,
                ],
            );
            let ap = pg_leaf::group_sets(u2p(gs), gd, a[2] as i64)?;
            out[0] = ap as usize as u64;
        }
        44 => out[0] = pg_leaf::ast_const_list(p1),
        45 => out[0] = pg_leaf::ast_ands_explicit(p1)? as usize as u64,
        46 => {
            out[0] = pg_leaf::ast_jointree_relids(p1, u64::from(a[2] != 0), u64::from(a[2] != 0))?
                as usize as u64
        }
        47 => out[0] = pg_leaf::ast_add_nulling(p1, p2, p3)? as usize as u64,
        53 => {
            host_op!(ap, unnest_plan, u = [9], i = [0])?;
            out[0] = ap.u[0];
        }
        60 => {
            let settings = crate::plan::host::snapshot::planner_settings();
            out[0] = (settings.flags >> 7) & 1;
        }
        61 => {
            out[0] = inspect::scan_flags(p1) & 3;
        }
        62 => out[0] = pg_leaf::operator_info(a[1])?.function,
        63 => out[0] = pg_leaf::ast_copy(p1)? as usize as u64,
        64 => out[0] = pg_leaf::alloc_zero(a[1])? as usize as u64,
        65 => out[0] = copy_string(p1)? as usize as u64,
        66 => {
            let settings = crate::plan::host::snapshot::planner_settings();
            out[0] = settings.current_context as usize as u64;
        }
        67 => out[0] = pg_leaf::switch(p1) as usize as u64,
        68 => {
            let name = CString::new("sift cte proof").unwrap_or_default();
            out[0] = pg_leaf::create_context(p1, name.as_ptr().cast_mut().cast())? as usize as u64;
        }
        69 => out[0] = pg_leaf::own(ptr::null_mut(), p1, p2)? as usize as u64,
        70 => {
            let settings = crate::plan::host::snapshot::plan_limits();
            out[0] = settings.cte_steps;
            out[1] = settings.derived;
            let settings = crate::plan::host::snapshot::planner_settings();
            out[2] = u64::from((settings.version & 0xFFFF_FFFF) >= 180_000);
        }
        71 => {
            let ap = pg_leaf::expression_info(p1)?;
            out[0] = ap.ty;
            out[1] = ap.typmod as u64;
            out[2] = ap.collation;
        }
        76 => out[0] = pg_leaf::append(p1, p2)? as usize as u64,
        77 => out[0] = pg_leaf::unique_ptr(p1, p2)? as usize as u64,
        78 => out[0] = crate::plan::host::client::contains_ptr(p1, p2),
        79 => out[0] = pg_leaf::copy_list(p1)? as usize as u64,
        80 => out[0] = pg_leaf::copy_tail(p1, a[2] as i64)? as usize as u64,
        81 => out[0] = pg_leaf::prepend(p2, p1)? as usize as u64,
        82 => out[0] = pg_leaf::append_int(p1, a[2] as i64)? as usize as u64,
        83 => out[0] = pg_leaf::append_oid(p1, a[2])? as usize as u64,
        84 => out[0] = pg_leaf::insert(p1, a[2] as i64, p3)? as usize as u64,
        85 => out[0] = pg_leaf::concat(p1, p2)? as usize as u64,
        86 => out[0] = pg_leaf::unique_oid(p1, a[2])? as usize as u64,
        87 => {
            out[0] = u64::from(crate::plan::host::client::bitmap(p1).member((a[2] as i64) as i32))
        }
        88 => out[0] = u64::from(p1.is_null()),
        89 => {
            out[0] =
                crate::plan::host::client::bitmap(p1).next((i64::from(a[2] as i32)) as i32) as u64
        }
        90 => out[0] = pg_leaf::bms_add_member(p1, a[2] as i64)? as usize as u64,
        91 => {
            out[0] = u64::from(
                crate::plan::host::client::bitmap(p1)
                    .overlaps(crate::plan::host::client::bitmap(p2)),
            )
        }
        92 => {
            out[0] = u64::from(
                crate::plan::host::client::bitmap(p1).subset(crate::plan::host::client::bitmap(p2)),
            )
        }
        93 => out[0] = crate::plan::host::client::bitmap(p1).count(),
        94 => out[0] = pg_leaf::bms_copy(p1)? as usize as u64,
        95 => out[0] = pg_leaf::bms_del_member(p1, a[2] as i64)? as usize as u64,
        96 => out[0] = pg_leaf::bms_del_members(p1, p2)? as usize as u64,
        97 => out[0] = pg_leaf::bms_union(p1, p2)? as usize as u64,
        98 => out[0] = pg_leaf::bms_add_members(p1, p2)? as usize as u64,
        99 => out[0] = pg_leaf::bms_singleton(a[1] as i64)? as usize as u64,
        101 => out[0] = pg_leaf::ast_equal(p1, p2)?,
        102 => out[0] = pg_leaf::ast_ands_implicit(p1)? as usize as u64,
        103 => {
            let flags = PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS;
            out[0] = ap_host::pull_vars(p1, flags)? as usize as u64;
        }
        104 => out[0] = pg_leaf::ast_varnos(p1, ptr::null_mut())? as usize as u64,
        105 => out[0] = pg_leaf::ast_tle_by_resno(p1, a[2] as i64) as usize as u64,
        106 => out[0] = pg_leaf::ast_volatile(p1)?,
        109 => out[0] = pg_leaf::ast_has_vars(p1)?,
        110 => out[0] = pg_leaf::ast_vars_at_level(p1, a[2] as i64)?,
        111 => out[0] = pg_leaf::ast_sublink(p1)?,
        113 => out[0] = pg_leaf::ast_vars_of_level(p1, a[2] as i64)? as usize as u64,
        114 => out[0] = pg_leaf::ast_is_not(p1),
        115 => out[0] = pg_leaf::ast_not_arg(p1) as usize as u64,
        117 => {
            host_op!(ap, unnest_plan, u = [12, 35], p = [p1])?;
            out[0] = ap.p[0] as usize as u64;
        }
        118 => out[0] = crate::plan::host::client::list_slot(p1, a[2] as i64),
        119..=125 => {
            let kind = match sub {
                119 => 1,
                120 => 2,
                121 => 6,
                122 => 19,
                123 => 32,
                124 => 9,
                _ => 33,
            };
            out[0] = pg_leaf::make_or_copy(kind, core::ptr::null_mut())? as u64;
        }
        126 => {
            out[0] = pg_leaf::make_var(a[1], a[2] as i64, a[3], i64::from(a[4] as i32), a[5], a[6])?
                as usize as u64;
        }
        127 => {
            out[0] = pg_leaf::make_const(
                a[1],
                -1,
                0,
                if a[2] == 1 { 4 } else { 8 },
                if a[2] == 1 { a[3] as u32 as u64 } else { a[3] },
                0,
                1,
            )? as usize as u64;
        }
        128 => {
            out[0] = pg_leaf::null_const(a[1], i64::from(a[2] as i32), a[3])? as usize as u64;
        }
        129 => {
            out[0] = pg_leaf::bool_const(u64::from(a[1] != 0), 0)? as usize as u64;
        }
        130 => {
            out[0] = pg_leaf::target_entry(
                p1,
                a[2] as i64,
                p3,
                u64::from(a[3] != 0),
                i64::from(a[4] != 0),
            )? as usize as u64;
        }
        131 => {
            out[0] = pg_leaf::from_expr(p1, p2)? as usize as u64;
        }
        132 => {
            out[0] = pg_leaf::bool_expr(a[1] as i64, p2, -1)? as usize as u64;
        }
        134 => {
            out[0] = pg_leaf::make_alias(p1, 1, p2)? as usize as u64;
        }
        135 => {
            out[0] = pg_leaf::make_string(p1, 1)? as usize as u64;
        }
        136 => {
            out[0] = pg_leaf::make_integer(a[1] as i64)? as usize as u64;
        }
        137 => {
            out[0] = pg_leaf::grouping_set(a[1] as i64, p2, -1)? as usize as u64;
        }
        142 => {
            let ap = pg_leaf::table_open(a[1], a[2] as i64)?;
            out[0] = ap as usize as u64;
        }
        143 => {
            let ap = pg_leaf::relation_indexes(p1)?;
            out[0] = ap as usize as u64;
        }
        144 => {
            let ap = pg_leaf::index_open(a[1], 1)?;
            out[0] = ap as usize as u64;
        }
        145 => out[0] = pg_leaf::ast_attrmap(a[1] as i64)? as usize as u64,
        146 => {
            let ap = pg_leaf::column_default(p1, a[2] as i64)?;
            out[0] = ap as usize as u64;
        }
        149 => {
            let relation_info = inspect::relation_info(p1);
            out[0] = relation_info.oid;
        }
        150 => {
            // SAFETY: caller guarantees `p1` and `p2` are valid non-overlapping buffers of length `a[3]`.
            unsafe { ptr::copy_nonoverlapping(p2.cast::<u8>(), p1.cast::<u8>(), a[3] as usize) };
            out[0] = a[1];
        }
        151 => {
            let settings = crate::plan::host::snapshot::planner_constants();
            out[0] = settings.plan_sizes;
        }
        152 => {
            let settings = crate::plan::host::snapshot::planner_constants();
            out[0] = settings.store_sizes;
        }
        157 => {
            let ops = ap_host::fd_get(p1, crate::plan::host::fields::FD_AGGPLAN_OPS);
            let features = inspect::features(u2p(ops));
            let j = features.json;
            out[0] = ((j >> 5) & 1)
                | ((j & 1) << 1)
                | (((j >> 6) & 1) << 2)
                | (((j >> 7) & 1) << 3)
                | (((j >> 8) & 1) << 4)
                | (((j >> 9) & 1) << 5);
        }
        _ => {
            ap.u[0] = sub;
            ap.p[0] = p1;
            ap.p[1] = p2;
            ap.p[2] = p3;
            ap.p[3] = u2p(a[4]);
            ap.p[4] = u2p(a[5]);
            ap.u[1] = match sub {
                17 => a[5],
                26 | 49 | 50 | 54 | 116 | 133 | 138 | 148 => a[1],
                100 | 158 => a[2],
                155 => a[3],
                _ => a[2],
            };
            ap.u[2] = match sub {
                133 | 158 => a[3],
                148 => a[2],
                _ => a[3],
            };
            ap.i[0] = match sub {
                32 | 39 | 133 | 155 | 156 | 159 | 161 => a[2] as i64,
                154 => a[4] as i64,
                _ => a[2] as i64,
            };
            if sub == 156 {
                ap.p[1] = u2p(a[3]);
            }
            if sub == 154 {
                ap.p[3] = u2p(a[5]);
            }
            operations::cte_predicate(&mut ap)?;
            out[0] = ap.u[0];
        }
    }
    Ok(())
}

pub fn leaf_ap(op: u16, a: &[u64; 8]) -> Result<[u64; 8], SiftError> {
    let mut out = [0u64; 8];
    let mut ap = SiftApArgs::default();
    match op {
        7 => eval_pred(a[0], a, &mut out)?,
        8 => match a[0] {
            0 | 1 => {
                if a[0] == 0 {
                    pg_leaf::ast_increment_levels(
                        u2p(a[1]),
                        i64::from(a[2] as i32),
                        i64::from(a[3] as i32),
                    )?
                } else {
                    pg_leaf::ast_offset_vars(
                        u2p(a[1]),
                        i64::from(a[2] as i32),
                        i64::from(a[3] as i32),
                    )?
                };
            }
            2 => {
                pg_leaf::ast_change_vars(u2p(a[1]), a[2], a[3], i64::from(a[4] as i32))?;
            }
            3 => {
                host_op!(
                    ap,
                    cte_predicate,
                    u = [163, a[2]],
                    p = [u2p(a[1]), u2p(a[3])]
                )?;
            }
            4 => {
                pg_leaf::ast_combine_tables(u2p(a[1]), u2p(a[2]))?;
            }
            5 => {
                pg_leaf::free(u2p(a[1]))?;
            }
            6 => {
                host_op!(
                    ap,
                    cte_predicate,
                    u = [164],
                    p = [u2p(a[1]), u2p(a[2]), u2p(a[3]), u2p(a[4]), u2p(a[5])]
                )?;
            }
            7 => {
                host_op!(ap, cte_predicate, u = [165], p = [u2p(a[1]), u2p(a[2])])?;
                out[0] = ap.u[0];
                out[1] = ap.u[1];
            }
            8 => {
                pg_leaf::ast_set_op(u2p(a[1]))?;
            }
            9 => {
                pg_leaf::free_list(u2p(a[1]))?;
            }
            10 => {
                pg_leaf::bms_free(u2p(a[1]))?;
            }
            11 => {
                pg_leaf::table_close(u2p(a[1]), 0)?;
            }
            12 => {
                pg_leaf::index_close(u2p(a[1]), 0)?;
            }
            13 => {
                pg_leaf::ast_check_stack()?;
            }
            _ => {}
        },
        10 => {
            let ap = pg_leaf::constant_value(u2p(a[0]), a[1] as i64)?;
            out[0..7].copy_from_slice(&[
                ap.is_null,
                ap.ty,
                ap.value,
                ap.finite,
                ap.date_or_sign,
                ap.months_days,
                ap.time,
            ]);
        }
        11 => match a[0] {
            0 | 1 => {
                let ap = pg_leaf::evaluate_node(a[0] as i64, u2p(a[1]))?;
                out[0] = ap.ok;
                out[1] = ap.node as usize as u64;
            }
            2 => {
                let c1 = ap_host::fd_get(u2p(a[1]), crate::plan::host::fields::FD_CONST_CONSTVALUE);
                let c2 = ap_host::fd_get(u2p(a[2]), crate::plan::host::fields::FD_CONST_CONSTVALUE);
                out[0] = if a[3] != 0 {
                    let c3 =
                        ap_host::fd_get(u2p(a[3]), crate::plan::host::fields::FD_CONST_CONSTVALUE);
                    let ap = pg_leaf::numeric_compare(c3, 0, 0)?;
                    ap as u64
                } else {
                    1
                };
                let ap = pg_leaf::numeric_compare(c1, c2, 0)?;
                out[1] = ap as u64;
            }
            3 | 4 => {
                let ap = pg_leaf::evaluate_step(
                    a[4],
                    i64::from(a[0] == 4),
                    u2p(a[1]),
                    u2p(a[2]),
                    u2p(a[3]),
                )?;
                out[0] = ap.ok;
                out[1] = ap.comparison;
                out[2] = ap.node as usize as u64;
                out[3] = ap.next;
            }
            5 => {
                let ap = pg_leaf::timestamp_bounds(
                    a[1],
                    u2p(a[2]),
                    u2p(a[5]),
                    a[3] as i64,
                    a[4] as i64,
                )?;
                out[0..3].copy_from_slice(&[ap.lo, ap.hi, ap.next]);
            }
            _ => {}
        },
        12 => match a[0] {
            0 => {
                let ap = pg_leaf::lookup_procedure(a[1])?;
                let pf = ap.flags;
                out[0] = if ap.found != 0 {
                    (pf & 15) | (((pf >> 5) & 1) << 4)
                } else {
                    0
                };
                out[1] = ap.json_builder;
                if a[2] != 0 && ap.found != 0 {
                    out[2] = ap.series;
                }
            }
            1 => {
                if a[1] != 0 {
                    let fno = u64::from(sift_abi::pg::FIRST_NORMAL_OID);
                    let ap = pg_leaf::operator_info(a[1])?;
                    let imm = a[1] < fno && ap.volatility == u64::from(b'i');
                    let ap = pg_leaf::join_support(a[1], a[2])?;
                    let hm = ap.flags;
                    out[0] = u64::from(imm) | ((hm & 1) << 1) | (((hm >> 1) & 1) << 2);
                }
            }
            2 => {
                if a[3] == 1 {
                    host_op!(ap, cte_predicate, u = [166, a[1]])?;
                    out[0] = if (ap.u[0] & 1) != 0 { 4 } else { 0 };
                } else if a[2] == 0 && a[3] == 0 {
                    let hs = pg_leaf::has_subclass(a[1])?;
                    ap = SiftApArgs::default();
                    host_op!(ap, cte_predicate, u = [166, a[1]])?;
                    out[0] = u64::from(hs != 0) | if (ap.u[0] & 2) != 0 { 2 } else { 0 };
                }
                if a[3] == 2 {
                    let ap = pg_leaf::relation_am(a[1])?;
                    out[1] = ap;
                }
                if a[2] != 0 {
                    let ap = pg_leaf::attribute_type(a[1], a[2] as i64)?;
                    out[2] = ap;
                }
            }
            3 => {
                host_op!(ap, cte_host, u = [19], p = [u2p(a[1])])?;
                out[0] = ap.u[0];
                out[1] = ap.i[0] as u64;
            }
            4 => {
                let ap = pg_leaf::interval_bounds(u2p(a[1]))?;
                out[0] = ap.ok;
                out[1] = ap.lo as u64;
                out[2] = ap.hi as u64;
            }
            5 => {
                let settings = crate::plan::host::snapshot::planner_settings();
                out[0] = settings.tuple_cost.to_bits();
                out[1] = settings.seq_cost.to_bits();
                out[2] = (settings.work_mem as f64).to_bits();
                out[3] = ((settings.block_size & 0xFFFF_FFFF) as f64).to_bits();
            }
            6 => {
                let rel = u2p(a[1]);
                if a[2] == 0 {
                    out[0] = inspect::relation_info(rel).natts;
                } else {
                    let attr = inspect::relation_attr(rel, a[2] as i64);
                    out[..4].copy_from_slice(&[
                        (attr.flags >> 2) & 1,
                        attr.ty,
                        attr.typmod,
                        attr.collation,
                    ]);
                }
            }
            7 => {
                let vars = pg_leaf::ast_varattnos(u2p(a[1]), 1)?;
                out[0] = vars as usize as u64;
                out[1] = crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT as u64;
            }
            8 => {
                out[0] = pg_leaf::ast_map_attnos(u2p(a[1]), u2p(a[2]), 0, 1, 0)? as usize as u64;
            }
            _ => {}
        },
        13 => {
            if a[0] == 11 {
                pg_leaf::attribute_statistics(u2p(a[1]), u2p(a[2]), a[3] as i64)?;
            } else {
                ap.u[0] = a[0];
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap.p[2] = u2p(a[3]);
                ap.p[3] = u2p(a[4]);
                ap.u[1] = a[2];
                ap.i[0] = a[3] as i64;
                if a[0] == 6 {
                    ap.p[1] = u2p(a[3]);
                    ap.p[2] = u2p(a[4]);
                    ap.p[3] = u2p(a[5]);
                } else if a[0] == 9 {
                    ap.u[1] = a[1];
                    ap.p[1] = u2p(a[2]);
                }
                operations::cte_host(&mut ap)?;
                match a[0] {
                    0 | 2 | 3 | 9 => out[0] = ap.p[0] as usize as u64,
                    4 => {
                        out[0] = ap.p[0] as usize as u64;
                        out[1] = ap.p[1] as usize as u64;
                    }
                    5 => out[0] = ap.u[0],
                    6 => {
                        if a[2] == 2 {
                            out[0] = ap.u[0];
                            out[1] = ap.p[0] as usize as u64;
                        } else if a[2] == 3 {
                            out[0] = ap.p[0] as usize as u64;
                            out[1] = ap.u[0];
                            out[2] = ap.p[1] as usize as u64;
                        }
                    }
                    _ => {}
                }
            }
        }
        14 => {
            if a[0] == 4 {
                host_op!(
                    ap,
                    cte_columns,
                    u = [a[4], a[5], a[6]],
                    p = [u2p(a[1]), u2p(a[2]), u2p(a[3]), u2p(a[5])]
                )?;
                out[0..3].copy_from_slice(&ap.u[0..3]);
            } else {
                ap.u[0] = a[0] + 10;
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap.p[2] = u2p(a[3]);
                ap.p[3] = u2p(a[4]);
                ap.p[4] = u2p(a[5]);
                if a[0] == 3 {
                    ap.i[0] = a[3] as i64;
                } else if a[0] == 5 {
                    ap.u[1] = a[4];
                    ap.u[2] = a[5];
                } else if a[0] == 7 {
                    ap.u[1] = a[2];
                    ap.p[1] = u2p(a[3]);
                } else if a[0] == 8 {
                    ap.u[1] = a[2];
                    ap.p[1] = u2p(a[3]);
                    ap.p[2] = u2p(a[4]);
                    ap.p[3] = u2p(a[5]);
                    ap.p[4] = u2p(a[6]);
                    ap.i[0] = a[5] as i64;
                    ap.i[1] = a[6] as i64;
                    ap.u[2] = a[3];
                }
                operations::cte_host(&mut ap)?;
                match a[0] {
                    5 => {
                        out[0] = ap.u[0];
                        out[1] = ap.u[1];
                    }
                    6 | 7 => out[0] = ap.p[0] as usize as u64,
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(out)
}
