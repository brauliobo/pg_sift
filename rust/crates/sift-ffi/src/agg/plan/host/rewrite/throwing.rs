//! Throwing `pg_try` backend for `agg::plan::host::rewrite`.

#![cfg(feature = "host-pg")]

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, bms_op, bms_q, fd_set_batch, list_q, make_node_op, mem_op,
};
use crate::agg::plan::host::fields::*;

use super::u2p;

/// Sets `NodeTag(p) = T_DistinctExpr` without needing a separate C op.
pub(crate) fn set_distinct_tag(p: *mut c_void) {
    static TAG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let t = *TAG.get_or_init(|| {
        // Construct a throwaway DistinctExpr tag by reading T_DistinctExpr from a dummy op?
        // Actually read T_DistinctExpr via `ap_q(10, sub=6)` or `NodeSetTag`: let's read from ap_q(7)
        // Wait: `ap_q(10, sub=6)` returns `(T_DistinctExpr, T_CustomScan)` in 1 line of C!
        let mut a = SiftApArgs::default();
        a.u[0] = 6;
        ap_host::ap_q(10, &mut a) as u32
    });
    // SAFETY: `p` is a valid PG `Node *` whose first field is `NodeTag` (`u32`).
    unsafe { *p.cast::<u32>() = t };
}

/// Initializes `CustomPath` (`pathtype = T_CustomScan`, `methods = c`, `custom_paths = d`).
pub(crate) fn set_custom_path_init(p: *mut c_void, methods: u64, custom_paths: u64) {
    static TAG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let t = *TAG.get_or_init(|| {
        let mut a = SiftApArgs::default();
        a.u[0] = 6;
        ap_host::ap_q(10, &mut a);
        a.u[1] as u32
    });
    fd_set_batch(
        p,
        [
            (FD_PATH_PATHTYPE, u64::from(t)),
            (FD_CUSTOMPATH_METHODS, methods),
            (FD_CUSTOMPATH_CUSTOM_PATHS, custom_paths),
        ],
    );
}

