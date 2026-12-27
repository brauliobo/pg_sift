#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::read;
use crate::plan::host::inlines::host_op;
use crate::plan::host::inspect;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn cat_ap_part(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64; 9],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        let mut ap = SiftApArgs::default();
        let code = op * 8 + c as u32;
        let g = |i: usize| in_u64[i];
        match code {
            25 => match b {
                0 => {
                    let ap = pg_leaf::attribute_layout(a, g(0) as i64)?;
                    out = [ap.ty, ap.typmod as u64, ap.collation, 0];
                }
                1 => {
                    let ap = pg_leaf::type_layout(a as u32)?;
                    out = [ap.len as u64, ap.byval, ap.align, 0];
                }
                2 => {
                    let ap = pg_leaf::attribute_type(a, g(0) as i64)?;
                    out[0] = ap;
                }
                3 => {
                    let ap = pg_leaf::attribute_name(a, g(0) as i64, 0)?;
                    out[0] = p2u(ap);
                }
                4 => {
                    let ap = pg_leaf::relation_name(a)?;
                    out[0] = p2u(ap);
                }
                5..=7 | 11 => {
                    ap.u[0] = 6;
                    ap.i[0] = 5;
                    ap.u[2] = match b {
                        5 => 24,
                        6 => 27,
                        7 => 25,
                        _ => 26,
                    };
                    host_op!(ap, scope_catalog, u[1] = [a], p = [u2p(a)])?;
                    out[0] = ap.u[0];
                }
                8 => out[0] = pg_leaf::function_info(a)?.namespace,
                9 => out[0] = pg_leaf::index_relation(a, 0)?,
                10 => out[0] = pg_leaf::has_subclass(a)?,
                13 => {
                    host_op!(ap, scope_catalog, u = [1, a, g(0)], i = [8])?;
                    out = [ap.u[0], ap.u[1], p2u(ap.p[0]), p2u(ap.p[1])];
                }
                _ => {
                    let relation_info = inspect::relation_info(u2p(a));
                    out[0] = relation_info.oid;
                }
            },
            26 => match b {
                0 => out[0] = pg_leaf::relation_indexes(u2p(a))? as u64,
                1 => out[0] = pg_leaf::index_predicate(u2p(a))? as u64,
                2 => out = cat_ops::rel_misc(2, a, 0, 0)?,
                3 => out = cat_ops::rel_misc(3, a, 0, 0)?,
                4 => {
                    host_op!(ap, scope_catalog, u = [1], i = [1], p = [u2p(a)])?;
                    out = [ap.u[0], ap.u[1], ap.u[2], p2u(ap.p[0])];
                }
                5 => {
                    let relation_attr = inspect::relation_attr(u2p(a), g(0) as i64);
                    let tid = relation_attr.ty;
                    let ta = pg_leaf::type_layout(tid as u32)?;
                    let mut ra = SiftApArgs::default();
                    host_op!(ra, scope_catalog, u = [1], i = [1], p = [u2p(a)])?;
                    out = [
                        tid,
                        ta.len as u64,
                        u64::from(ta.byval != 0) | ((ta.align & 0xFF) << 8),
                        ra.u[3],
                    ];
                }
                _ => {
                    host_op!(ap, scope_catalog, u = [1], i = [0], p = [u2p(a)])?;
                    out[0] = p2u(ap.p[0]);
                }
            },
            27 => match b {
                0 => {
                    let ap = pg_leaf::lookup_index(a, 0)?;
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
                }
                1 => {
                    host_op!(ap, scope_catalog, u = [1, a], i = [5])?;
                    out[0] = ap.u[0];
                }
                2 => {
                    let ap = pg_leaf::lookup_class(a)?;
                    if ap.found != 0 {
                        let am = ap.am;
                        let ap = pg_leaf::relation_kind(a)?;
                        out[0] = if ap == u64::from(b'i') { am } else { 0 };
                    }
                }
                3 => {
                    if g(1) != 0 {
                        host_op!(ap, scope_catalog, u = [1], i = [1], p = [u2p(g(1))])?;
                        out[2] = ap.d[0].to_bits();
                    }
                    let ap = pg_leaf::lookup_column_stats(a, i64::from(g(0) as i16), 0)?;
                    if ap.found != 0 {
                        out[0] = 1;
                        out[1] = ap.distinct_count.to_bits();
                    }
                }
                _ => out = cat_ops::rel_misc(4, a, 0, 0)?,
            },
            28 => {
                ap.u[0] = 2;
                ap.p[0] = u2p(a);
                ap.u[2] = b;
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                operations::scope_catalog(&mut ap)?;
                if a == 0 && b != 101 {
                    out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
                } else if b == 102 {
                    out[0] = ap.u[0];
                } else {
                    out[0] = p2u(ap.p[0]);
                }
            }
            32 => match b {
                0 => {
                    let ap = pg_leaf::text_cstring(a)?;
                    out[0] = p2u(ap);
                }
                1 => {
                    let ap = pg_leaf::text_datum(u2p(a))?;
                    out[0] = ap;
                }
                2 => {
                    let ap = pg_leaf::text_with_len(u2p(a), g(0) as i64)?;
                    out[0] = p2u(ap);
                }
                4 => {
                    let ap = pg_leaf::widen(a)?;
                    out[0] = ap.to_bits();
                }
                5 => {
                    let ap = pg_leaf::image_equal(g(0), g(1), i64::from(g(2) != 0), g(3) as i64)?;
                    out[0] = ap;
                }
                _ => {
                    ap.u[0] = 3;
                    ap.i[0] = match b {
                        3 => 5,
                        6 => 6,
                        7 => 7,
                        _ => 8,
                    };
                    host_op!(
                        ap,
                        scope_catalog,
                        u[1] = [a],
                        p[2] = [in_u64.as_ptr().cast_mut().cast()]
                    )?;
                    out[0] = ap.u[0];
                }
            },
            33 => match b {
                0 => {
                    let mut ca = SiftApArgs::default();
                    ca.u[0] = 12;
                    let mut fake_c = [0u64; 8];
                    pg_leaf::copy_interval(a, fake_c.as_mut_ptr().cast())?;
                    let time = fake_c[0] as i64;
                    let day = (fake_c[1] & 0xFFFF_FFFF) as i32;
                    let month = (fake_c[1] >> 32) as i32;
                    let not_fin = (time == i64::MIN && day == i32::MIN && month == i32::MIN)
                        || (time == i64::MAX && day == i32::MAX && month == i32::MAX);
                    out[0] = u64::from(!not_fin);
                    out[1] = u64::from(month as u32) | (u64::from(day as u32) << 32);
                    out[2] = time as u64;
                    let _ = ca;
                }
                1 => {
                    host_op!(
                        ap,
                        scope_catalog,
                        u = [3, a],
                        i = [4],
                        p[2] = [in_u64.as_ptr().cast_mut().cast()]
                    )?;
                    out[0] = ap.u[0];
                    out[1] = ap.u[1];
                }
                _ => {
                    host_op!(ap, scope_catalog, u = [3], i = [3], p = [u2p(a)])?;
                    out[0] = ap.u[0];
                    out[1] = ap.u[1];
                }
            },
            34 => {
                // sift_int_key array loop in Rust!
                let ap = pg_leaf::array_info(b)?;
                let arr = ap.array;
                let ety = ap.element;
                let nitems = ap.count as usize;
                let da = crate::plan::host::inlines::array_elements(arr, ety)?;
                let elems = da.values.cast::<u64>();
                let nulls = da.nulls.cast::<bool>();
                let ne = da.count as usize;
                let mut ks = u2p(g(0)).cast::<i64>();
                let mut cap = g(1) as usize;
                let mut n = 0usize;
                for (idx, &is_null) in sift_pg_base::guard::opt_slice(nulls, ne).iter().enumerate()
                {
                    if !is_null {
                        if n == cap {
                            cap = nitems.max(n + 1);
                            let new_ks = pg_leaf::alloc((cap * 8) as u64)?.cast::<i64>();
                            ptr::copy_nonoverlapping(u2p(g(0)).cast::<i64>(), new_ks, n);
                            ks = new_ks;
                        }
                        let d = *elems.add(idx);
                        let mut ka = SiftApArgs::default();
                        let k_in = [d];
                        host_op!(
                            ka,
                            scope_catalog,
                            u = [3, a],
                            i = [5],
                            p[2] = [k_in.as_ptr().cast_mut().cast()]
                        )?;
                        *ks.add(n) = ka.u[0] as i64;
                        n += 1;
                    }
                }
                if !elems.is_null() {
                    pg_leaf::free(elems.cast())?;
                }
                if !nulls.is_null() {
                    pg_leaf::free(nulls.cast())?;
                }
                if p2u(arr) != b {
                    pg_leaf::free(arr)?;
                }
                out[0] = n as u64;
                out[1] = p2u(ks);
            }
            35 => match b {
                0 => {
                    let ap = pg_leaf::array_info(a)?;
                    out[0] = u64::from(ap.dimensions == 0 || ap.count == 0);
                }
                1 | 2 => {
                    let ap = pg_leaf::array_info(a)?;
                    let arr = ap.array;
                    let ndim = ap.dimensions;
                    if b == 1 && ndim != 1 {
                        out = [u64::from(ndim <= 1), 0, 0, 0];
                    } else {
                        let da = pg_leaf::array_values(
                            arr,
                            if b == 1 { 25 } else { g(0) },
                            if b == 1 { -1 } else { g(1) as i64 },
                            if b == 1 { 0 } else { i64::from(g(2) != 0) },
                            if b == 1 { i64::from(b'i') } else { g(3) as i64 },
                        )?;
                        out = [
                            if b == 1 { 1 } else { da.count as u64 },
                            da.count as u64,
                            p2u(da.values),
                            p2u(da.nulls),
                        ];
                    }
                }
                3 => {
                    let ap = pg_leaf::construct_array(
                        u2p(a),
                        core::ptr::null_mut(),
                        g(0),
                        u64::from(g(2) != 0) | ((g(3) & 0xFF) << 8),
                        g(4) as i64,
                        g(1) as i64,
                    )?;
                    out[0] = p2u(ap);
                }
                4 => {
                    ap.u[0] = 3;
                    ap.i[0] = 1;
                    ap.p[0] = u2p(a);
                    ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                    operations::scope_catalog(&mut ap)?;
                    out[0] = ap.u[0];
                }
                _ => {
                    let ap = pg_leaf::type_cache(a, 0x800)?;
                    let rngelem = ap.element;
                    if rngelem.is_null() {
                        out[0] = 0;
                    } else {
                        // TypeCacheEntry->type_id is first u32 field
                        let ety = *rngelem.cast::<u32>();
                        out[0] = u64::from(ety);
                        if g(1) != 0 {
                            let ra = pg_leaf::range_bounds(a, g(0))?;
                            out[1] = ra.flags;
                            out[2] = ra.lo;
                            out[3] = ra.hi;
                        }
                    }
                }
            },
            36 => out[0] = match_lax_jsonpath_filter(a, b, &mut out)?,
            40 => match b {
                0 | 1 => {
                    ap.u[0] = 6;
                    ap.i[0] = 0;
                    ap.p[0] = u2p(a);
                    ap.u[2] = b;
                    operations::scope_catalog(&mut ap)?;
                    out[0] = ap.u[0];
                    out[1] = ap.u[1];
                }
                2 => {
                    host_op!(
                        ap,
                        unnest_plan,
                        u = [11],
                        i = [0, i64::from(g(0) != 0)],
                        p = [u2p(a)]
                    )?;
                    out[0] = p2u(ap.p[0]);
                    out[1] = p2u(ap.p[1]);
                }
                3 => {
                    ap.u[0] = 6;
                    ap.i[0] = 5;
                    ap.u[2] = 22;
                    ap.p[0] = u2p(a);
                    ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                    operations::scope_catalog(&mut ap)?;
                    out[0] = ap.u[0];
                }
                _ => {
                    host_op!(ap, cte_columns, u = [8], p[2] = [u2p(a)])?;
                    out[0] = ap.u[0];
                    out[1] = ap.u[1];
                }
            },
            41 => {
                if g(7) == 1 {
                    out = cat_ops::schema_col(a, b, g(0) as i64)?;
                } else {
                    ap.u[0] = 4;
                    ap.p[0] = u2p(a);
                    ap.p[1] = u2p(b);
                    ap.u[2] = b;
                    ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                    operations::scope_catalog(&mut ap)?;
                    out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
                }
            }
            42 => {
                if b == 5 {
                    host_op!(
                        ap,
                        scope_catalog,
                        u = [6, a, b],
                        i = [1],
                        p = [u2p(a)],
                        p[2] = [in_u64.as_ptr().cast_mut().cast()]
                    )?;
                    out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
                } else {
                    out = cat_ops::card_view_op(a, b, in_u64)?;
                }
            }
            43 => {
                if b == 15 {
                    let ap = pg_leaf::estimate_groups(u2p(a), u2p(g(0)), f64::from_bits(g(1)))?;
                    out[0] = ap.to_bits();
                } else {
                    ap.u[0] = 6;
                    ap.i[0] = 4;
                    ap.p[0] = u2p(a);
                    ap.u[2] = b;
                    ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                    operations::scope_catalog(&mut ap)?;
                    out[0] = ap.u[0];
                }
            }
            44 => {
                if b == 5 {
                    host_op!(
                        ap,
                        scope_catalog,
                        u = [6, a],
                        i = [3],
                        p[2] = [in_u64.as_ptr().cast_mut().cast()]
                    )?;
                } else {
                    host_op!(
                        ap,
                        scope_catalog,
                        u = [6, a, b],
                        i = [5],
                        p = [u2p(a)],
                        p[2] = [in_u64.as_ptr().cast_mut().cast()]
                    )?;
                    out[0] = ap.u[0];
                }
            }
            45 => {
                if b == 0 {
                    ap.u[0] = 5;
                    ap.p[0] = u2p(a);
                    ap.u[2] = 0;
                    ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                    operations::scope_catalog(&mut ap)?;
                    out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
                } else {
                    out = cat_ops::plan_cost_op(a, b, in_u64)?;
                }
            }
            46 => match b {
                0 => fd_set(u2p(a), FD_AGGPLAN_SPEC_ROUTE, g(0)),
                1 => fd_set(u2p(a), FD_AGGPLAN_ROUTE_WHY, g(0)),
                2 => fd_set_batch(
                    u2p(a),
                    [
                        (FD_AGGPLAN_SPEC_KEY_SHARE, g(0)),
                        (FD_AGGPLAN_SPEC_KEY_RUNS, g(1)),
                    ],
                ),
                3..=6 => out = cat_ops::xdim_op(a, b, in_u64)?,
                _ => match g(0) {
                    0 => {
                        let q = u2p(read::planner_parse(a));
                        fd_set(q, FD_QUERY_TARGETLIST, g(1));
                    }
                    1 => fd_set(u2p(g(1)), FD_RELOPTINFO_RELTARGET, g(2)),
                    2 => fd_set(
                        u2p(a),
                        FD_PLANNERINFO_UPPER_TARGETS_UPPERREL_GROUP_AGG,
                        g(1),
                    ),
                    3 => fd_set(u2p(g(1)), FD_GROUPPATHEXTRADATA_HAVINGQUAL, g(2)),
                    5 => fd_set(u2p(g(1)), FD_PATHTARGET_EXPRS, g(2)),
                    _ => {
                        let jt = u2p(fd_get(u2p(a), FD_QUERY_JOINTREE));
                        fd_set(jt, FD_FROMEXPR_QUALS, g(1));
                    }
                },
            },
            _ => {}
        }
        Ok(out)
    }
}
