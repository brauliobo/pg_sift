//! Unified `agg_plan_pg_{a,b,c,d,e}.c` backend for `agg::plan::join::pg_leaf::jpg4`.
//! Replaces the retired `src/host_pg/agg_plan_pg_join.c` (996 C LOC).

#[cfg(feature = "host-pg")]
pub(crate) mod complex;
#[cfg(feature = "host-pg")]
pub(crate) mod ext;
#[cfg(feature = "host-pg")]
pub(crate) mod structs;

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, bms_op, bms_q, fd_get, fd_set, list_q, make_node_op, mem_op, node_tags,
};
use crate::agg::plan::host::fields::*;

#[inline]
pub(crate) fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

#[inline]
pub(crate) fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

pub(crate) fn join_cb(idx: u64) -> Result<*mut c_void, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.u[0] = 0;
    ap.u[1] = idx;
    ap_op(202, &mut ap)?;
    Ok(ap.p[0])
}

pub(crate) fn jpg_node_tag(n: *const c_void) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    let (_, ast, _, _, _) = node_tags(n, false);
    if ast == 12 {
        let bop = fd_get(n, FD_BOOLEXPR_BOOLOP);
        return Ok(if bop == 0 {
            21
        } else if bop == 1 {
            22
        } else {
            23
        });
    }
    Ok(match ast {
        6 => 1,   // Var
        7 => 2,   // Const
        8 => 3,   // Param
        9 => 4,   // OpExpr
        10 => 5,  // FuncExpr
        16 => 6,  // RelabelType
        20 => 7,  // List
        27 => 8,  // SubPlan
        28 => 9,  // AlternativeSubPlan
        21 => 10, // PlaceHolderVar
        15 => 11, // SubLink
        17 => 12, // Aggref
        29 => 13, // WindowFunc
        11 => 14, // NullTest
        39 => 15, // NullIfExpr
        30 => 16, // CaseExpr
        18 => 17, // CoalesceExpr
        44 => 18, // MinMaxExpr
        40 => 19, // RowCompareExpr
        45 => 20, // JsonExpr
        14 => 24, // ScalarArrayOpExpr
        33 => 25, // CoerceViaIO
        38 => 26, // DistinctExpr
        46 => 28, // ArrayExpr
        13 => 29, // BooleanTest
        34 => 30, // CoerceToDomain
        22 => 31, // GroupingFunc
        41 => 32, // SQLValueFunction
        1 => 33,  // Query
        2 => 34,  // RangeTblRef
        5 => 35,  // SetOperationStmt
        52 => 36, // IntList
        53 => 37, // OidList
        54 => 38, // XidList
        55 => 39, // Integer
        56 => 40, // Float
        43 => 41, // String
        57 => 42, // Boolean
        64 => 43, // BitString
        _ => 27,
    })
}

