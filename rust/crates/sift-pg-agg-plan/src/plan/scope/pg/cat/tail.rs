#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::read;

pub fn cat_ap_part(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64; 9],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    let code = op * 8 + c as u32;
    let g = |i: usize| in_u64[i];
    match code {
        25 => match b {
            0 => {
                ap.u[0] = 0;
                ap.u[1] = a;
                ap.i[0] = g(0) as i64;
                ap_op(103, &mut ap)?;
                out = [ap.u[0], ap.i[0] as u64, ap.u[1], 0];
            }
            1 => {
                ap.u[0] = 0;
                ap.u[1] = a;
                ap_op(101, &mut ap)?;
                out = [ap.i[0] as u64, ap.u[0], ap.u[1], 0];
            }
            2 => {
                ap.u[0] = 4;
                ap.u[1] = a;
                ap.i[0] = g(0) as i64;
                ap_op(103, &mut ap)?;
                out[0] = ap.u[0];
            }
            3 => {
                ap.u[0] = 13;
                ap.u[1] = a;
                ap.i[0] = g(0) as i64;
                ap_op(103, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            4 => {
                ap.u[0] = 14;
                ap.u[1] = a;
                ap_op(103, &mut ap)?;
                out[0] = p2u(ap.p[0]);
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
                ap.u[1] = a;
                ap.p[0] = u2p(a);
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
            }
            8 => {
                ap.u[0] = 5;
                ap.u[1] = a;
                ap_op(102, &mut ap)?;
                out[0] = ap.u[0];
            }
            9 => {
                ap.u[0] = 8;
                ap.u[1] = a;
                ap_op(103, &mut ap)?;
                out[0] = ap.u[0];
            }
            10 => {
                ap.u[0] = 7;
                ap.u[1] = a;
                ap_op(103, &mut ap)?;
                out[0] = ap.u[0];
            }
            13 => {
                ap.u[0] = 1;
                ap.i[0] = 8;
                ap.u[1] = a;
                ap.u[2] = g(0);
                ap_op(304, &mut ap)?;
                out = [ap.u[0], ap.u[1], p2u(ap.p[0]), p2u(ap.p[1])];
            }
            _ => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a);
                ap_q(11, &mut ap);
                out[0] = ap.u[4];
            }
        },
        26 => match b {
            0 => {
                ap.u[0] = 16;
                ap.p[0] = u2p(a);
                ap_op(103, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                ap.u[0] = 17;
                ap.p[0] = u2p(a);
                ap_op(103, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            2 => out = cat_ops::rel_misc(2, a, 0, 0)?,
            3 => out = cat_ops::rel_misc(3, a, 0, 0)?,
            4 => {
                ap.u[0] = 1;
                ap.i[0] = 1;
                ap.p[0] = u2p(a);
                ap_op(304, &mut ap)?;
                out = [ap.u[0], ap.u[1], ap.u[2], p2u(ap.p[0])];
            }
            5 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a);
                ap.i[0] = g(0) as i64;
                ap_q(11, &mut ap);
                let tid = ap.u[0];
                let mut ta = SiftApArgs::default();
                ta.u[0] = 0;
                ta.u[1] = tid;
                ap_op(101, &mut ta)?;
                let mut ra = SiftApArgs::default();
                ra.u[0] = 1;
                ra.i[0] = 1;
                ra.p[0] = u2p(a);
                ap_op(304, &mut ra)?;
                out = [
                    tid,
                    ta.i[0] as u64,
                    u64::from(ta.u[0] != 0) | ((ta.u[1] & 0xFF) << 8),
                    ra.u[3],
                ];
            }
            _ => {
                ap.u[0] = 1;
                ap.i[0] = 0;
                ap.p[0] = u2p(a);
                ap_op(304, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
        },
        27 => match b {
            0 => {
                ap.u[0] = 3;
                ap.u[1] = a;
                ap_op(104, &mut ap)?;
                if ap.u[0] != 0 {
                    let fl = ap.u[1];
                    out[1] = ap.i[2] as u64;
                    out[0] = u64::from(
                        (fl & 4) != 0
                            && (fl & 8) != 0
                            && (fl & 1) != 0
                            && (fl & 2) != 0
                            && ap.i[0] == 1
                            && (fl & 16) != 0,
                    );
                }
            }
            1 => {
                ap.u[0] = 1;
                ap.i[0] = 5;
                ap.u[1] = a;
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
            }
            2 => {
                ap.u[0] = 2;
                ap.u[1] = a;
                ap_op(104, &mut ap)?;
                if ap.u[0] != 0 {
                    let am = ap.u[1];
                    ap = SiftApArgs::default();
                    ap.u[0] = 5;
                    ap.u[1] = a;
                    ap_op(103, &mut ap)?;
                    out[0] = if ap.u[0] == u64::from(b'i') { am } else { 0 };
                }
            }
            3 => {
                if g(1) != 0 {
                    ap.u[0] = 1;
                    ap.i[0] = 1;
                    ap.p[0] = u2p(g(1));
                    ap_op(304, &mut ap)?;
                    out[2] = ap.d[0].to_bits();
                }
                ap = SiftApArgs::default();
                ap.u[0] = 5;
                ap.u[1] = a;
                ap.i[0] = i64::from(g(0) as i16);
                ap_op(104, &mut ap)?;
                if ap.u[0] != 0 {
                    out[0] = 1;
                    out[1] = ap.d[0].to_bits();
                }
            }
            _ => out = cat_ops::rel_misc(4, a, 0, 0)?,
        },
        28 => {
            ap.u[0] = 2;
            ap.p[0] = u2p(a);
            ap.u[2] = b;
            ap.p[2] = in_u64.as_ptr().cast_mut().cast();
            ap_op(304, &mut ap)?;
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
                ap.u[0] = 11;
                ap.u[1] = a;
                ap_op(106, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a);
                ap_op(106, &mut ap)?;
                out[0] = ap.u[0];
            }
            2 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a);
                ap.i[0] = g(0) as i64;
                ap_op(106, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            4 => {
                ap.u[0] = 9;
                ap.u[1] = a;
                ap_op(106, &mut ap)?;
                out[0] = ap.d[0].to_bits();
            }
            5 => {
                ap.u[0] = 4;
                ap.u[1] = g(0);
                ap.u[2] = g(1);
                ap.i[0] = i64::from(g(2) != 0);
                ap.i[1] = g(3) as i64;
                ap_op(106, &mut ap)?;
                out[0] = ap.u[0];
            }
            _ => {
                ap.u[0] = 3;
                ap.i[0] = match b {
                    3 => 5,
                    6 => 6,
                    7 => 7,
                    _ => 8,
                };
                ap.u[1] = a;
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
            }
        },
        33 => match b {
            0 => {
                let mut ca = SiftApArgs::default();
                ca.u[0] = 12;
                let mut fake_c = [0u64; 8];
                // Interval is passed as Datum directly: read via ap_q? Wait: op 106 sub 8 copies Interval!
                let mut ia = SiftApArgs::default();
                ia.u[0] = 8;
                ia.u[1] = a;
                ia.p[0] = fake_c.as_mut_ptr().cast();
                ap_op(106, &mut ia)?;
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
                ap.u[0] = 3;
                ap.i[0] = 4;
                ap.u[1] = a;
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.u[1];
            }
            _ => {
                ap.u[0] = 3;
                ap.i[0] = 3;
                ap.p[0] = u2p(a);
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.u[1];
            }
        },
        34 => {
            // sift_int_key array loop in Rust!
            ap.u[0] = 0;
            ap.u[1] = b;
            ap_op(107, &mut ap)?;
            let arr = ap.p[0];
            let ety = ap.u[0];
            let nitems = ap.i[1] as usize;
            let mut ta = SiftApArgs::default();
            ta.u[0] = 0;
            ta.u[1] = ety;
            ap_op(101, &mut ta)?;
            let mut da = SiftApArgs::default();
            da.u[0] = 1;
            da.p[0] = arr;
            da.u[1] = ety;
            da.i[0] = ta.i[0];
            da.i[1] = ta.u[0] as i64;
            da.i[2] = ta.u[1] as i64;
            ap_op(107, &mut da)?;
            let elems = da.p[0].cast::<u64>();
            let nulls = da.p[1].cast::<bool>();
            let ne = da.i[0] as usize;
            let mut ks = u2p(g(0)).cast::<i64>();
            let mut cap = g(1) as usize;
            let mut n = 0usize;
            for idx in 0..ne {
                // SAFETY: `elems` and `nulls` have `ne` valid entries from `deconstruct_array`.
                let is_null = unsafe { *nulls.add(idx) };
                if !is_null {
                    if n == cap {
                        cap = nitems.max(n + 1);
                        let new_ks = mem_op(
                            0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            (cap * 8) as u64,
                            0,
                            0,
                        )?
                        .cast::<i64>();
                        // SAFETY: copy `n` existing `i64` keys into newly palloc'd buffer.
                        unsafe { ptr::copy_nonoverlapping(u2p(g(0)).cast::<i64>(), new_ks, n) };
                        ks = new_ks;
                    }
                    // SAFETY: `idx < ne`.
                    let d = unsafe { *elems.add(idx) };
                    let mut ka = SiftApArgs::default();
                    let k_in = [d];
                    ka.u[0] = 3;
                    ka.i[0] = 5;
                    ka.u[1] = a;
                    ka.p[2] = k_in.as_ptr().cast_mut().cast();
                    ap_op(304, &mut ka)?;
                    // SAFETY: `n < cap`.
                    unsafe { *ks.add(n) = ka.u[0] as i64 };
                    n += 1;
                }
            }
            if !elems.is_null() {
                mem_op(3, elems.cast(), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
            if !nulls.is_null() {
                mem_op(3, nulls.cast(), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
            if p2u(arr) != b {
                mem_op(3, arr, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
            out[0] = n as u64;
            out[1] = p2u(ks.cast());
        }
        35 => match b {
            0 => {
                ap.u[0] = 0;
                ap.u[1] = a;
                ap_op(107, &mut ap)?;
                out[0] = u64::from(ap.i[0] == 0 || ap.i[1] == 0);
            }
            1 | 2 => {
                ap.u[0] = 0;
                ap.u[1] = a;
                ap_op(107, &mut ap)?;
                let arr = ap.p[0];
                let ndim = ap.i[0];
                if b == 1 && ndim != 1 {
                    out = [u64::from(ndim <= 1), 0, 0, 0];
                } else {
                    let mut da = SiftApArgs::default();
                    da.u[0] = 1;
                    da.p[0] = arr;
                    da.u[1] = if b == 1 { 25 } else { g(0) };
                    da.i[0] = if b == 1 { -1 } else { g(1) as i64 };
                    da.i[1] = if b == 1 { 0 } else { i64::from(g(2) != 0) };
                    da.i[2] = if b == 1 { i64::from(b'i') } else { g(3) as i64 };
                    ap_op(107, &mut da)?;
                    out = [
                        if b == 1 { 1 } else { da.i[0] as u64 },
                        da.i[0] as u64,
                        p2u(da.p[0]),
                        p2u(da.p[1]),
                    ];
                }
            }
            3 => {
                ap.u[0] = 2;
                ap.p[0] = u2p(a);
                ap.i[0] = g(4) as i64;
                ap.u[1] = g(0);
                ap.i[1] = g(1) as i64;
                ap.u[2] = u64::from(g(2) != 0) | ((g(3) & 0xFF) << 8);
                ap_op(107, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            4 => {
                ap.u[0] = 3;
                ap.i[0] = 1;
                ap.p[0] = u2p(a);
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
            }
            _ => {
                ap.u[0] = 1;
                ap.u[1] = a;
                ap.i[0] = 0x800; // TYPECACHE_RANGE_INFO
                ap_op(103, &mut ap)?;
                let rngelem = ap.p[1];
                if rngelem.is_null() {
                    out[0] = 0;
                } else {
                    // TypeCacheEntry->type_id is first u32 field
                    // SAFETY: `rngelem` is a valid PG `TypeCacheEntry *`.
                    let ety = unsafe { *rngelem.cast::<u32>() };
                    out[0] = u64::from(ety);
                    if g(1) != 0 {
                        let mut ra = SiftApArgs::default();
                        ra.u[0] = 2;
                        ra.u[1] = a;
                        ra.u[2] = g(0);
                        ap_op(108, &mut ra)?;
                        out[1] = ra.u[0];
                        out[2] = ra.u[1];
                        out[3] = ra.u[2];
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
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.u[1];
            }
            2 => {
                ap.u[0] = 11;
                ap.i[0] = 0;
                ap.p[0] = u2p(a);
                ap.i[1] = i64::from(g(0) != 0);
                ap_op(300, &mut ap)?;
                out[0] = p2u(ap.p[0]);
                out[1] = p2u(ap.p[1]);
            }
            3 => {
                ap.u[0] = 6;
                ap.i[0] = 5;
                ap.u[2] = 22;
                ap.p[0] = u2p(a);
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
            }
            _ => {
                ap.u[0] = 8;
                ap.p[2] = u2p(a);
                ap_op(302, &mut ap)?;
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
                ap_op(304, &mut ap)?;
                out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
            }
        }
        42 => {
            if b == 5 {
                ap.u[0] = 6;
                ap.i[0] = 1;
                ap.p[0] = u2p(a);
                ap.u[1] = a;
                ap.u[2] = b;
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
                out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
            } else {
                out = cat_ops::card_view_op(a, b, in_u64)?;
            }
        }
        43 => {
            if b == 15 {
                ap.u[0] = 3;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(g(0));
                ap.d[0] = f64::from_bits(g(1));
                ap_op(105, &mut ap)?;
                out[0] = ap.d[0].to_bits();
            } else {
                ap.u[0] = 6;
                ap.i[0] = 4;
                ap.p[0] = u2p(a);
                ap.u[2] = b;
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
            }
        }
        44 => {
            if b == 5 {
                ap.u[0] = 6;
                ap.i[0] = 3;
                ap.u[1] = a;
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
            } else {
                ap.u[0] = 6;
                ap.i[0] = 5;
                ap.p[0] = u2p(a);
                ap.u[1] = a;
                ap.u[2] = b;
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
            }
        }
        45 => {
            if b == 0 {
                ap.u[0] = 5;
                ap.p[0] = u2p(a);
                ap.u[2] = 0;
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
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
