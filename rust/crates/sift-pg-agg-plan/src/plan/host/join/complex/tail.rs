#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{host_op, new_node, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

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
                    1 => u2p(list_ptr(u2p(a), (b as i64) - 1)),
                    2 => u2p(a),
                    _ => {
                        let ap = pg_leaf::planner_rte(u2p(a), b)?;
                        ap
                    }
                };
                if c == 0 {
                    read_fields!(
                        rte,
                        rk = FD_RANGETBLENTRY_RTEKIND,
                        inh = FD_RANGETBLENTRY_INH,
                        lat = FD_RANGETBLENTRY_LATERAL,
                        sr = FD_RANGETBLENTRY_SELF_REFERENCE,
                        sq = FD_RANGETBLENTRY_SECURITYQUALS,
                        ts = FD_RANGETBLENTRY_TABLESAMPLE,
                        rkd = FD_RANGETBLENTRY_RELKIND,
                        rid = FD_RANGETBLENTRY_RELID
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
                    let nw = pg_leaf::append_oid(cur, b)?;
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
                let [pi, par, ps, pa, pk, ptype] = fd_batch(p, PATH_PROPERTIES_FIELDS);
                let rok = if par != 0 {
                    fd_get(u2p(par), FD_RELOPTINFO_RELOPTKIND)
                } else {
                    99
                };
                let g6 = crate::plan::host::snapshot::path_settings();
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
                        | (u64::from(ptype == g6.seq_scan) << 16)
                        | (u64::from(ptype == g6.values_scan) << 17)
                        | (u64::from(ptype == g6.index_only) << 18),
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
                let n = list_length(u2p(ic_list));
                let mut rinfos = ptr::null_mut();
                let mut first_ri = 0u64;
                for idx in 0..n as i64 {
                    let ic = u2p(list_ptr(u2p(ic_list), idx));
                    let ri = fd_get(ic, FD_INDEXCLAUSE_RINFO);
                    if idx == 0 {
                        first_ri = ri;
                    }
                    rinfos = pg_leaf::append(rinfos, u2p(ri))?;
                }
                out = [p2u(rinfos), ix, first_ri, 0];
            }
            _ => {
                let [sp, um] = fd_batch(u2p(a), [FD_UNIQUEPATH_SUBPATH, FD_UNIQUEPATH_UMETHOD]);
                let settings = crate::plan::host::snapshot::planner_settings();
                let pg_ver = settings.version & 0xFFFF_FFFF;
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
                let ap = pg_leaf::qual_cost(u2p(b), u2p(a), i64::from(g(0) == 0))?;
                out = [ap.startup.to_bits(), ap.per_tuple.to_bits(), 0, 0];
            }
            1 => {
                let ap = pg_leaf::pathkeys_prefix(u2p(a), u2p(b))?;
                out = [ap.contained, ap.prefix as u64, 0, 0];
            }
            2 => {
                let ap = pg_leaf::page_costs(a)?;
                out[0] = ap.random.to_bits();
            }
            3 => {
                read_fields!(
                    u2p(b),
                    tc = FD_PATH_TOTAL_COST,
                    rw = FD_PATH_ROWS,
                    ptg = FD_PATH_PATHTARGET
                );
                let w = fd_get(u2p(ptg), FD_PATHTARGET_WIDTH);
                let g0 = crate::plan::host::snapshot::planner_settings();
                let ap = pg_leaf::sort_cost(
                    u2p(a),
                    f64::from_bits(tc),
                    f64::from_bits(rw),
                    w as i64,
                    0.0,
                    g0.work_mem,
                    -1.0,
                )?;
                out[0] = ap.total.to_bits();
            }
            4 => {
                pg_leaf::left_join_paths(u2p(a), u2p(b), u2p(g(0)), u2p(g(1)), u2p(g(2)))?;
            }
            5 => {
                let m = join_cb(17 + b)?;
                let cp = if b == 0 {
                    let cp = pg_leaf::make_or_copy(21, core::ptr::null_mut())?;
                    let g6 = crate::plan::host::snapshot::path_settings();
                    let ca = pg_leaf::clamp_rows(f64::from_bits(g(2)))?;
                    let rt = fd_get(u2p(a), FD_RELOPTINFO_RELTARGET);
                    fd_set_batch(
                        cp,
                        [
                            (FD_PATH_PATHTYPE, g6.custom_scan),
                            (FD_PATH_PARENT, a),
                            (FD_PATH_PATHTARGET, rt),
                            (FD_PATH_ROWS, ca.to_bits()),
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
                    pg_leaf::custom_path(
                        u2p(a),
                        core::ptr::null_mut(),
                        u2p(g(3)),
                        u2p(g(4)),
                        m,
                        f64::from_bits(g(0)),
                        f64::from_bits(g(1)),
                        f64::from_bits(g(2)),
                    )?
                };
                if inp.len() >= 6 && (g(5) as i64) >= 0 {
                    pg_leaf::set_disabled(cp, g(5) as i64)?;
                }
                let mut fa = SiftApArgs::default();
                fa.u[0] = 6;
                fa.i[0] = 5;
                fa.u[2] = 3; // sift_agg_force_price
                fa.p[0] = cp;
                operations::scope_catalog(&mut fa)?;
                out[0] = p2u(cp);
            }
            6 => {
                let m = join_cb(21 + b)?;
                let cs = new_node(
                    22,
                    [
                        (FD_PLAN_TARGETLIST, g(0)),
                        (FD_PLAN_QUAL, g(1)),
                        (FD_CUSTOMSCAN_FLAGS, g(2) & 0xFFFF_FFFF),
                        (FD_CUSTOMSCAN_CUSTOM_PLANS, g(3)),
                    ],
                )?;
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
                pg_leaf::materialize_paths(
                    u2p(a),
                    u2p(b),
                    u2p(g(0)),
                    u2p(g(1)),
                    g(2),
                    inp[3..].as_ptr().cast_mut().cast(),
                    (inp.len() - 3) as i64,
                )?;
            }
        },
        506 => match c {
            0 => {
                let ap = pg_leaf::proc_node(u2p(a))?;
                out = [p2u(ap.slot), ap.is_null, 0, 0];
            }
            1 => {
                let ap = pg_leaf::eval_expr(u2p(a), u2p(b))?;
                out = [ap.value, ap.is_null, 0, 0];
            }
            2 => {
                let ap = pg_leaf::slot_attr(u2p(a), b as i64)?;
                out = [ap.value, ap.is_null, 0, 0];
            }
            3 => {
                let ap = pg_leaf::slot_info(u2p(a), i64::from(b != 0))?;
                out = [p2u(ap.values), p2u(ap.nulls), p2u(ap.desc), ap.natts];
            }
            4 => {
                let ap = pg_leaf::minimal_tuple(u2p(a))?;
                out = [p2u(ap.tuple), ap.len, 0, 0];
            }
            5 => {
                let ap = pg_leaf::packed_bytes(a)?;
                out = [p2u(ap.data), ap.len, 0, 0];
            }
            6 => {
                ap.u[0] = 0;
                ap.p[0] = u2p(a);
                ap.p[2] = inp.as_ptr().cast_mut().cast();
                operations::join_exec(&mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            7 => {
                host_op!(ap, join_exec, u = [5], p = [u2p(a)])?;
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
                pg_leaf::on_reset(u2p(a), cb, u2p(b))?;
            }
        },
        507 => match c {
            0 => {
                let (mut lo, mut hi) = (0i64, 0i64);
                let ok = invoke::call!(
                    ext::sift_agg_stat_int_span,
                    bool_ptr_ptr_bool_ptr_ptr_ptr_ptr,
                    a,
                    b,
                    1,
                    p2u((&raw mut lo).cast()),
                    p2u((&raw mut hi).cast()),
                    0,
                    0
                )?;
                out = [ok, lo as u64, hi as u64, 0];
            }
            1 => {
                let (mut lo, mut hi) = (0i64, 0i64);
                let ok = invoke::call!(
                    ext::agg_interval_day_bounds,
                    bool_ptr_ptr_ptr_ptr_ptr,
                    a,
                    b,
                    g(0),
                    p2u((&raw mut lo).cast()),
                    p2u((&raw mut hi).cast())
                )?;
                out = [ok, lo as u64, hi as u64, 0];
            }
            2 => {
                let lead = if g(2) != 0 {
                    invoke::call!(ext::sift_agg_lead_heap_att, i16_ptr, g(3))?
                } else {
                    invoke::call!(
                        ext::sift_agg_base_lead_att,
                        i16_u32_bool_ptr,
                        g(3),
                        g(4),
                        g(5)
                    )?
                };
                let mut dv = 0.0f64;
                let ks = invoke::call!(
                    ext::sift_agg_join_key_share,
                    f64_ptr_ptr_i16_ptr_ptr_ptr_ptr,
                    a,
                    b,
                    lead,
                    g(0),
                    g(1),
                    g(6),
                    p2u((&raw mut dv).cast())
                )?;
                out = [ks, dv.to_bits(), 0, 0];
            }
            3 => {
                let (mut open, mut scan) = (0.0f64, 0.0f64);
                let op = p2u((&raw mut open).cast());
                let sc = p2u((&raw mut scan).cast());
                let [x, y, z] = core::array::from_fn(g);
                if g(3) == 0 {
                    invoke::call!(
                        ext::sift_agg_agg_cost,
                        void_ptr_ptr_ptr_ptr_f64_ptr_ptr,
                        a,
                        b,
                        x,
                        y,
                        z,
                        op,
                        sc
                    )?;
                } else {
                    invoke::call!(
                        ext::sift_agg_table_spec_cost,
                        void_ptr_ptr_u32_ptr_f64_ptr_ptr,
                        a,
                        b,
                        x,
                        y,
                        z,
                        op,
                        sc
                    )?;
                }
                out = [open.to_bits(), scan.to_bits(), 0, 0];
            }
            4 => {
                let mut f: *mut c_void = ptr::null_mut();
                let ok = invoke::call!(
                    ext::sift_cte_fold_consts,
                    bool_ptr_ptr,
                    a,
                    p2u((&raw mut f).cast())
                )?;
                out = [ok, p2u(f), 0, 0];
            }
            5 => {
                let mut bf = false;
                let d = invoke::call!(
                    ext::sift_agg_vec_datum,
                    u64_ptr_u16_u32_int_ptr,
                    a,
                    b,
                    g(0),
                    g(1),
                    p2u((&raw mut bf).cast())
                )?;
                out = [d, u64::from(bf), 0, 0];
            }
            6 => {
                host_op!(
                    ap,
                    join_exec,
                    u = [11, g(1)],
                    p = [u2p(a)],
                    i = [b as i64, g(0) as i64]
                )?;
                out = [ap.u[0], ap.u[1], ap.u[2], 0];
            }
            7 => {
                let ops = if g(0) == 1 {
                    invoke::call!(crate::hooks::sift_store_ops_require, ptr_u32_bool, a, b)?
                } else {
                    invoke::call!(crate::hooks::sift_store_ops_for_oid, ptr_u32_bool, a, b)?
                };
                if ops != 0 {
                    let [z, sc] = fd_batch(u2p(ops), [FD_SIFTSTOREOPS_ZONE, FD_SIFTSTOREOPS_SCOPE]);
                    let mut ea = SiftApArgs::default();
                    host_op!(ea, scope_exec, u = [6, 100], p = [u2p(ops)])?;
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
                    operations::scope_exec(&mut ap)?;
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
                    host_op!(ap, join_exec, p[2] = [inp.as_ptr().cast_mut().cast()])?;
                    if b == 0 {
                        out = [ap.i[0] as u64, ap.u[0], 0, 0];
                    } else if b == 1 {
                        out = [p2u(ap.p[0]), ap.u[0], 0, 0];
                    }
                }
            }
            9 => {
                let mut att = 0i16;
                let p = invoke::call!(
                    ext::sift_dimcache_whole_table,
                    ptr_ptr_int_ptr,
                    a,
                    b,
                    p2u((&raw mut att).cast())
                )?;
                out = [p, i64::from(att) as u64, 0, 0];
            }
            10 => {
                let mut iv = 0;
                out[0] = invoke::call!(
                    ext::sift_agg_doc_present_var,
                    ptr_ptr_ptr_ptr,
                    a,
                    b,
                    p2u((&raw mut iv).cast())
                )?;
            }
            _ => {
                let mut dv = 0.0f64;
                out[0] = invoke::call!(
                    ext::sift_agg_group_spill_cost,
                    f64_ptr_f64_f64_ptr,
                    a,
                    b,
                    g(0),
                    p2u((&raw mut dv).cast())
                )?;
            }
        },
        _ => {}
    }
    Ok(out)
}

const PATH_PROPERTIES_FIELDS: [u16; 6] = [
    FD_PATH_PARAM_INFO,
    FD_PATH_PARENT,
    FD_PATH_PARALLEL_SAFE,
    FD_PATH_PARALLEL_AWARE,
    FD_PATH_PATHKEYS,
    FD_PATH_PATHTYPE,
];
