#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub fn jpg_complex_part(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    inp: &[u64],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut ap = SiftApArgs::default();
    let mut out = [0u64; 4];
    match op {
        504 => match c {
            0 | 1 => {
                let rte = match g(0) {
                    1 => u2p(list_q(1, u2p(a), (b as i64) - 1, ptr::null_mut(), 0)),
                    2 => u2p(a),
                    _ => {
                        ap.u[0] = 3;
                        ap.p[0] = u2p(a);
                        ap.u[1] = b;
                        ap_op(201, &mut ap)?;
                        ap.p[0]
                    }
                };
                if c == 0 {
                    let [rk, inh, lat, sr, sq, ts, rkd, rid] = fd_batch(
                        rte,
                        [
                            FD_RANGETBLENTRY_RTEKIND,
                            FD_RANGETBLENTRY_INH,
                            FD_RANGETBLENTRY_LATERAL,
                            FD_RANGETBLENTRY_SELF_REFERENCE,
                            FD_RANGETBLENTRY_SECURITYQUALS,
                            FD_RANGETBLENTRY_TABLESAMPLE,
                            FD_RANGETBLENTRY_RELKIND,
                            FD_RANGETBLENTRY_RELID,
                        ],
                    );
                    let clvl = fd_get(rte, FD_RANGETBLENTRY_CTELEVELSUP);
                    out = [
                        rk | (u64::from(inh != 0) << 8)
                            | (u64::from(lat != 0) << 9)
                            | (u64::from(sr != 0) << 10)
                            | (u64::from(sq != 0) << 11)
                            | (u64::from(ts != 0) << 12)
                            | ((rkd & 0xFF) << 16),
                        rid,
                        clvl,
                        p2u(rte),
                    ];
                } else {
                    out = fd_batch(
                        rte,
                        [
                            FD_RANGETBLENTRY_SUBQUERY,
                            FD_RANGETBLENTRY_VALUES_LISTS,
                            FD_RANGETBLENTRY_FUNCTIONS,
                            FD_RANGETBLENTRY_CTENAME,
                        ],
                    );
                }
            }
            2 => {
                let glob = u2p(fd_get(u2p(a), FD_PLANNERINFO_GLOB));
                if b != 0 && !glob.is_null() {
                    let cur = u2p(fd_get(glob, FD_PLANNERGLOBAL_RELATIONOIDS));
                    let nw = ap_host::list_op(2, cur, ptr::null_mut(), 0, b)?.p[0];
                    fd_set(glob, FD_PLANNERGLOBAL_RELATIONOIDS, p2u(nw));
                }
                if !glob.is_null() {
                    let [sr, sp] =
                        fd_batch(glob, [FD_PLANNERGLOBAL_SUBROOTS, FD_PLANNERGLOBAL_SUBPLANS]);
                    out = [sr, sp, 0, 0];
                }
            }
            3 => {
                let p = u2p(a);
                let (code, sub, scan) = jpg_path_tag_and_sub(p);
                let [pi, par, ps, pa, pk, ptype] = fd_batch(
                    p,
                    [
                        FD_PATH_PARAM_INFO,
                        FD_PATH_PARENT,
                        FD_PATH_PARALLEL_SAFE,
                        FD_PATH_PARALLEL_AWARE,
                        FD_PATH_PATHKEYS,
                        FD_PATH_PATHTYPE,
                    ],
                );
                let rok = if par != 0 {
                    fd_get(u2p(par), FD_RELOPTINFO_RELOPTKIND)
                } else {
                    99
                };
                let mut g6 = SiftApArgs::default();
                g6.u[0] = 6;
                ap_q(10, &mut g6);
                let is_upper = par != 0 && (rok == 4 || rok == 5); // RELOPT_UPPER_REL / OTHER_UPPER_REL
                out = [
                    code | (u64::from(scan) << 8)
                        | (u64::from(pi != 0) << 9)
                        | (u64::from(is_upper) << 10)
                        | (u64::from(ps != 0) << 11)
                        | (u64::from(pa != 0) << 12)
                        | (u64::from(pk != 0) << 13)
                        | (u64::from(rok == 0) << 14)
                        | (u64::from(rok == 2) << 15)
                        | (u64::from(ptype == g6.u[3]) << 16)
                        | (u64::from(ptype == g6.u[4]) << 17)
                        | (u64::from(ptype == g6.u[5]) << 18),
                    sub,
                    par,
                    pi,
                ];
            }
            4 => {
                let p = u2p(a);
                match node_tags(p, false).3 {
                    14 => out[0] = fd_get(p, FD_APPENDPATH_SUBPATHS),
                    15 => out[0] = fd_get(p, FD_MERGEAPPENDPATH_SUBPATHS),
                    8 => out[0] = fd_get(p, FD_SUBQUERYSCANPATH_SUBPATH),
                    33 => {
                        let [l, r] = fd_batch(
                            p,
                            [
                                FD_RECURSIVEUNIONPATH_LEFTPATH,
                                FD_RECURSIVEUNIONPATH_RIGHTPATH,
                            ],
                        );
                        out = [l, r, 0, 0];
                    }
                    32 => {
                        let [l, r] = fd_batch(p, [FD_SETOPPATH_LEFTPATH, FD_SETOPPATH_RIGHTPATH]);
                        out = [l, r, 0, 0];
                    }
                    _ => {}
                }
            }
            5 => {
                let [ic_list, ix] =
                    fd_batch(u2p(a), [FD_INDEXPATH_INDEXCLAUSES, FD_INDEXPATH_INDEXINFO]);
                let n = list_q(0, u2p(ic_list), 0, ptr::null_mut(), 0);
                let mut rinfos = ptr::null_mut();
                let mut first_ri = 0u64;
                for idx in 0..n as i64 {
                    let ic = u2p(list_q(1, u2p(ic_list), idx, ptr::null_mut(), 0));
                    let ri = fd_get(ic, FD_INDEXCLAUSE_RINFO);
                    if idx == 0 {
                        first_ri = ri;
                    }
                    rinfos = ap_host::list_op(0, rinfos, u2p(ri), 0, 0)?.p[0];
                }
                out = [p2u(rinfos), ix, first_ri, 0];
            }
            _ => {
                let [sp, um] = fd_batch(u2p(a), [FD_UNIQUEPATH_SUBPATH, FD_UNIQUEPATH_UMETHOD]);
                ap_q(10, &mut ap);
                let pg_ver = ap.u[5] & 0xFFFF_FFFF;
                out = [
                    fd_get(u2p(sp), FD_PATH_PATHTARGET),
                    u64::from(pg_ver < 190_000 && um == 1),
                    0,
                    0,
                ];
            }
        },
        505 => match c {
            0 => {
                ap.u[0] = 4;
                ap.p[0] = u2p(b);
                ap.p[1] = u2p(a);
                ap.i[0] = i64::from(g(0) == 0);
                ap_op(105, &mut ap)?;
                out = [ap.d[0].to_bits(), ap.d[1].to_bits(), 0, 0];
            }
            1 => {
                ap.u[0] = 6;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(201, &mut ap)?;
                out = [ap.u[0], ap.i[0] as u64, 0, 0];
            }
            2 => {
                ap.u[0] = 5;
                ap.u[1] = a;
                ap_op(105, &mut ap)?;
                out[0] = ap.d[0].to_bits();
            }
            3 => {
                let [tc, rw, ptg] = fd_batch(
                    u2p(b),
                    [FD_PATH_TOTAL_COST, FD_PATH_ROWS, FD_PATH_PATHTARGET],
                );
                let w = if ptg != 0 {
                    fd_get(u2p(ptg), FD_PATHTARGET_WIDTH)
                } else {
                    0
                };
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                ap.u[0] = 14;
                ap.p[0] = u2p(a);
                ap.d[0] = f64::from_bits(tc);
                ap.d[1] = f64::from_bits(rw);
                ap.i[0] = w as i64;
                ap.d[2] = 0.0;
                ap.i[1] = g0.i[0];
                ap.d[3] = -1.0;
                ap_op(200, &mut ap)?;
                out[0] = ap.d[1].to_bits();
            }
            4 => {
                ap.u[0] = 1;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.p[2] = inp.as_ptr().cast_mut().cast();
                ap_op(202, &mut ap)?;
            }
            5 => {
                let m = join_cb(17 + b)?;
                let cp = if b == 0 {
                    ap.u[0] = 0;
                    ap.u[1] = 21; // CustomPath
                    let cp = make_node_op(&mut ap)?;
                    let mut g6 = SiftApArgs::default();
                    g6.u[0] = 6;
                    ap_q(10, &mut g6);
                    let mut ca = SiftApArgs::default();
                    ca.u[0] = 2;
                    ca.d[0] = f64::from_bits(g(2));
                    ap_op(105, &mut ca)?;
                    let rt = fd_get(u2p(a), FD_RELOPTINFO_RELTARGET);
                    fd_set_batch(
                        cp,
                        [
                            (FD_PATH_PATHTYPE, g6.u[1]),
                            (FD_PATH_PARENT, a),
                            (FD_PATH_PATHTARGET, rt),
                            (FD_PATH_ROWS, ca.d[0].to_bits()),
                        ],
                    );
                    fd_set_batch(
                        cp,
                        [
                            (FD_PATH_STARTUP_COST, g(0)),
                            (FD_PATH_TOTAL_COST, g(1)),
                            (FD_PATH_PARALLEL_AWARE, u64::from((g(6) & 1) != 0)),
                            (FD_PATH_PARALLEL_SAFE, u64::from((g(6) & 2) != 0)),
                        ],
                    );
                    fd_set_batch(
                        cp,
                        [
                            (FD_PATH_PARALLEL_WORKERS, g(7)),
                            (FD_CUSTOMPATH_CUSTOM_PATHS, g(4)),
                            (FD_CUSTOMPATH_CUSTOM_PRIVATE, g(3)),
                            (FD_CUSTOMPATH_METHODS, p2u(m)),
                        ],
                    );
                    cp
                } else {
                    ap.u[0] = 24;
                    ap.p[0] = u2p(a);
                    ap.p[4] = m;
                    ap.d[0] = f64::from_bits(g(0));
                    ap.d[1] = f64::from_bits(g(1));
                    ap.d[2] = f64::from_bits(g(2));
                    ap.p[2] = u2p(g(3));
                    ap.p[3] = u2p(g(4));
                    ap_op(200, &mut ap)?;
                    ap.p[0]
                };
                if inp.len() >= 6 && (g(5) as i64) >= 0 {
                    let mut da = SiftApArgs::default();
                    da.u[0] = 3;
                    da.i[0] = 3;
                    da.p[0] = cp;
                    da.i[1] = g(5) as i64;
                    ap_op(202, &mut da)?;
                }
                let mut fa = SiftApArgs::default();
                fa.u[0] = 6;
                fa.i[0] = 5;
                fa.u[2] = 3; // sift_agg_force_price
                fa.p[0] = cp;
                ap_op(304, &mut fa)?;
                out[0] = p2u(cp);
            }
            6 => {
                let m = join_cb(21 + b)?;
                ap.u[0] = 0;
                ap.u[1] = 22; // CustomScan
                let cs = make_node_op(&mut ap)?;
                fd_set_batch(
                    cs,
                    [
                        (FD_PLAN_TARGETLIST, g(0)),
                        (FD_PLAN_QUAL, g(1)),
                        (FD_CUSTOMSCAN_FLAGS, g(2) & 0xFFFF_FFFF),
                        (FD_CUSTOMSCAN_CUSTOM_PLANS, g(3)),
                    ],
                );
                fd_set_batch(
                    cs,
                    [
                        (FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, g(4)),
                        (FD_CUSTOMSCAN_CUSTOM_PRIVATE, g(5)),
                        (FD_CUSTOMSCAN_CUSTOM_EXPRS, g(6)),
                        (FD_CUSTOMSCAN_METHODS, p2u(m)),
                    ],
                );
                out[0] = p2u(cs);
            }
            _ => {
                ap.u[0] = 2;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.p[2] = inp.as_ptr().cast_mut().cast();
                ap.i[0] = inp.len() as i64;
                ap_op(202, &mut ap)?;
            }
        },
        506 => match c {
            0 => {
                ap.u[0] = 3;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out = [p2u(ap.p[0]), ap.u[0], 0, 0];
            }
            1 => {
                ap.u[0] = 17;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(404, &mut ap)?;
                out = [ap.u[0], ap.u[1], 0, 0];
            }
            2 => {
                ap.u[0] = 15;
                ap.p[0] = u2p(a);
                ap.i[0] = b as i64;
                ap_op(404, &mut ap)?;
                out = [ap.u[0], ap.u[1], 0, 0];
            }
            3 => {
                ap.u[0] = 14;
                ap.p[0] = u2p(a);
                ap.i[0] = i64::from(b != 0);
                ap_op(404, &mut ap)?;
                out = [p2u(ap.p[0]), p2u(ap.p[1]), p2u(ap.p[2]), ap.u[1]];
            }
            4 => {
                ap.u[0] = 18;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out = [p2u(ap.p[0]), ap.u[0], 0, 0];
            }
            5 => {
                ap.u[0] = 6;
                ap.u[1] = a;
                ap_op(106, &mut ap)?;
                out = [p2u(ap.p[0]), ap.u[0], 0, 0];
            }
            6 => {
                ap.u[0] = 0;
                ap.p[0] = u2p(a);
                ap.p[2] = inp.as_ptr().cast_mut().cast();
                ap_op(406, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            7 => {
                ap.u[0] = 5;
                ap.p[0] = u2p(a);
                ap_op(406, &mut ap)?;
                out = [
                    ap.d[0].to_bits(),
                    ap.d[1].to_bits(),
                    ap.d[2].to_bits(),
                    ap.d[3].to_bits(),
                ];
            }
            _ => {
                let cb = join_cb(if g(0) == 2 {
                    11
                } else if g(0) == 1 {
                    13
                } else {
                    12
                })?;
                mem_op(16, u2p(a), cb, u2p(b), 0, 0, 0)?;
            }
        },
        507 => match c {
            0 => {
                let (mut lo, mut hi) = (0i64, 0i64);
                let ok = try_fn(
                    150,
                    ext::sift_agg_stat_int_span as *const () as *mut c_void,
                    &[
                        a,
                        b,
                        1,
                        p2u((&raw mut lo).cast()),
                        p2u((&raw mut hi).cast()),
                        0,
                        0,
                    ],
                )?[0];
                out = [ok, lo as u64, hi as u64, 0];
            }
            1 => {
                let (mut lo, mut hi) = (0i64, 0i64);
                let ok = try_fn(
                    151,
                    ext::agg_interval_day_bounds as *const () as *mut c_void,
                    &[
                        a,
                        b,
                        g(0),
                        p2u((&raw mut lo).cast()),
                        p2u((&raw mut hi).cast()),
                    ],
                )?[0];
                out = [ok, lo as u64, hi as u64, 0];
            }
            2 => {
                let lead = if g(2) != 0 {
                    try_fn(
                        152,
                        ext::sift_agg_lead_heap_att as *const () as *mut c_void,
                        &[g(3)],
                    )?[0]
                } else {
                    try_fn(
                        153,
                        ext::sift_agg_base_lead_att as *const () as *mut c_void,
                        &[g(3), g(4), g(5)],
                    )?[0]
                };
                let mut dv = 0.0f64;
                let ks = try_fn(
                    118,
                    ext::sift_agg_join_key_share as *const () as *mut c_void,
                    &[a, b, lead, g(0), g(1), g(6), p2u((&raw mut dv).cast())],
                )?[0];
                out = [ks, dv.to_bits(), 0, 0];
            }
            3 => {
                let (mut open, mut scan) = (0.0f64, 0.0f64);
                if g(3) == 0 {
                    try_fn(
                        137,
                        ext::sift_agg_agg_cost as *const () as *mut c_void,
                        &[
                            a,
                            b,
                            g(0),
                            g(1),
                            g(2),
                            p2u((&raw mut open).cast()),
                            p2u((&raw mut scan).cast()),
                        ],
                    )?;
                } else {
                    try_fn(
                        119,
                        ext::sift_agg_table_spec_cost as *const () as *mut c_void,
                        &[
                            a,
                            b,
                            g(0),
                            g(1),
                            g(2),
                            p2u((&raw mut open).cast()),
                            p2u((&raw mut scan).cast()),
                        ],
                    )?;
                }
                out = [open.to_bits(), scan.to_bits(), 0, 0];
            }
            4 => {
                let mut f: *mut c_void = ptr::null_mut();
                let ok = try_fn(
                    1,
                    ext::sift_cte_fold_consts as *const () as *mut c_void,
                    &[a, p2u((&raw mut f).cast())],
                )?[0];
                out = [ok, p2u(f), 0, 0];
            }
            5 => {
                let mut bf = false;
                let d = try_fn(
                    184,
                    ext::sift_agg_vec_datum as *const () as *mut c_void,
                    &[a, b, g(0), g(1), p2u((&raw mut bf).cast())],
                )?[0];
                out = [d, u64::from(bf), 0, 0];
            }
            6 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(a);
                ap.i[0] = b as i64;
                ap.i[1] = g(0) as i64;
                ap.u[1] = g(1);
                ap_op(406, &mut ap)?;
                out = [ap.u[0], ap.u[1], ap.u[2], 0];
            }
            7 => {
                let ops = if g(0) == 1 {
                    try_fn(
                        27,
                        crate::hooks::sift_store_ops_require as *const () as *mut c_void,
                        &[a, b],
                    )?[0]
                } else {
                    try_fn(
                        27,
                        crate::hooks::sift_store_ops_for_oid as *const () as *mut c_void,
                        &[a, b],
                    )?[0]
                };
                if ops != 0 {
                    let [z, sc] = fd_batch(u2p(ops), [FD_SIFTSTOREOPS_ZONE, FD_SIFTSTOREOPS_SCOPE]);
                    let mut ea = SiftApArgs::default();
                    ea.u[0] = 6;
                    ea.u[1] = 100;
                    ea.p[0] = u2p(ops);
                    ap_op(405, &mut ea)?;
                    let has_rk = ((ea.u[0] >> 6) & 1) != 0;
                    let has_conn = fd_get(u2p(ops), FD_SIFTSTOREOPS_CONN) != 0;
                    let _ = sc;
                    out = [
                        ops,
                        u64::from(z != 0),
                        u64::from(has_conn),
                        u64::from(has_rk),
                    ];
                }
            }
            8 => {
                if b == 10 {
                    out[0] = u64::from(a != 0 && fd_get(u2p(a), FD_SIFTSTOREOPS_CONN) != 0);
                } else if b == 2 {
                    ap.u[0] = 6;
                    ap.u[1] = 3;
                    ap.p[0] = u2p(a);
                    ap.p[2] = inp.as_ptr().cast_mut().cast();
                    ap_op(405, &mut ap)?;
                    // SAFETY: `in[1]` and `in[2]` are valid `int64 *` pointers per caller contract.
                    unsafe {
                        if g(1) != 0 {
                            *u2p(g(1)).cast::<i64>() = ap.u[0] as i64;
                        }
                        if g(2) != 0 {
                            *u2p(g(2)).cast::<i64>() = ap.u[1] as i64;
                        }
                    }
                } else {
                    ap.u[0] = 12;
                    ap.p[0] = u2p(a);
                    ap.i[0] = if b == 0 {
                        0
                    } else if b == 1 {
                        1
                    } else if b == 3 {
                        2
                    } else {
                        3
                    };
                    ap.p[2] = inp.as_ptr().cast_mut().cast();
                    ap_op(406, &mut ap)?;
                    if b == 0 {
                        out = [ap.i[0] as u64, ap.u[0], 0, 0];
                    } else if b == 1 {
                        out = [p2u(ap.p[0]), ap.u[0], 0, 0];
                    }
                }
            }
            9 => {
                let mut att = 0i16;
                let p = try_fn(
                    402,
                    ext::sift_dimcache_whole_table as *const () as *mut c_void,
                    &[a, b, p2u((&raw mut att).cast())],
                )?[0];
                out = [p, i64::from(att) as u64, 0, 0];
            }
            10 => {
                let mut iv = 0 as c_int;
                out[0] = try_fn(
                    25,
                    ext::sift_agg_doc_present_var as *const () as *mut c_void,
                    &[a, b, p2u((&raw mut iv).cast())],
                )?[0];
            }
            _ => {
                let mut dv = 0.0f64;
                out[0] = try_fn(
                    49,
                    ext::sift_agg_group_spill_cost as *const () as *mut c_void,
                    &[a, b, g(0), p2u((&raw mut dv).cast())],
                )?[0];
            }
        },
        _ => {}
    }
    let _ = bms_q;
    Ok(out)
}
