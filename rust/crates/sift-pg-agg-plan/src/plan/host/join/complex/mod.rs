//! Complex ops (`500..=507`) for `agg::plan::host::join`.

#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::{
    guc_args, host_op, new_node, pack, pointer_op, scalar_op, unary_ast,
};
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{ext, join_cb, p2u, u2p};
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{
    SiftApArgs, ap_op, ap_q, bms_q, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr,
    make_node_op, mem_op, node_tags, read, try_fn,
};
use crate::plan::host::fields::*;

pub fn jpg_scan_path_tag(p: *const c_void, pt: u8) -> bool {
    matches!(pt, 1 | 2 | 3 | 6 | 7 | 8 | 9 | 16 | 30)
        || (pt == 10 && fd_get(p, FD_CUSTOMPATH_CUSTOM_PATHS) == 0)
}

pub fn jpg_path_tag_and_sub(p: *const c_void) -> (u64, u64, bool) {
    let pt = node_tags(p, false).3;
    let scan = jpg_scan_path_tag(p, pt);
    let sub = match pt {
        18 => fd_get(p, FD_MEMOIZEPATH_SUBPATH),
        36 => fd_get(p, FD_LIMITPATH_SUBPATH),
        34 => fd_get(p, FD_LOCKROWSPATH_SUBPATH),
        35 => fd_get(p, FD_MODIFYTABLEPATH_SUBPATH),
        3 => fd_get(p, FD_BITMAPHEAPPATH_BITMAPQUAL),
        4 => fd_get(p, FD_BITMAPANDPATH_BITMAPQUALS),
        5 => fd_get(p, FD_BITMAPORPATH_BITMAPQUALS),
        _ => 0,
    };
    let code = match pt {
        11 => 2,  // NestPath
        13 => 3,  // HashPath
        12 => 4,  // MergePath
        14 => 5,  // AppendPath
        15 => 6,  // MergeAppendPath
        18 => 7,  // MemoizePath
        36 => 8,  // LimitPath
        34 => 9,  // LockRowsPath
        35 => 10, // ModifyTablePath
        32 => 11, // SetOpPath
        33 => 12, // RecursiveUnionPath
        10 => 13, // CustomPath
        8 => 14,  // SubqueryScanPath
        24 => 15, // SortPath
        28 => 16, // AggPath
        19 => 17, // UniquePath
        22 => 18, // ProjectionPath
        21 => 19, // GatherMergePath
        2 => 20,  // IndexPath
        3 => 21,  // BitmapHeapPath
        4 => 22,  // BitmapAndPath
        5 => 23,  // BitmapOrPath
        20 => 24, // GatherPath
        17 => 25, // MaterialPath
        26 => 26, // GroupPath
        29 => 27, // GroupingSetsPath
        31 => 28, // WindowAggPath
        25 => 29, // IncrementalSortPath
        23 => 30, // ProjectSetPath
        _ => u64::from(scan),
    };
    (code, sub, scan)
}

