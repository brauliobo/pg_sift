//! Complex ops (`500..=507`) for `agg::plan::host::join`.

#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::new_node;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{ext, join_cb, p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr, node_tags, read,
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
                out = crate::plan::host::client::bitmap(u2p(a)).window(b as i32);
            } else {
                let input = inp.as_ptr().cast_mut().cast();
                let count = inp.len() as u64;
                out[0] = p2u(match c {
                    2 => pg_leaf::make_bitmap(input, count)?,
                    1 => pg_leaf::make_ints(input, count)?,
                    _ => pg_leaf::make_list(input, count)?,
                });
            }
        }
        501 => match c {
            0 => out[0] = p2u(pg_leaf::ast_varattnos(u2p(a), b)?),
            1 => out[0] = pg_leaf::walk_expr_children(u2p(a))? as u64,
            2..=5 => {
                let v = if c == 2 {
                    pg_leaf::make_var(a, b as i64, g(0), i64::from(g(1) as i32), g(2), g(3))?
                } else {
                    pg_leaf::ast_copy(u2p(a))?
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
                    let p = pg_leaf::ast_copy(u2p(a))?;
                    fd_set(p, FD_PARAM_PARAMID, b);
                    p
                };
                out[0] = p2u(pa);
            }
            8 => {
                let cp = pg_leaf::ast_copy(u2p(a))?;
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
                operations::scope_catalog(&mut ap)?;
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
                let gr = pg_leaf::ast_copy(u2p(a))?;
                fd_set(gr, FD_AGGREF_AGGFILTER, 0);
                let v = pg_leaf::make_var(1, b as i64, g(0), -1, 0, 0)?;
                let tle = pg_leaf::target_entry(v, 1, core::ptr::null_mut(), 0, 0)?;
                let l1 = pg_leaf::list1(tle)?;
                fd_set(gr, FD_AGGREF_ARGS, p2u(l1));
                out[0] = p2u(gr);
            }
        },
        502 => match c {
            0 => {
                let e = pg_leaf::make_op(a, g(0), 0, u2p(b), u2p(g(1)), 0, g(2), 1)?;
                if g(3) == 1 || g(3) == 2 {
                    let g6 = crate::plan::host::snapshot::path_settings();
                    let tag = if g(3) == 1 {
                        g6.null_if as u32
                    } else {
                        g6.distinct_expr as u32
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
                    pg_leaf::make_or_copy(11, core::ptr::null_mut())?
                } else {
                    pg_leaf::ast_copy(u2p(a))?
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
                        args = pg_leaf::append(args, w)?;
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
                let q = pg_leaf::make_or_copy(18, core::ptr::null_mut())?;
                let oc = pg_leaf::operator_info(a)?;
                let l2 = pg_leaf::list2(u2p(b), u2p(g(0)))?;
                fd_set_batch(
                    q,
                    [
                        (FD_SCALARARRAYOPEXPR_OPNO, a),
                        (FD_SCALARARRAYOPEXPR_OPFUNCID, oc.function),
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
                let ap = pg_leaf::type_layout(a as u32)?;
                out = [ap.len as u64, ap.byval, ap.align, ap.collation];
            }
            1 => {
                let ap = pg_leaf::type_cache(a, 0x800 | 0x200 | 2)?;
                out = [
                    ap.btree_family,
                    ap.lt,
                    if !ap.element.is_null() {
                        p2u(ap.cache)
                    } else {
                        0
                    },
                    0,
                ];
            }
            2 => {
                let ap = pg_leaf::join_support(a, b)?;
                out = [ap.flags, ap.lhs, ap.rhs, 0];
            }
            3 => out[0] = pg_leaf::equal_image(a as u32)?,
            4 => {
                if b == 0 {
                    out[0] = pg_leaf::type_array(a as u32)?
                } else {
                    let ap = pg_leaf::attribute_layout(a, b as i64)?;
                    let (t1, tm, co) = (ap.ty, ap.typmod as u64, ap.collation);
                    let ap = pg_leaf::attribute_type(a, b as i64)?;
                    out = [t1, tm, co, ap];
                }
            }
            5 => {
                let ap = pg_leaf::range_bounds(a, b)?;
                out = [ap.flags, ap.lo, ap.hi, 0];
            }
            6 => {
                out[0] = if g(1) == 0 {
                    pg_leaf::range_compare(u2p(a), u2p(b), u2p(g(0)))? as u64
                } else {
                    pg_leaf::range_overlap(u2p(a), u2p(b), u2p(g(0)))?
                };
            }
            7 => {
                let ap = pg_leaf::equality_operator(a)?;
                out = [u64::from(ap.eq != 0), ap.reverse, 0, 0];
            }
            _ => {
                let ap = pg_leaf::transaction_info(a)?;
                out = [ap.subclass, ap.user_id, ap.finite, ap.timestamp];
            }
        },
        _ => return tail::jpg_complex_part(op, a, b, c, inp),
    }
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