pub(crate) fn jpg4_ap(op: u32, a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    if op >= 500 {
        return complex::jpg_complex(op, a, b, c, inp);
    }
    if op >= 120 {
        return ext::jpg_ext(op, a, b, c, inp);
    }
    if (30..=98).contains(&op) {
        return structs::jpg_structs(op, a, b, c, inp);
    }
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut ap = SiftApArgs::default();
    let mut out = [0u64; 4];
    match op {
        1 => {
            out[0] = match c {
                0 => list_q(0, u2p(a), 0, ptr::null_mut(), 0),
                1 => list_q(1, u2p(a), b as i64, ptr::null_mut(), 0),
                2 => list_q(3, u2p(a), b as i64, ptr::null_mut(), 0),
                _ => list_q(2, u2p(a), b as i64, ptr::null_mut(), 0),
            };
        }
        2 => {
            out[0] = match c {
                0 => p2u(ap_host::list_op(0, u2p(a), u2p(b), 0, 0)?.p[0]),
                1 => p2u(ap_host::list_op(1, u2p(a), ptr::null_mut(), b as i64, 0)?.p[0]),
                2 => p2u(ap_host::list_op(2, u2p(a), ptr::null_mut(), 0, b)?.p[0]),
                _ => p2u(ap_host::list_op(18, u2p(a), u2p(b), 0, 0)?.p[0]),
            };
        }
        3 => {
            out[0] = match c {
                0 => p2u(ap_host::list_op(16, u2p(a), u2p(b), 0, 0)?.p[0]),
                1 => p2u(ap_host::list_op(17, u2p(a), u2p(b), 0, 0)?.p[0]),
                2 => p2u(ap_host::list_op(15, u2p(a), u2p(b), 0, 0)?.p[0]),
                3 => p2u(ap_host::list_op(12, u2p(a), ptr::null_mut(), 0, 0)?.p[0]),
                _ => p2u(ap_host::list_op(13, u2p(a), ptr::null_mut(), b as i64, 0)?.p[0]),
            };
        }
        4 => {
            out[0] = match c {
                0 => list_q(6, u2p(a), 0, u2p(b), 0),
                1 => list_q(8, u2p(a), 0, ptr::null_mut(), b),
                _ => ap_host::list_op(30, u2p(a), u2p(b), 0, 0)?.u[0],
            };
        }
        5 => {
            out[0] = match c {
                0 => p2u(bms_op(1, u2p(a), ptr::null_mut(), b as i64, 0)?),
                1 => p2u(bms_op(2, u2p(a), ptr::null_mut(), b as i64, 0)?),
                2 => p2u(bms_op(10, u2p(a), ptr::null_mut(), 0, 0)?),
                3 => p2u(bms_op(4, u2p(a), u2p(b), 0, 0)?),
                4 => p2u(bms_op(6, u2p(a), u2p(b), 0, 0)?),
                5 => p2u(bms_op(5, u2p(a), u2p(b), 0, 0)?),
                _ => p2u(bms_op(0, ptr::null_mut(), ptr::null_mut(), a as i64, 0)?),
            };
        }
        6 => {
            out[0] = match c {
                0 => bms_q(8, u2p(a), u2p(b), 0),
                1 => bms_q(7, u2p(a), u2p(b), 0),
                2 => bms_q(6, u2p(a), u2p(b), 0),
                3 => bms_q(2, u2p(a), ptr::null(), b as i64),
                _ => bms_q(1, u2p(a), ptr::null(), 0),
            };
        }
        7 => {
            if c == 1 {
                bms_op(11, u2p(a), ptr::null_mut(), 0, 0)?;
            } else {
                ap_host::list_op(28, u2p(a), ptr::null_mut(), 0, 0)?;
            }
        }
        10 => out[0] = jpg_node_tag(u2p(a))?,
        11 => {
            out[0] = match c {
                0 => ap_host::ast_op(0, u2p(a), u2p(b), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
                1 => {
                    p2u(
                        ap_host::ast_op(20, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                            .p[0],
                    )
                }
                2 => {
                    ap.u[0] = 3;
                    ap.i[0] = 9;
                    ap.p[0] = u2p(a);
                    ap_op(202, &mut ap)?;
                    p2u(ap.p[0])
                }
                3 => p2u(ap_host::ast_op(22, u2p(b), u2p(a), ptr::null_mut(), 0, 0, 0, 0)?.p[0]),
                4 => {
                    p2u(
                        ap_host::ast_op(23, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                            .p[0],
                    )
                }
                5 => {
                    p2u(
                        ap_host::ast_op(24, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                            .p[0],
                    )
                }
                _ => p2u(ap_host::ast_op(
                    54,
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    u64::from(b != 0),
                    0,
                    0,
                    0,
                )?
                .p[0]),
            };
        }
        12 => {
            let sub = match c {
                0 => 13,
                1 => 12,
                2 => 6,
                3 => 4,
                4 => 8,
                5 => 9,
                _ => 11,
            };
            out[0] =
                ap_host::ast_op(sub, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0];
        }
        13 => {
            out[0] = if c == 0 {
                p2u(ap_host::ast_op(43, u2p(b), u2p(a), ptr::null_mut(), 0, 0, 0, 0)?.p[0])
            } else {
                p2u(
                    ap_host::ast_op(45, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 16, 0)?.p
                        [0],
                )
            };
        }
        14 => match c {
            0 => {
                ap.u[0] = 6;
                ap.u[1] = a;
                ap.i[0] = -1;
                ap.u[2] = b;
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            1 => {
                ap.u[0] = 2;
                ap.u[1] = a;
                ap.i[0] = -1;
                ap.u[2] = b;
                ap.i[1] = g(0) as i64;
                ap.u[3] = g(1);
                ap.u[4] = u64::from(g(2) != 0);
                ap.u[5] = u64::from(g(3) != 0);
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            2 => {
                if b == 1 {
                    ap.u[0] = 28;
                    ap.u[2] = u64::from(a != 0);
                    ap_op(200, &mut ap)?;
                    out[0] = p2u(ap.p[0]);
                } else {
                    ap.u[0] = 13;
                    ap.i[0] = a as i64;
                    out[0] = p2u(make_node_op(&mut ap)?);
                }
            }
            _ => {
                ap.u[0] = 3;
                ap.p[0] = u2p(a);
                ap.i[0] = if b == 1 { 3 } else { 1 };
                out[0] = ap_q(11, &mut ap);
            }
        },
        15 => {
            out[0] = match c {
                0 => fd_get(u2p(a), FD_OPEXPR_ARGS),
                1 => u64::from(fd_get(u2p(a), FD_SQLVALUEFUNCTION_OP) == 2), // SVFOP_CURRENT_TIMESTAMP
                2 => fd_get(u2p(a), FD_RELABELTYPE_ARG),
                3 => fd_get(u2p(a), FD_COERCEVIAIO_ARG),
                4 => fd_get(u2p(a), FD_BOOLEANTEST_ARG),
                5 => fd_get(u2p(a), FD_SUBPLAN_PLAN_ID),
                _ => {
                    if ap_host::ast_op(3, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u
                        [0]
                        != 0
                    {
                        p2u(ap_host::ast_op(
                            39,
                            u2p(a),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            0,
                            0,
                            0,
                            0,
                        )?
                        .p[0])
                    } else if node_tags(u2p(a), false).1 == 14 {
                        let args = u2p(fd_get(u2p(a), FD_SCALARARRAYOPEXPR_ARGS));
                        list_q(1, args, 0, ptr::null_mut(), 0)
                    } else {
                        fd_get(u2p(a), FD_BOOLEXPR_ARGS)
                    }
                }
            };
        }
        16 => match c {
            0 => {
                out[0] =
                    p2u(
                        ap_host::ast_op(25, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                            .p[0],
                    )
            }
            1 => {
                let l1 = ap_host::list_op(5, u2p(a), ptr::null_mut(), 0, 0)?.p[0];
                ap.u[0] = 7;
                ap.i[0] = 2; // NOT_EXPR
                ap.p[0] = l1;
                ap.i[1] = -1;
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            2 => {
                ap.u[0] = 8;
                ap.p[0] = u2p(a);
                ap.i[0] = b as i64;
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            3 => {
                ap.u[0] = 30;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(200, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            _ => {
                let mut da = SiftApArgs::default();
                da.u[0] = 10;
                da.p[0] = u2p(g(2));
                ap_op(106, &mut da)?;
                let mut ca = SiftApArgs::default();
                ca.u[0] = 2;
                ca.u[1] = 25; // TEXTOID
                ca.i[0] = -1;
                ca.u[2] = 100; // DEFAULT_COLLATION_OID
                ca.i[1] = -1;
                ca.u[3] = da.u[0];
                let tc = make_node_op(&mut ca)?;
                let mut la = SiftApArgs::default();
                la.u[0] = 7;
                la.p[0] = u2p(g(0));
                la.p[1] = u2p(g(1));
                la.p[2] = tc;
                ap_op(1, &mut la)?;
                ap.u[0] = 4;
                ap.u[1] = a;
                ap.u[2] = b;
                ap.p[0] = la.p[0];
                ap.u[4] = 100; // DEFAULT_COLLATION_OID
                ap.i[0] = 0;
                out[0] = p2u(make_node_op(&mut ap)?);
            }
        },
        17 => {
            if c == 0 {
                ap.u[0] = 5;
                ap.p[0] = u2p(a);
                ap.p[1] = join_cb(14)?;
                ap.p[2] = u2p(b);
                ap_op(5, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            } else if c == 1 || c == 2 {
                ap.u[0] = 6;
                ap.u[1] = u64::from(c == 2);
                ap.p[0] = u2p(a);
                ap.p[1] = join_cb(15)?;
                ap.p[2] = u2p(b);
                ap_op(5, &mut ap)?;
                out[0] = ap.u[0];
            } else {
                // sift_agg_short_mutator(n, jpg_expr_mutate_cb, b, in[0], in[1])
                let cb = join_cb(14)?;
                let mut a5 = [a, p2u(cb), b, g(0), g(1)];
                out[0] = ext::call_short_mutator(&mut a5)?;
            }
        }
        18 => match c {
            0 => {
                ap.u[0] = 10;
                ap.u[1] = a;
                ap.u[2] = b;
                ap.u[3] = g(0);
                ap.i[0] = g(1) as i64;
                ap_op(102, &mut ap)?;
                out[0] = ap.u[0];
            }
            1 => {
                ap.u[0] = 8;
                ap.u[1] = a;
                ap.u[2] = b;
                ap_op(102, &mut ap)?;
                out[0] = ap.u[0];
            }
            2 => {
                ap.u[0] = 1;
                ap.u[1] = a;
                ap.i[0] = 0x800; // TYPECACHE_RANGE_INFO
                ap_op(103, &mut ap)?;
                out[0] = u64::from(!ap.p[1].is_null());
            }
            3 => {
                ap.u[0] = 0;
                ap.u[1] = a;
                ap_op(108, &mut ap)?;
                out[0] = ap.u[0];
            }
            4 => {
                ap.u[0] = 14;
                ap.u[1] = a;
                ap.u[2] = b;
                ap.u[3] = g(0);
                ap.u[4] = g(1);
                ap_op(106, &mut ap)?;
                out[0] = ap.u[0];
            }
            5 => {
                // DatumGetRangeTypeP: detoast packed? Wait: range datum is varlena, detoast via op 108 or direct!
                out[0] = ext::detoast_range_datum(a)?;
            }
            6 => {
                ap.u[0] = 3;
                ap.i[0] = 10;
                ap.u[1] = a;
                ap_op(202, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            _ => {
                ap.u[0] = 3;
                ap.i[0] = 8;
                ap.u[1] = a;
                ap_op(202, &mut ap)?;
                out[0] = ap.u[0];
            }
        },
        19 => {
            out[0] = match c {
                0 => p2u(ap_host::ast_op(
                    50,
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    b as i64,
                    0,
                )?
                .p[0]),
                1 => fd_get(u2p(a), FD_RANGETBLREF_RTINDEX),
                2 => fd_get(u2p(a), FD_RANGETBLFUNCTION_FUNCEXPR),
                _ => fd_get(u2p(a), FD_EQUIVALENCECLASS_EC_RELIDS),
            };
        }
        20 => match c {
            0 => {
                ap.u[0] = 0;
                ap.p[0] = u2p(a);
                ap.i[0] = b as i64;
                ap_op(201, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                ap.u[0] = 1;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(201, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            _ => {
                ap.u[0] = 31;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.p[2] = u2p(g(0));
                ap_op(200, &mut ap)?;
                out[0] = ap.u[0];
            }
        },
        21 => out[0] = structs::path_whole_sub(u2p(a), b)?,
        22 => match c {
            0 => {
                ap.u[0] = 32;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.i[0] = g(0) as i64;
                ap_op(200, &mut ap)?;
                out[0] = ap.u[0];
            }
            1 => {
                ap.u[0] = 55;
                ap.p[0] = u2p(b);
                ap.p[1] = u2p(a);
                ap.p[2] = u2p(g(0));
                ap.p[3] = u2p(g(1));
                ap_op(4, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            2 => out[0] = fd_get(u2p(a), FD_PATHKEY_PK_ECLASS),
            _ => {
                ap.u[0] = 5;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(201, &mut ap)?;
                out[0] = ap.u[0];
            }
        },
        23 => {
            if c == 0 {
                ap.u[0] = 3;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(200, &mut ap)?;
            } else {
                ap.u[0] = 34;
                ap.u[1] = u64::from(c != 1);
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.d[0] = f64::from_bits(g(0));
                ap_op(200, &mut ap)?;
            }
            out[0] = ap.i[0] as u64;
        }
        24 => {
            match c {
                0 => {
                    ap.u[0] = 0;
                    ap.p[0] = u2p(a);
                    ap.p[1] = u2p(b);
                    ap_op(105, &mut ap)?;
                }
                1 => {
                    ap.u[0] = 3;
                    ap.p[0] = u2p(a);
                    ap.p[1] = u2p(b);
                    ap.d[0] = f64::from_bits(g(0));
                    ap_op(105, &mut ap)?;
                }
                _ => {
                    ap.u[0] = 2;
                    ap.d[0] = f64::from_bits(a);
                    ap_op(105, &mut ap)?;
                }
            }
            out[0] = ap.d[0].to_bits();
        }
        25 => match c {
            0 => {
                ap.u[0] = 4;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.p[2] = u2p(g(0));
                ap.p[3] = u2p(g(1));
                ap.d[0] = -1.0;
                ap_op(200, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(a);
                ap_op(200, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            2 => {
                ap.u[0] = 6;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.p[2] = u2p(g(0));
                ap.p[3] = u2p(g(1));
                ap_op(200, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            3 => {
                ap.u[0] = 33;
                ap.p[0] = u2p(a);
                ap_op(200, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            4 => {
                out[0] = if a != 0 {
                    fd_get(u2p(a), FD_GROUPPATHEXTRADATA_HAVINGQUAL)
                } else {
                    0
                }
            }
            _ => out[0] = fd_get(u2p(a), FD_PATHTARGET_EXPRS),
        },
        100 => match c {
            0 => {
                ap.u[0] = 0;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.i[0] = g(0) as i64;
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                ap.u[0] = 31;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            2 => {
                ap.u[0] = 4;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            3 => {
                ap.u[0] = 5;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            4 => {
                ap.i[0] = 6;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(403, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            5 => {
                ap.i[0] = 8;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(403, &mut ap)?;
                out[0] = ap.u[0];
            }
            _ => {
                ap.u[0] = 13;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
        },
        101 => match c {
            0 => {
                ap.u[0] = 26;
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                ap.u[0] = 28;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            2 => out[0] = fd_get(u2p(a), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY),
            3 => {
                ap.u[0] = 13;
                ap_op(406, &mut ap)?;
                out[0] = ap.u[0];
            }
            _ => {
                ap.u[0] = 6;
                ap.p[0] = u2p(a);
                ap.p[1] = join_cb(16)?;
                ap.p[2] = u2p(b);
                ap_op(406, &mut ap)?;
                out[0] = ap.u[0];
            }
        },
        102 => match c {
            0 => {
                ap.u[0] = 19;
                ap.p[0] = u2p(a);
                ap.i[0] = i64::from(b == 1);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            2 => {
                ap.u[0] = 21;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            _ => {
                ap.u[0] = 23;
                ap.i[0] = a as i64;
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
        },
        103 => match c {
            0 => {
                ap.u[0] = 1;
                ap.u[1] = a;
                ap.i[0] = i64::from(b != 0);
                ap.i[1] = g(0) as i64;
                ap_op(106, &mut ap)?;
                out[0] = ap.u[0];
            }
            1 => {
                ap.u[0] = 2;
                ap.p[0] = u2p(a);
                ap.i[0] = b as i64;
                ap.u[1] = g(0);
                ap.i[1] = g(1) as i64;
                ap.u[2] = u64::from(g(2) != 0) | ((g(3) & 0xFF) << 8);
                ap_op(107, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            2 => {
                if a != 0 {
                    out[0] = p2u(mem_op(
                        6,
                        u2p(a),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                    )?);
                } else {
                    ap_q(10, &mut ap);
                    out[0] = p2u(ap.p[0]);
                }
            }
            3 => {
                if g(0) == 1 {
                    ap.u[0] = 8;
                    ap.p[0] = u2p(a);
                    ap.p[1] = u2p(b);
                    ap_op(406, &mut ap)?;
                    out[0] = p2u(ap.p[0]);
                } else {
                    out[0] = p2u(mem_op(13, u2p(a), u2p(b), ptr::null_mut(), 0, 0, 0)?);
                }
            }
            4 => {
                out[0] = p2u(mem_op(
                    9,
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    b,
                    g(0),
                    4,
                )?)
            } // MCXT_ALLOC_ZERO = 4
            5 => {
                out[0] = p2u(mem_op(
                    if a != 0 { 8 } else { 1 },
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    b,
                    0,
                    0,
                )?)
            }
            6 => {
                out[0] = if a != 0 {
                    p2u(mem_op(
                        2,
                        u2p(a),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        b,
                        0,
                        0,
                    )?)
                } else {
                    p2u(mem_op(
                        7,
                        u2p(g(0)),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        b,
                        0,
                        0,
                    )?)
                }
            }
            _ => {
                out[0] = p2u(mem_op(
                    4,
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?)
            }
        },
        104 => match c {
            0 => {
                ap.u[0] = if b == 1 { 20 } else { 18 };
                ap.u[1] = a;
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                ap.u[0] = 8;
                ap.u[1] = a;
                ap_op(103, &mut ap)?;
                out[0] = ap.u[0];
            }
            2 => {
                ap.u[0] = 3;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(406, &mut ap)?;
                out[0] = ap.u[0];
            }
            _ => out[0] = fd_get(u2p(a), FD_EXPLAINSTATE_ANALYZE),
        },
        105 => match c {
            0 => {
                ap_host::ast_op(31, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?;
            }
            1 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(200, &mut ap)?;
            }
            2 => {
                ap.u[0] = 13;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(200, &mut ap)?;
            }
            3 => {
                ap.u[0] = 0;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(200, &mut ap)?;
            }
            _ => {
                ap.u[0] = 1;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(200, &mut ap)?;
            }
        },
        106 => match c {
            0 => {
                ap.u[0] = 1;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
            }
            1 => {
                ap.u[0] = 27;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
            }
            2 => {
                ap.u[0] = 29;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
            }
            3 => fd_set(u2p(a), FD_EXPRCONTEXT_ECXT_SCANTUPLE, b),
            4 => fd_set(u2p(a), FD_EXPRCONTEXT_ECXT_OUTERTUPLE, b),
            5 => fd_set(u2p(a), FD_EXPRCONTEXT_ECXT_INNERTUPLE, b),
            _ => {
                ap.u[0] = 8;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.i[0] = g(0) as i64;
                ap_op(404, &mut ap)?;
            }
        },
        107 => match c {
            0 => {
                ap.u[0] = 20;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
            }
            1 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
            }
            2 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(404, &mut ap)?;
            }
            3 => {
                ap.u[0] = 22;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(404, &mut ap)?;
            }
            4 => {
                ap.u[0] = 24;
                ap.p[0] = u2p(a);
                ap.i[0] = b as i64;
                ap.u[1] = g(0);
                ap_op(404, &mut ap)?;
            }
            5 => {
                ap.u[0] = 25;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
            }
            _ => {
                mem_op(3, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
        },
        108 => match c {
            0 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a);
                ap.i[0] = i64::from(b != 0);
                ap_op(103, &mut ap)?;
            }
            1 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a);
                ap.i[0] = i64::from(b != 0);
                ap_op(103, &mut ap)?;
            }
            2 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(a);
                ap.i[0] = i64::from(b != 0);
                ap_op(103, &mut ap)?;
            }
            3 => {
                ap.u[0] = 1;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap_op(406, &mut ap)?;
            }
            4 => {
                ap.u[0] = 2;
                ap.p[0] = u2p(a);
                ap_op(406, &mut ap)?;
            }
            _ => {
                ap.u[0] = 4;
                ap.p[0] = u2p(a);
                ap_op(406, &mut ap)?;
            }
        },
        109 => {
            if c == 0 {
                ap.u[0] = 20;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.p[2] = u2p(g(0));
                ap_op(201, &mut ap)?;
            } else {
                ap.u[0] = 7;
                ap.i[0] = c as i64;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.p[2] = inp.as_ptr().cast_mut().cast();
                ap_op(406, &mut ap)?;
            }
        }
        110 => {
            if c == 0 {
                fd_set(u2p(a), FD_CASEWHEN_RESULT, b);
            } else {
                let args = u2p(fd_get(u2p(a), FD_SCALARARRAYOPEXPR_ARGS));
                list_q(4, args, 1, u2p(b), 0);
            }
        }
        _ => {}
    }
    Ok(out)
}