pub fn jpg_complex(op: u32, a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut ap = SiftApArgs::default();
    let mut out = [0u64; 4];
    match op {
        500 => {
            if c == 3 {
                ap.u[0] = 10;
                ap.p[0] = u2p(a);
                ap.i[0] = b as i64;
                ap_q(9, &mut ap);
                out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
            } else if c == 2 {
                host_op!(
                    ap,
                    2,
                    u = [12],
                    p = [inp.as_ptr().cast_mut().cast()],
                    i = [inp.len() as i64]
                )?;
                out[0] = p2u(ap.p[0]);
            } else {
                host_op!(
                    ap,
                    1,
                    u = [32, u64::from(c == 1)],
                    p = [inp.as_ptr().cast_mut().cast()],
                    i = [inp.len() as i64]
                )?;
                out[0] = p2u(ap.p[0]);
            }
        }
        501 => match c {
            0 => {
                out[0] =
                    p2u(
                        ap_host::ast_op(34, u2p(a), ptr::null_mut(), ptr::null_mut(), b, 0, 0, 0)?
                            .p[0],
                    )
            }
            1 => out[0] = pointer_op(5, 2, &[a])?,
            2..=5 => {
                let v = if c == 2 {
                    pack!(
                        ap,
                        u = [1, a, g(0), g(2), g(3)],
                        i = [b as i64, i64::from(g(1) as i32)]
                    );
                    make_node_op(&mut ap)?
                } else {
                    unary_ast(20, u2p(a), 0)?.p[0]
                };
                if c == 2 && inp.len() >= 5 && g(4) != 0 {
                    fd_set_batch(v, [(FD_VAR_VARNOSYN, a), (FD_VAR_VARATTNOSYN, b)]);
                } else if c == 3 || c == 4 {
                    fd_set_batch(v, [(FD_VAR_VARNO, b), (FD_VAR_VARNOSYN, g(0))]);
                    if c == 3 {
                        fd_set_batch(v, [(FD_VAR_VARATTNO, g(1)), (FD_VAR_VARATTNOSYN, g(2))]);
                    } else if g(1) != 0 {
                        fd_set_batch(v, [(FD_VAR_VARATTNOSYN, 0), (FD_VAR_VARNULLINGRELS, 0)]);
                    }
                } else if c == 5 {
                    fd_set(v, FD_VAR_VARNULLINGRELS, 0);
                }
                out[0] = p2u(v);
            }
            6 | 7 => {
                let pa = if c == 6 {
                    let p = new_node(
                        8,
                        [
                            (FD_PARAM_PARAMKIND, 0),
                            (FD_PARAM_PARAMID, a),
                            (FD_PARAM_PARAMTYPE, b),
                            (FD_PARAM_PARAMTYPMOD, g(0)),
                        ],
                    )?;
                    fd_set_batch(
                        p,
                        [
                            (FD_PARAM_PARAMCOLLID, g(1)),
                            (FD_PARAM_LOCATION, (-1i64) as u64),
                        ],
                    );
                    p
                } else {
                    let p = unary_ast(20, u2p(a), 0)?.p[0];
                    fd_set(p, FD_PARAM_PARAMID, b);
                    p
                };
                out[0] = p2u(pa);
            }
            8 => {
                let cp = unary_ast(20, u2p(a), 0)?.p[0];
                fd_set(cp, FD_NULLTEST_ARG, b);
                out[0] = p2u(cp);
            }
            9 => {
                let [kd, ord, da, va, flt, ds, lvl, args] =
                    fd_batch(u2p(a), JOIN_AGG_PROPERTIES_FIELDS);
                let [ty, ic] = fd_batch(u2p(a), [FD_AGGREF_AGGTYPE, FD_AGGREF_INPUTCOLLID]);
                ap.u[0] = 6;
                ap.i[0] = 0;
                ap.p[0] = u2p(a);
                ap.u[2] = 1; // strip filter -> sift_agg_agg_kind
                ap_op(304, &mut ap)?;
                let (pk_ok, pkind) = (ap.u[0] != 0, ap.u[1]);
                let alen = list_length(u2p(args));
                let a0_ex = if alen == 1 {
                    let tle = u2p(list_ptr(u2p(args), 0));
                    read::tle_expr(tle as u64)
                } else {
                    0
                };
                out = [
                    u64::from(kd == u64::from(b'n'))
                        | (u64::from(ord != 0) << 1)
                        | (u64::from(da != 0) << 2)
                        | (u64::from(va != 0) << 3)
                        | (u64::from(flt != 0) << 4)
                        | (u64::from(pk_ok) << 5)
                        | (u64::from(ds != 0) << 6)
                        | (pkind << 8)
                        | (lvl << 16)
                        | (alen << 32),
                    a0_ex,
                    flt,
                    ty | (ic << 32),
                ];
            }
            _ => {
                let gr = unary_ast(20, u2p(a), 0)?.p[0];
                fd_set(gr, FD_AGGREF_AGGFILTER, 0);
                pack!(ap, u = [1, 1, g(0)], i = [b as i64, -1]);
                let v = make_node_op(&mut ap)?;
                let mut ta = SiftApArgs::default();
                pack!(ta, u = [8], p = [v], i = [1]);
                let tle = make_node_op(&mut ta)?;
                let l1 = ap_host::list_op(5, tle, ptr::null_mut(), 0, 0)?.p[0];
                fd_set(gr, FD_AGGREF_ARGS, p2u(l1));
                out[0] = p2u(gr);
            }
        },
        502 => match c {
            0 => {
                ap.u[0] = 3;
                ap.u[1] = a;
                ap.u[2] = g(0);
                ap.p[0] = u2p(b);
                ap.p[1] = u2p(g(1));
                ap.u[4] = g(2);
                ap.i[0] = 1; // set_opfuncid
                let e = make_node_op(&mut ap)?;
                if g(3) == 1 || g(3) == 2 {
                    let g6 = guc_args(6);
                    let tag = if g(3) == 1 {
                        g6.u[2] as u32
                    } else {
                        g6.u[0] as u32
                    };
                    // SAFETY: `e` is a valid newly allocated PG `OpExpr *`.
                    unsafe { *e.cast::<u32>() = tag };
                    if g(3) == 1 {
                        fd_set(e, FD_OPEXPR_OPRESULTTYPE, g(4));
                    }
                }
                out[0] = p2u(e);
            }
            1 | 4 => {
                let cx = if c == 1 {
                    pack!(ap, u = [0, 11]);
                    make_node_op(&mut ap)?
                } else {
                    unary_ast(20, u2p(a), 0)?.p[0]
                };
                fd_set_batch(
                    cx,
                    [
                        (FD_CASEEXPR_CASETYPE, if c == 1 { a } else { 16 }),
                        (FD_CASEEXPR_CASECOLLID, if c == 1 { b } else { 0 }),
                        (FD_CASEEXPR_DEFRESULT, if c == 1 { g(0) } else { b }),
                    ],
                );
                if c == 1 {
                    fd_set(cx, FD_CASEEXPR_LOCATION, (-1i64) as u64);
                    let mut args = ptr::null_mut();
                    let mut i = 1usize;
                    while i + 1 < inp.len() {
                        let w = new_node(
                            12,
                            [
                                (FD_CASEWHEN_EXPR, g(i)),
                                (FD_CASEWHEN_RESULT, g(i + 1)),
                                (FD_CASEWHEN_LOCATION, (-1i64) as u64),
                            ],
                        )?;
                        args = ap_host::list_op(0, args, w, 0, 0)?.p[0];
                        i += 2;
                    }
                    fd_set(cx, FD_CASEEXPR_ARGS, p2u(args));
                }
                out[0] = p2u(cx);
            }
            2 => {
                let co = new_node(
                    34,
                    [
                        (FD_COERCEVIAIO_ARG, a),
                        (FD_COERCEVIAIO_RESULTTYPE, 25),
                        (FD_COERCEVIAIO_RESULTCOLLID, 950),
                        (FD_COERCEVIAIO_COERCEFORMAT, 2),
                    ],
                )?;
                out[0] = p2u(co);
            }
            _ => {
                pack!(ap, u = [0, 18]);
                let q = make_node_op(&mut ap)?;
                let oc = scalar_op(102, &[4, a])?;
                let l2 = ap_host::list_op(6, u2p(b), u2p(g(0)), 0, 0)?.p[0];
                fd_set_batch(
                    q,
                    [
                        (FD_SCALARARRAYOPEXPR_OPNO, a),
                        (FD_SCALARARRAYOPEXPR_OPFUNCID, oc.u[0]),
                        (FD_SCALARARRAYOPEXPR_USEOR, 1),
                        (FD_SCALARARRAYOPEXPR_ARGS, p2u(l2)),
                    ],
                );
                fd_set(q, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
                out[0] = p2u(q);
            }
        },
        503 => match c {
            0 => {
                host_op!(ap, 101, u = [0, a])?;
                out = [ap.i[0] as u64, ap.u[0], ap.u[1], ap.u[2]];
            }
            1 => {
                host_op!(ap, 103, u = [1, a], i = [0x800 | 0x200 | 2])?;
                out = [
                    ap.u[3],
                    ap.u[1],
                    if !ap.p[1].is_null() { p2u(ap.p[0]) } else { 0 },
                    0,
                ];
            }
            2 => {
                host_op!(ap, 102, u = [2, a, b])?;
                out = [ap.u[0], ap.u[1], ap.u[2], 0];
            }
            3 => out[0] = scalar_op(101, &[2, a])?.u[0],
            4 => {
                if b == 0 {
                    out[0] = scalar_op(101, &[1, a])?.u[2]
                } else {
                    host_op!(ap, 103, u = [0, a], i = [b as i64])?;
                    let (t1, tm, co) = (ap.u[0], ap.i[0] as u64, ap.u[1]);
                    ap = SiftApArgs::default();
                    host_op!(ap, 103, u = [4, a], i = [b as i64])?;
                    out = [t1, tm, co, ap.u[0]];
                }
            }
            5 => {
                host_op!(ap, 108, u = [2, a, b])?;
                out = [ap.u[0], ap.u[1], ap.u[2], 0];
            }
            6 => {
                host_op!(
                    ap,
                    108,
                    u = [3],
                    p = [u2p(a), u2p(b), u2p(g(0))],
                    i = [g(1) as i64]
                )?;
                out[0] = if g(1) == 0 { ap.i[0] as u64 } else { ap.u[0] };
            }
            7 => {
                host_op!(ap, 102, u = [1, a])?;
                out = [u64::from(ap.u[0] != 0), ap.u[1], 0, 0];
            }
            _ => {
                host_op!(ap, 108, u = [6, a])?;
                out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
            }
        },
        _ => return tail::jpg_complex_part(op, a, b, c, inp),
    }
    let _ = bms_q;
    Ok(out)
}

const JOIN_AGG_PROPERTIES_FIELDS: [u16; 8] = [
    FD_AGGREF_AGGKIND,
    FD_AGGREF_AGGORDER,
    FD_AGGREF_AGGDIRECTARGS,
    FD_AGGREF_AGGVARIADIC,
    FD_AGGREF_AGGFILTER,
    FD_AGGREF_AGGDISTINCT,
    FD_AGGREF_AGGLEVELSUP,
    FD_AGGREF_ARGS,
];
