#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{host_op, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match op {
        1002 => {
            a.u[0] = match a.u[0] {
                0 => pg_leaf::operator_info(a.u[1])?.function,
                1 => pg_leaf::operator_info(a.u[1])?.restriction,
                2 => pg_leaf::operator_strategy(a.u[1], a.u[2])?,
                6 => {
                    let ap = pg_leaf::attribute_number(a.u[1], a.p[0])?;
                    ap
                }
                7 => pg_leaf::relation_am(a.u[1])?,
                8 => pg_leaf::relation_kind(a.u[1])?,
                10 => pg_leaf::function_info(a.u[1])?.namespace,
                14 => pg_leaf::operator_info(a.u[1])?.commutator,
                17 => pg_leaf::index_am(a.p[0], a.u[1])?,
                18 => {
                    let ap = pg_leaf::type_cache(a.u[1], 0x800)?;
                    ap.element_type
                } // TYPECACHE_RANGE_INFO
                _ => 0,
            };
        }
        1003 => match a.u[0] {
            0 => {
                let ap = pg_leaf::lookup_class(a.u[1])?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.found, ap.am, ap.tablespace])
                    .with_d(&[ap.pages, ap.tuples]);
            }
            1 | 3 => {
                let ap = pg_leaf::lookup_index(a.u[1], a.i[0])?;
                let fl = ap.flags;
                a.u[0] = if ap.found == 0 {
                    0
                } else if a.u[0] == 1 {
                    u64::from(
                        (fl & 1) != 0
                            && (fl & 2) != 0
                            && ap.keys > 0
                            && a.i[0] == ap.keys
                            && (fl & 16) != 0,
                    )
                } else {
                    u64::from(
                        (fl & 1) != 0
                            && (fl & 4) != 0
                            && ap.keys == 1
                            && ap.first == a.i[0]
                            && (fl & 16) != 0
                            && (fl & 32) != 0,
                    )
                };
            }
            2 => {
                let ap = pg_leaf::lookup_not_null(a.u[1], a.i[0])?;
                a.u[0] = ap;
            }
            4 | 5 => {
                let (tbl, ca) = if a.u[0] == 5 {
                    let ix = a.p[0];
                    read_fields!(
                        ix,
                        nc = FD_INDEXOPTINFO_NCOLUMNS,
                        itl = FD_INDEXOPTINFO_INDEXTLIST,
                        ik = FD_INDEXOPTINFO_INDEXKEYS,
                        ioid = FD_INDEXOPTINFO_INDEXOID
                    );
                    let ra = pg_leaf::index_relation(ioid, 0)?;
                    let tbl = ra;
                    let ca = if a.i[0] >= 0 && a.i[0] < nc as i64 {
                        let te = u2p(list_ptr(u2p(itl), a.i[0]));
                        let et = pg_leaf::expression_info(u2p(read::tle_expr(te as u64)))?;
                        let ti = pg_leaf::type_is_array(et.ty as u32)?;
                        if ti != 0 {
                            crate::plan::host::client::arr_rw(u2p(ik), 4, a.i[0] as u64, false, 1)
                                as i64
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    (tbl, ca)
                } else if a.u[2] != 0 {
                    (a.u[1], a.i[0])
                } else {
                    let ix = pg_leaf::lookup_index(a.u[1], a.i[0])?;
                    if ix.found != 0 {
                        (ix.relation, ix.key)
                    } else {
                        (0, 0)
                    }
                };
                if tbl != 0 && ca > 0 {
                    let ap = pg_leaf::lookup_column_stats(tbl, ca, 0)?;
                    *a = SiftPbLeafArgs::default()
                        .with_u(&[ap.found])
                        .with_d(&[ap.distinct_count, ap.width]);
                } else {
                    *a = SiftPbLeafArgs::default();
                }
            }
            7 => {
                let ap = pg_leaf::lookup_aggregate(a.u[1], a.p[0])?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.internal])
                    .with_d(&[ap.cost]);
            }
            _ => {
                let ap = pg_leaf::lookup_column_stats(a.u[1], a.i[0], a.u[2])?;
                a.u[0] = u64::from(ap.found != 0 && ap.nan != 0);
            }
        },
        1004 => match a.u[0] {
            0 => {
                let ap = pg_leaf::page_costs(a.u[1])?;
                *a = SiftPbLeafArgs::default().with_d(&[ap.random, ap.sequential]);
            }
            1 => {
                let ap = pg_leaf::clauselist_selectivity(
                    a.p[0],
                    a.p[1],
                    a.i[0],
                    0,
                    core::ptr::null_mut(),
                )?;
                *a = SiftPbLeafArgs::default().with_d(&[ap]);
            }
            2 => {
                let ap = pg_leaf::pages_fetched(a.d[0], a.d[1], a.d[2], a.p[0])?;
                *a = SiftPbLeafArgs::default().with_d(&[ap]);
            }
            3..=5 => {
                *a = match a.u[0] {
                    3 => {
                        let cost = pg_leaf::qual_cost(a.p[0], a.p[1], 0)?;
                        SiftPbLeafArgs::default().with_d(&[cost.startup, cost.per_tuple])
                    }
                    4 => SiftPbLeafArgs::default().with_d(&[pg_leaf::clause_selectivity(
                        a.p[0],
                        a.p[1],
                        a.i[0],
                        0,
                        core::ptr::null_mut(),
                    )?]),
                    _ => SiftPbLeafArgs::default()
                        .with_d(&[pg_leaf::estimate_groups(a.p[0], a.p[1], a.d[0])?]),
                };
            }
            _ => *a = SiftPbLeafArgs::default(),
        },
        1005 => match a.u[0] {
            0 => {
                let ap = pg_leaf::mcv_hit(a.p[0], a.p[1], a.u[1] as i64)?;
                a.u[0] = ap;
            }
            1 => {
                let ap = pg_leaf::restriction_stats(a.p[0], a.p[1], 0)?;
                *a = SiftPbLeafArgs::default().with_u(&[ap.found, ap.has_stats]);
            }
            2 | 3 => {
                let node = if a.u[0] == 2 {
                    pg_leaf::make_var(a.u[1], a.i[0], 0, 0, 0, 0)?
                } else {
                    a.p[1]
                };
                let ap = pg_leaf::variable_stats(a.p[0], node, 0, 0.0)?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.default_estimate])
                    .with_d(&[ap.distinct_count]);
            }
            4 => {
                let ap = pg_leaf::variable_range(a.p[0], a.p[1], a.u[1])?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.found, ap.default_estimate])
                    .with_i(&[ap.lo, ap.hi])
                    .with_d(&[ap.distinct_count]);
            }
            5 => {
                let ap = pg_leaf::variable_stats(a.p[0], a.p[1], 2, 0.0)?;
                a.d[0] = ap.value;
            }
            6 => {
                let v = pg_leaf::make_var(fd_get(a.p[1], FD_RELOPTINFO_RELID), a.i[0], 0, 0, 0, 0)?;
                let ap = pg_leaf::variable_stats(a.p[0], v, 3, 0.0)?;
                if ap.found == 0 {
                    a.u[0] = 0;
                } else {
                    *a = SiftPbLeafArgs {
                        p: [
                            ap.numbers,
                            ap.slot,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [1, 0, 0, 0, 0, 0, 0, 0],
                        i: [ap.count, 0, 0, 0],
                        d: [ap.distinct_count, ap.value, 0.0, 0.0, 0.0, 0.0],
                    };
                }
            }
            _ => {
                if !a.p[0].is_null() {
                    pg_leaf::free_stats_slot(a.p[0])?;
                }
            }
        },
        1006 => {
            if a.u[0] == 0 || a.u[0] == 2 {
                let ap = pg_leaf::table_open(a.u[1], 1)?;
                let rel = ap;
                let (ok, il, am) = if a.u[0] == 0 {
                    let mut ra = SiftApArgs::default();
                    host_op!(ra, scope_catalog, u = [1], p = [rel], i = [1])?;
                    let il_a = pg_leaf::relation_indexes(rel)?;
                    (true, il_a, ra.u[0])
                } else {
                    let relation_info = inspect::relation_info(rel);
                    let natts = relation_info.natts as i64;
                    let mut ok = false;
                    if a.i[0] > 0 && a.i[0] <= natts {
                        let relation_attr = inspect::relation_attr(rel, a.i[0]);
                        if (relation_attr.flags & 2) != 0 {
                            let nv = pg_leaf::lookup_not_null(a.u[1], a.i[0])?;
                            ok = nv != 0;
                        }
                    }
                    let il = if ok {
                        let il_a = pg_leaf::relation_indexes(rel)?;
                        il_a
                    } else {
                        ptr::null_mut()
                    };
                    (ok, il, u64::from(ok))
                };
                let _ = ok;
                *a = SiftPbLeafArgs::default().with_p(&[rel, il]).with_u(&[am]);
            } else {
                if a.u[0] == 3 {
                    let _ = pg_leaf::free_list(a.p[1])?;
                }
                pg_leaf::table_close(a.p[0], 1)?;
            }
        }
        1007 => match a.u[0] {
            0 => {
                let ap = pg_leaf::packed_bytes(fd_get(a.p[0], FD_CONST_CONSTVALUE))?;
                let ln = ap.len as u32;
                let dst = pg_leaf::alloc(u64::from(ln.max(1)))?;
                if ln > 0 {
                    unsafe {
                        ptr::copy_nonoverlapping(
                            ap.data.cast::<u8>(),
                            dst.cast::<u8>(),
                            ln as usize,
                        )
                    };
                }
                a.p[0] = dst;
                a.u[0] = u64::from(ln);
            }
            1 | 4 => {
                let ap = pg_leaf::finite_double(u2p(fd_get(a.p[0], FD_CONST_CONSTVALUE)))?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.finite])
                    .with_d(&[ap.value]);
            }
            3 => {
                let ap = pg_leaf::array_info(fd_get(a.p[0], FD_CONST_CONSTVALUE))?;
                a.u[0] = ap.count.max(0) as u64;
            }
            5 => {
                let ap = pg_leaf::text_cstring(fd_get(a.p[0], FD_CONST_CONSTVALUE))?;
                a.p[0] = ap;
            }
            6 => {
                let [cnl, cty] = fd_batch(a.p[0], [FD_CONST_CONSTISNULL, FD_CONST_CONSTTYPE]);
                read_fields!(
                    a.p[1],
                    onl = FD_CONST_CONSTISNULL,
                    oty = FD_CONST_CONSTTYPE,
                    ov = FD_CONST_CONSTVALUE
                );
                if cnl == 0 && onl == 0 && cty == 1186 && (oty == 1114 || oty == 1184) {
                    let interval = inspect::interval(a.p[0]);
                    *a = SiftPbLeafArgs::default().with_u(&[1]).with_i(&[
                        interval.month as i64,
                        interval.day as i64,
                        interval.time as i64,
                        ov as i64,
                    ]);
                } else {
                    *a = SiftPbLeafArgs::default();
                }
            }
            _ => {
                let is7 = a.u[0] == 7;
                let ac = if is7 { a.p[1] } else { a.p[0] };
                if read::const_isnull(ac as u64) != 0 {
                    a.u[0] = 0;
                    return Ok(());
                }
                let ap = pg_leaf::array_info(read::const_value(ac as u64))?;
                let (ar, et) = (ap.array, ap.element);
                if is7 {
                    let lt = pg_leaf::expression_info(a.p[0])?;
                    if et != lt.ty && !crate::plan::host::inlines::sift_int_pair(lt.ty, et) {
                        a.u[0] = 0;
                        return Ok(());
                    }
                }
                if !matches!(et, 21 | 23 | 20 | 1082 | 1114 | 1184) {
                    a.u[0] = 0;
                    return Ok(());
                }
                let da = crate::plan::host::inlines::array_elements(ar, et)?;
                let n = da.count as usize;
                let mut on = if is7 { a.u[1] as usize } else { 0 };
                let buf = if is7 {
                    ptr::null_mut()
                } else {
                    pg_leaf::alloc((n.max(1) * 8) as u64)?
                };
                for i in 0..n {
                    // SAFETY: `da.values`/`da.nulls` are `Datum[n]`/`bool[n]` from `deconstruct_array`.
                    if unsafe { *da.nulls.cast::<bool>().add(i) } {
                        continue;
                    }
                    let raw = unsafe { *da.values.cast::<u64>().add(i) };
                    let v: i64 = if et == 21 {
                        raw as i16 as i64
                    } else if et == 23 || et == 1082 {
                        raw as i32 as i64
                    } else {
                        raw as i64
                    };
                    if is7 {
                        if on >= 64 {
                            a.u[0] = 0;
                            return Ok(());
                        }
                        unsafe {
                            *a.p[2].cast::<i64>().add(on) = v;
                            *a.p[3].cast::<i64>().add(on) = v + 1;
                        }
                    } else {
                        unsafe { *buf.cast::<u64>().add(on) = v as u64 };
                    }
                    on += 1;
                }
                *a = SiftPbLeafArgs::default()
                    .with_p(&[buf])
                    .with_u(&[1, on as u64]);
            }
        },
        1008 => {
            if a.u[0] == 4 {
                let qts = u2p(invoke::call!(
                    pg_analyze_and_rewrite_fixedparams,
                    ptr_ptr_ptr_ptr_int_ptr,
                    p2u(a.p[0]),
                    p2u(a.p[1]),
                    0,
                    0,
                    0
                )?);
                a.p[0] = u2p(invoke::call!(
                    pg_plan_queries,
                    hybrid_plan,
                    p2u(qts),
                    p2u(a.p[1]),
                    2048,
                    0
                )?);
            } else {
                ap.p = a.p;
                ap.i = a.i;
                let r = op_d(0, a.u[0], ap)?;
                a.p = r.p;
                a.i = r.i;
            }
        }
        _ => return super::path_properties::dispatch_part(op, a),
    }
    Ok(())
}