pub(crate) fn pg_try(op: u32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| args.get(i).copied().unwrap_or(0);
    let mut a = SiftApArgs::default();
    let mut out = [0u64; 4];
    match op {
        1 => {
            let l = u2p(g(0));
            let b = g(1);
            let c = g(2);
            match g(3) as i32 {
                0 => out[0] = list_q(0, l, 0, ptr::null_mut(), 0),
                1 => out[0] = list_q(1, l, b as i64, ptr::null_mut(), 0),
                2 => out[0] = list_q(2, l, b as i64, ptr::null_mut(), 0),
                3 => out[0] = list_q(3, l, b as i64, ptr::null_mut(), 0),
                4 => out[0] = ap_host::list_op(30, l, u2p(b), 0, 0)?.u[0],
                5 => out[0] = list_q(7, l, b as i64, ptr::null_mut(), 0),
                6 => out[0] = list_q(6, l, 0, u2p(b), 0),
                7 => out[0] = ap_host::list_op(0, l, u2p(b), 0, 0)?.p[0] as usize as u64,
                11 => out[0] = ap_host::list_op(15, l, u2p(b), 0, 0)?.p[0] as usize as u64,
                12 => out[0] = ap_host::list_op(12, l, ptr::null_mut(), 0, 0)?.p[0] as usize as u64,
                14 => {
                    out[0] =
                        ap_host::list_op(14, l, ptr::null_mut(), b as i64, 0)?.p[0] as usize as u64
                }
                17 => {
                    ap_host::list_op(28, l, ptr::null_mut(), 0, 0)?;
                }
                18 => {
                    list_q(4, l, b as i64, u2p(c), 0);
                }
                20 => out[0] = ap_host::list_op(5, l, ptr::null_mut(), 0, 0)?.p[0] as usize as u64,
                21 => out[0] = ap_host::list_op(6, l, u2p(b), 0, 0)?.p[0] as usize as u64,
                22 => {
                    a.u[0] = 7;
                    a.p[0] = l;
                    a.p[1] = u2p(b);
                    a.p[2] = u2p(c);
                    ap_op(1, &mut a)?;
                    out[0] = a.p[0] as usize as u64;
                }
                _ => {}
            }
        }
        2 => {
            let p0 = u2p(g(0));
            let p1 = u2p(g(1));
            out[0] = match g(3) {
                0 => ap_host::list_op(3, p1, p0, 0, 0)?.p[0] as usize as u64,
                1 => ap_host::list_op(1, p0, ptr::null_mut(), g(1) as i64, 0)?.p[0] as usize as u64,
                2 => ap_host::list_op(2, p0, ptr::null_mut(), 0, g(1))?.p[0] as usize as u64,
                3 => {
                    ap_host::list_op(11, ptr::null_mut(), ptr::null_mut(), 0, g(0))?.p[0] as usize
                        as u64
                }
                4 => {
                    ap_host::list_op(10, ptr::null_mut(), ptr::null_mut(), g(0) as i64, 0)?.p[0]
                        as usize as u64
                }
                5 => ap_host::list_op(16, p0, p1, 0, 0)?.p[0] as usize as u64,
                6 => {
                    ap_host::list_op(13, p0, ptr::null_mut(), g(1) as i64, 0)?.p[0] as usize as u64
                }
                7 => ap_host::list_op(23, p0, ptr::null_mut(), 0, 0)?.p[0] as usize as u64,
                8 => ap_host::list_op(24, p0, ptr::null_mut(), 0, 0)?.p[0] as usize as u64,
                9 => ap_host::list_op(22, p0, p1, 0, 0)?.p[0] as usize as u64,
                10 => ap_host::list_op(21, p0, u2p(g(2)), g(1) as i64, 0)?.p[0] as usize as u64,
                11 => ap_host::list_op(26, p0, p1, 0, 0)?.p[0] as usize as u64,
                12 => list_q(8, p0, 0, ptr::null_mut(), g(1)),
                13 => ap_host::list_op(19, p0, ptr::null_mut(), 0, g(1))?.p[0] as usize as u64,
                14 => {
                    ap_host::list_op(29, p0, ptr::null_mut(), 0, 0)?;
                    0
                }
                _ => {
                    ap_host::list_op(31, p0, ptr::null_mut(), 0, 0)?;
                    0
                }
            };
        }
        18 => {
            let p0 = u2p(g(0));
            let p1 = u2p(g(1));
            out[0] = match g(2) {
                0 => bms_q(0, p0, ptr::null(), 0),
                1 => bms_q(9, p0, ptr::null(), 0),
                2 => bms_q(4, p0, ptr::null(), 0),
                3 => bms_q(2, p0, ptr::null(), g(1) as i64),
                4 => bms_q(6, p0, p1, 0),
                5 => bms_q(7, p0, p1, 0),
                6 => bms_q(3, p0, ptr::null(), g(1) as i64),
                7 => bms_op(0, ptr::null_mut(), ptr::null_mut(), g(0) as i64, 0)? as usize as u64,
                8 => bms_op(10, p0, ptr::null_mut(), 0, 0)? as usize as u64,
                9 => bms_op(4, p0, p1, 0, 0)? as usize as u64,
                10 => bms_op(1, p0, ptr::null_mut(), g(1) as i64, 0)? as usize as u64,
                _ => {
                    bms_op(11, p0, ptr::null_mut(), 0, 0)?;
                    0
                }
            };
        }
        19 => {
            out[0] = match g(0) {
                0 => mem_op(
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    g(1),
                    0,
                    0,
                )? as usize as u64,
                1 => mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    g(1),
                    0,
                    0,
                )? as usize as u64,
                2 => {
                    mem_op(3, u2p(g(1)), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    0
                }
                3 => {
                    mem_op(4, u2p(g(1)), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)? as usize as u64
                }
                _ => mem_op(2, u2p(g(1)), ptr::null_mut(), ptr::null_mut(), g(2), 0, 0)? as usize
                    as u64,
            };
        }
        20 => {
            out[0] = match g(0) {
                0 => {
                    mem_op(6, u2p(g(1)), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)? as usize as u64
                }
                1 => {
                    mem_op(11, u2p(g(1)), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    0
                }
                2 => {
                    mem_op(10, u2p(g(1)), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    0
                }
                _ => mem_op(13, u2p(g(1)), u2p(g(2)), ptr::null_mut(), 0, 0, 0)? as usize as u64,
            };
        }
        21 => {
            a.u[0] = 0;
            a.u[1] = g(0);
            a.p[0] = u2p(g(1));
            out[0] = make_node_op(&mut a)? as usize as u64;
        }
        22 => {
            a.u[0] = 1;
            a.u[1] = g(0);
            a.i[0] = g(1) as i64;
            a.u[2] = g(2);
            a.i[1] = g(3) as i64;
            a.u[3] = g(4);
            a.u[4] = g(5);
            out[0] = make_node_op(&mut a)? as usize as u64;
        }
        24 => {
            a.u[0] = 2;
            a.u[1] = g(0);
            a.i[0] = g(1) as i64;
            a.u[2] = g(2);
            a.i[1] = g(3) as i64;
            a.u[3] = g(4);
            a.u[4] = u64::from(g(5) != 0);
            a.u[5] = u64::from(g(6) != 0);
            out[0] = make_node_op(&mut a)? as usize as u64;
        }
        27 => {
            a.u[0] = 3;
            a.u[1] = g(0);
            a.u[2] = g(1);
            a.p[0] = u2p(g(2));
            a.p[1] = u2p(g(3));
            a.u[4] = g(4);
            out[0] = make_node_op(&mut a)? as usize as u64;
        }
        28 => {
            match g(4) {
                0 => {
                    a.u[0] = 4;
                    a.u[1] = g(0);
                    a.u[2] = g(1);
                    a.p[0] = u2p(g(2));
                    a.i[0] = 0; // COERCE_EXPLICIT_CALL
                }
                1 => {
                    a.u[0] = 7;
                    a.i[0] = if g(0) == 0 {
                        0
                    } else if g(0) == 1 {
                        1
                    } else {
                        2
                    };
                    a.p[0] = u2p(g(1));
                    a.i[1] = -1;
                }
                2 => {
                    a.u[0] = 8;
                    a.p[0] = u2p(g(0));
                    a.i[0] = g(1) as i64;
                    a.p[1] = u2p(g(2));
                    a.i[1] = i64::from(g(3) != 0);
                }
                3 => {
                    a.u[0] = 5;
                    a.u[1] = u64::from(g(0) != 0);
                    a.u[2] = u64::from(g(1) != 0);
                }
                4 => {
                    a.u[0] = 6;
                    a.u[1] = g(0);
                    a.i[0] = g(1) as i64;
                    a.u[2] = g(2);
                }
                5 => {
                    a.u[0] = 9;
                    a.u[1] = g(0);
                    a.p[0] = u2p(g(1));
                }
                6 => {
                    a.u[0] = 14;
                    a.p[0] = u2p(g(0));
                    a.p[1] = u2p(g(1));
                }
                7 => {
                    a.u[0] = 11;
                    a.p[0] = u2p(g(0));
                    a.p[1] = u2p(g(1));
                }
                _ => {
                    a.u[0] = 12;
                    a.p[0] = u2p(g(0));
                }
            }
            out[0] = make_node_op(&mut a)? as usize as u64;
        }
        34 => {
            let p0 = u2p(g(0));
            let p1 = u2p(g(1));
            match g(2) {
                0 => {
                    out[0] = ap_host::ast_op(25, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                        .p[0] as usize as u64
                }
                1 => {
                    out[0] = ap_host::ast_op(26, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                        .p[0] as usize as u64
                }
                2 => {
                    out[0] = ap_host::ast_op(27, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                        .p[0] as usize as u64
                }
                3 => {
                    out[0] = ap_host::ast_op(38, p0, p1, ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize
                        as u64
                }
                4 => {
                    out[0] = ap_host::ast_op(23, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                        .p[0] as usize as u64
                }
                5 => {
                    out[0] = ap_host::ast_op(24, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?
                        .p[0] as usize as u64
                }
                _ => {
                    if ap_host::ast_op(3, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0]
                        != 0
                    {
                        out[0] = 1;
                        out[1] = ap_host::ast_op(
                            39,
                            p0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            0,
                            0,
                            0,
                            0,
                        )?
                        .p[0] as usize as u64;
                    }
                }
            }
        }
        41 => {
            let p0 = u2p(g(0));
            let p1 = u2p(g(1));
            out[0] = match g(2) {
                0 => ap_host::ast_op(0, p0, p1, ptr::null_mut(), 0, 0, 0, 0)?.u[0],
                1 => {
                    ap_host::ast_op(20, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                        as usize as u64
                }
                2 => {
                    ap_host::ast_op(21, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                        as usize as u64
                }
                3 => ap_host::ast_op(22, p1, p0, ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize as u64,
                4 => {
                    ap_host::ast_op(31, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?;
                    0
                }
                _ => {
                    ap_host::ast_op(41, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                        as usize as u64
                }
            };
        }
        43 => {
            a.u[0] = 53;
            a.p[0] = u2p(g(0));
            a.u[1] = g(1);
            a.u[2] = g(2);
            a.i[0] = g(3) as i64;
            a.u[3] = g(4);
            ap_op(4, &mut a)?;
            out[0] = a.p[0] as usize as u64;
        }
        47 => {
            if g(4) == 0 {
                ap_host::ast_op(
                    29,
                    u2p(g(0)),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    g(1) as i64,
                    g(2) as i64,
                )?;
            } else {
                ap_host::ast_op(
                    28,
                    u2p(g(0)),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    g(1),
                    g(2),
                    g(3) as i64,
                    0,
                )?;
            }
        }
        49 => {
            a.u[0] = 2;
            a.p[0] = u2p(g(0));
            a.u[1] = g(1);
            a.i[0] = g(2) as i64;
            ap_op(5, &mut a)?;
            out[0] = a.p[0] as usize as u64;
        }
        50 => {
            a.u[0] = 1;
            a.p[0] = u2p(g(0));
            a.p[1] = u2p(g(1));
            a.u[1] = u64::from(g(3) != 0);
            a.u[2] = g(2);
            a.u[3] = 1;
            a.i[0] = g(4) as i64;
            ap_op(5, &mut a)?;
            out[0] = a.u[0];
        }
        51 => {
            let p0 = u2p(g(0));
            let p1 = u2p(g(1));
            out[0] = match g(3) {
                0 => {
                    ap_host::ast_op(
                        45,
                        p0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        g(1) as i64,
                        0,
                    )?
                    .p[0] as usize as u64
                }
                1 => {
                    if g(2) == u64::MAX {
                        ap_host::ast_op(43, p1, p0, ptr::null_mut(), 0, 0, 0, 0)?.p[0] as usize
                            as u64
                    } else {
                        ap_host::ast_op(44, p1, p0, ptr::null_mut(), 0, 0, g(2) as i64, 0)?.p[0]
                            as usize as u64
                    }
                }
                2 => {
                    ap_host::ast_op(47, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                        as usize as u64
                }
                _ => {
                    ap_host::ast_op(48, p0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                        as usize as u64
                }
            };
        }
        55 => {
            let sub = match g(1) {
                0 => 6,
                1 => 7,
                2 => 5,
                3 => 10,
                4 => 11,
                5 => 12,
                6 => 13,
                7 => 14,
                8 => 8,
                9 => 4,
                _ => 15,
            };
            out[0] = ap_host::ast_op(
                sub,
                u2p(g(0)),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                g(2) as i64,
                0,
            )?
            .u[0];
        }
        57 => {
            let k = g(3);
            if k == 3 {
                out[0] = ap_host::ast_op(
                    50,
                    u2p(g(0)),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    g(1) as i64,
                    0,
                )?
                .p[0] as usize as u64;
            } else if k == 8 {
                out[0] = ap_host::ast_op(51, u2p(g(0)), u2p(g(1)), ptr::null_mut(), 0, 0, 0, 0)?.p
                    [0] as usize as u64;
            } else {
                a.u[0] = match k {
                    0 => 12,
                    1 => 13,
                    2 => 14,
                    4 => 15,
                    5 => 16,
                    6 => 17,
                    7 => 19,
                    _ => 18,
                };
                a.p[0] = u2p(if k == 9 { g(1) } else { g(0) });
                a.p[1] = u2p(g(1));
                a.u[1] = if k == 9 { g(0) } else { g(1) };
                a.u[2] = 1;
                a.u[3] = 0;
                a.i[0] = g(2) as i64;
                ap_op(201, &mut a)?;
                out[0] = if k == 2 || k == 5 {
                    a.u[0]
                } else {
                    a.p[0] as usize as u64
                };
            }
        }
        _ => return crate::agg::plan::host::rewrite::catalog::pg_try_cat(op, args),
    }
    Ok(out)
}
