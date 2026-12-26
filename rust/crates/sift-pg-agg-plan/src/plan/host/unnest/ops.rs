use super::{p2u, u2p};
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{
    SiftApArgs, ap_op, ap_q, bms_op, bms_q, fd_get, fd_set, fd_set_batch, list_length, list_ptr,
    list_q, make_node_op,
};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, new_node, pack, scalar_op, unary_ast};
use crate::plan::unnest::host::SiftUnPgReq;
use core::ptr;
use sift_host::SiftError;

pub fn list_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    match op {
        1 => r.i64s[0] = list_length(r.p[0]) as i64,
        2 => r.p[0] = u2p(list_ptr(r.p[0], i64::from(r.i32s[0]))),
        3 => r.i64s[0] = list_q(2, r.p[0], i64::from(r.i32s[0]), ptr::null_mut(), 0) as i64,
        4 => r.i64s[0] = list_q(3, r.p[0], i64::from(r.i32s[0]), ptr::null_mut(), 0) as i64,
        5 => r.p[0] = u2p(list_q(5, r.p[0], i64::from(r.i32s[0]), ptr::null_mut(), 0)),
        6 => {
            list_q(4, r.p[0], i64::from(r.i32s[0]), r.p[1], 0);
        }
        7 => r.p[0] = ap_host::list_op(0, r.p[0], r.p[1], 0, 0)?.p[0],
        8 => r.p[0] = ap_host::list_op(1, r.p[0], ptr::null_mut(), i64::from(r.i32s[0]), 0)?.p[0],
        9 => r.p[0] = ap_host::list_op(2, r.p[0], ptr::null_mut(), 0, u64::from(r.u32s[0]))?.p[0],
        10 => r.p[0] = ap_host::list_op(5, r.p[0], ptr::null_mut(), 0, 0)?.p[0],
        11 => r.p[0] = ap_host::list_op(6, r.p[0], r.p[1], 0, 0)?.p[0],
        12 => {
            let mut a = SiftApArgs::default();
            host_op!(a, 1, u = [7], p = [r.p[0], r.p[1], r.p[2]])?;
            r.p[0] = a.p[0];
        }
        13 => r.p[0] = ap_host::list_op(12, r.p[0], ptr::null_mut(), 0, 0)?.p[0],
        14 => r.p[0] = ap_host::list_op(15, r.p[0], r.p[1], 0, 0)?.p[0],
        15 => r.p[0] = ap_host::list_op(16, r.p[0], r.p[1], 0, 0)?.p[0],
        16 => r.p[0] = ap_host::list_op(21, r.p[0], r.p[1], i64::from(r.i32s[0]), 0)?.p[0],
        17 => {
            ap_host::list_op(28, r.p[0], ptr::null_mut(), 0, 0)?;
        }
        18 => r.i64s[0] = ap_host::list_op(30, r.p[0], r.p[1], 0, 0)?.u[0] as i64,
        19 => r.i64s[0] = list_q(6, r.p[0], 0, r.p[1], 0) as i64,
        20 => r.i64s[0] = list_q(7, r.p[0], i64::from(r.i32s[0]), ptr::null_mut(), 0) as i64,
        21 => r.i64s[0] = bms_q(0, r.p[0], ptr::null(), 0) as i64,
        22 => r.i64s[0] = bms_q(2, r.p[0], ptr::null(), i64::from(r.i32s[0])) as i64,
        23 => r.i64s[0] = bms_q(6, r.p[0], r.p[1], 0) as i64,
        24 => r.i64s[0] = bms_q(7, r.p[0], r.p[1], 0) as i64,
        25 => r.i64s[0] = bms_q(8, r.p[0], r.p[1], 0) as i64,
        26 => r.i64s[0] = bms_q(1, r.p[0], ptr::null(), 0) as i64,
        27 => r.i64s[0] = bms_q(3, r.p[0], ptr::null(), i64::from(r.i32s[0])) as i64,
        28 => r.i64s[0] = bms_q(4, r.p[0], ptr::null(), 0) as i64,
        29 => r.p[0] = bms_op(0, ptr::null_mut(), ptr::null_mut(), i64::from(r.i32s[0]), 0)?,
        30 => r.p[0] = bms_op(1, r.p[0], ptr::null_mut(), i64::from(r.i32s[0]), 0)?,
        31 => r.p[0] = bms_op(2, r.p[0], ptr::null_mut(), i64::from(r.i32s[0]), 0)?,
        32 => {
            bms_op(11, r.p[0], ptr::null_mut(), 0, 0)?;
        }
        _ => {}
    }
    Ok(r)
}

fn ast_make_or_set(op: u32, r: &mut SiftUnPgReq) -> Result<(), SiftError> {
    let k = r.i32s[0];
    if op == 35 {
        let mut ma = SiftApArgs::default();
        match k {
            1 => {
                pack!(ma, u = [0, 19]);
                let sl = make_node_op(&mut ma)?;
                fd_set_batch(
                    sl,
                    [
                        (FD_SUBLINK_SUBLINKTYPE, 5), // ARRAY_SUBLINK
                        (FD_SUBLINK_SUBSELECT, p2u(r.p[1])),
                        (FD_SUBLINK_LOCATION, i64::from(r.i32s[1]) as u64),
                    ],
                );
                let mut sa_a = SiftApArgs::default();
                pack!(sa_a, u = [0, 18]);
                let sa = make_node_op(&mut sa_a)?;
                let oc = scalar_op(102, &[4, u64::from(r.u32s[0])])?;
                let opfunc = oc.u[0];
                let lhs = unary_ast(20, r.p[0], 0)?.p[0];
                let args = ap_host::list_op(6, lhs, sl, 0, 0)?.p[0];
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_OPNO, u64::from(r.u32s[0])),
                        (FD_SCALARARRAYOPEXPR_OPFUNCID, opfunc),
                        (FD_SCALARARRAYOPEXPR_USEOR, 1),
                        (FD_SCALARARRAYOPEXPR_INPUTCOLLID, u64::from(r.u32s[1])),
                    ],
                );
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_ARGS, p2u(args)),
                        (FD_SCALARARRAYOPEXPR_LOCATION, i64::from(r.i32s[1]) as u64),
                    ],
                );
                r.p[0] = sa;
            }
            2 => {
                let nt = new_node(
                    9,
                    [
                        (FD_NULLTEST_ARG, p2u(r.p[0])),
                        (FD_NULLTEST_NULLTESTTYPE, i64::from(r.i32s[1]) as u64),
                        (FD_NULLTEST_LOCATION, (-1i64) as u64),
                    ],
                )?;
                r.p[0] = nt;
            }
            3 => {
                let w = new_node(
                    12,
                    [
                        (FD_CASEWHEN_EXPR, p2u(r.p[0])),
                        (FD_CASEWHEN_RESULT, p2u(r.p[1])),
                    ],
                )?;
                let mut ca = SiftApArgs::default();
                pack!(ca, u[1] = [11]);
                let c = make_node_op(&mut ca)?;
                let wl = ap_host::list_op(5, w, ptr::null_mut(), 0, 0)?.p[0];
                fd_set_batch(
                    c,
                    [
                        (FD_CASEEXPR_CASETYPE, u64::from(r.u32s[0])),
                        (FD_CASEEXPR_ARGS, p2u(wl)),
                        (FD_CASEEXPR_DEFRESULT, p2u(r.p[2])),
                    ],
                );
                r.p[0] = c;
            }
            4 => {
                pack!(ma, u[1] = [3]);
                let rtr = make_node_op(&mut ma)?;
                fd_set(rtr, FD_RANGETBLREF_RTINDEX, u64::from(r.u32s[0]));
                r.p[0] = rtr;
            }
            5 => {
                pack!(ma, u[1] = [2]);
                let rte = make_node_op(&mut ma)?;
                fd_set_batch(
                    rte,
                    [
                        (FD_RANGETBLENTRY_RTEKIND, 1), // RTE_SUBQUERY
                        (FD_RANGETBLENTRY_ALIAS, p2u(r.p[0])),
                        (FD_RANGETBLENTRY_EREF, p2u(r.p[1])),
                        (FD_RANGETBLENTRY_LATERAL, 1),
                    ],
                );
                fd_set_batch(
                    rte,
                    [
                        (FD_RANGETBLENTRY_INFROMCL, 1),
                        (FD_RANGETBLENTRY_SUBQUERY, p2u(r.p[2])),
                    ],
                );
                r.p[0] = rte;
            }
            _ => {}
        }
        return Ok(());
    }
    match k {
        1 => {
            if (r.u32s[1] & 1) != 0 {
                fd_set(r.p[0], FD_VAR_VARNO, r.i32s[1] as u32 as u64);
            }
            if (r.u32s[1] & 2) != 0 {
                fd_set(r.p[0], FD_VAR_VARNOSYN, r.i32s[2] as u32 as u64);
            }
            if r.i32s[3] != 0 {
                let cur = fd_get(r.p[0], FD_VAR_VARLEVELSUP) as u32;
                fd_set(
                    r.p[0],
                    FD_VAR_VARLEVELSUP,
                    u64::from(cur.wrapping_add(r.i32s[3] as u32)),
                );
            }
            if r.i32s[4] == 1 {
                fd_set(r.p[0], FD_VAR_VARNULLINGRELS, 0);
            } else if r.i32s[4] == 2 {
                let cur = u2p(fd_get(r.p[0], FD_VAR_VARNULLINGRELS));
                let nw = bms_op(2, cur, ptr::null_mut(), i64::from(r.u32s[0] as i32), 0)?;
                fd_set(r.p[0], FD_VAR_VARNULLINGRELS, p2u(nw));
            }
        }
        2 => {
            if r.u32s[0] > 0 {
                let cur = u2p(fd_get(r.p[0], FD_PLACEHOLDERVAR_PHNULLINGRELS));
                let nw = bms_op(2, cur, ptr::null_mut(), i64::from(r.u32s[0] as i32), 0)?;
                fd_set(r.p[0], FD_PLACEHOLDERVAR_PHNULLINGRELS, p2u(nw));
            }
            if !r.p[1].is_null() {
                fd_set(r.p[0], FD_PLACEHOLDERVAR_PHEXPR, p2u(r.p[1]));
            }
        }
        3 => {
            if r.u32s[0] != 0 {
                fd_set(r.p[0], FD_OPEXPR_OPNO, u64::from(r.u32s[0]));
            }
            if r.u32s[1] != 0 {
                fd_set(r.p[0], FD_OPEXPR_OPFUNCID, u64::from(r.u32s[1]));
            }
            if !r.p[1].is_null() {
                fd_set(r.p[0], FD_OPEXPR_ARGS, p2u(r.p[1]));
            }
        }
        4 => {
            let args = u2p(fd_get(r.p[0], FD_SCALARARRAYOPEXPR_ARGS));
            list_q(4, args, 0, r.p[1], 0);
        }
        5 => fd_set(r.p[0], FD_BOOLEXPR_ARGS, p2u(r.p[1])),
        6 => fd_set(r.p[0], FD_NULLTEST_ARG, p2u(r.p[1])),
        7 => {
            fd_set(r.p[0], FD_AGGREF_AGGFILTER, p2u(r.p[1]));
            if !r.p[2].is_null() {
                let args = u2p(fd_get(r.p[0], FD_AGGREF_ARGS));
                let tle = u2p(list_ptr(args, 0));
                fd_set(tle, FD_TARGETENTRY_EXPR, p2u(r.p[2]));
            }
        }
        8 => {
            for (flag, field, value) in [
                (1, FD_QUERY_JOINTREE, p2u(r.p[1])),
                (2, FD_QUERY_HASSUBLINKS, u64::from(r.i32s[2] != 0)),
                (4, FD_QUERY_TARGETLIST, p2u(r.p[2])),
                (8, FD_QUERY_LIMITCOUNT, p2u(r.p[3])),
            ] {
                if r.i32s[1] & flag != 0 {
                    fd_set(r.p[0], field, value);
                }
            }
            if (r.i32s[1] & 16) != 0 {
                let jt = u2p(fd_get(r.p[0], FD_QUERY_JOINTREE));
                fd_set(jt, FD_FROMEXPR_QUALS, p2u(r.p[4]));
            }
        }
        9 => {
            if (r.i32s[1] & 1) != 0 {
                fd_set(r.p[0], FD_RANGETBLENTRY_INFROMCL, u64::from(r.i32s[2] != 0));
            }
            if (r.i32s[1] & 2) != 0 {
                fd_set(
                    r.p[0],
                    FD_RANGETBLENTRY_PERMINFOINDEX,
                    r.i32s[3] as u32 as u64,
                );
            }
            if (r.i32s[1] & 4) != 0 {
                fd_set(r.p[0], FD_RANGETBLENTRY_JOINTYPE, r.i32s[4] as u32 as u64);
            }
        }
        10 => fd_set(r.p[0], FD_JOINEXPR_QUALS, p2u(r.p[1])),
        11 => {
            let args = u2p(fd_get(r.p[0], FD_OPEXPR_ARGS));
            list_q(4, args, 0, r.p[1], 0);
        }
        _ => {}
    }
    Ok(())
}

pub fn ast_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    let mut a = SiftApArgs::default();
    match op {
        1 => r.u64s[0] = ap_host::ast_op(0, r.p[0], r.p[1], ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        2 => r.p[0] = unary_ast(20, r.p[0], 0)?.p[0],
        3..=6 => {
            host_op!(a, 100, p = [r.p[0]])?;
            r.u64s[0] = match op {
                3 => a.u[0],
                4 => a.i[0] as u64,
                5 => a.u[1],
                _ => a.u[2],
            };
        }
        7 | 8 => r.p[0] = unary_ast(41, r.p[0], 0)?.p[0],
        9 => r.p[0] = unary_ast(42, r.p[0], 0)?.p[0],
        10 => {
            pack!(
                a,
                u = [
                    1,
                    u64::from(r.u32s[0]),
                    u64::from(r.u32s[1]),
                    u64::from(r.u32s[2]),
                    u64::from(r.u32s[3])
                ],
                i = [i64::from(r.i32s[0]), i64::from(r.i32s[1])]
            );
            r.p[0] = make_node_op(&mut a)?;
        }
        11 => {
            pack!(
                a,
                u = [
                    2,
                    u64::from(r.u32s[0]),
                    u64::from(r.u32s[1]),
                    r.u64s[0],
                    u64::from(r.i32s[2] != 0),
                    u64::from(r.i32s[3] != 0)
                ],
                i = [i64::from(r.i32s[0]), i64::from(r.i32s[1])]
            );
            r.p[0] = make_node_op(&mut a)?;
        }
        12 => {
            pack!(
                a,
                u = [5, u64::from(r.i32s[0] != 0), u64::from(r.i32s[1] != 0)]
            );
            r.p[0] = make_node_op(&mut a)?;
        }
        13 => {
            pack!(
                a,
                u = [6, u64::from(r.u32s[0]), u64::from(r.u32s[1])],
                i = [i64::from(r.i32s[0])]
            );
            r.p[0] = make_node_op(&mut a)?;
        }
        14 => {
            pack!(
                a,
                u = [7],
                i = [i64::from(r.i32s[0]), i64::from(r.i32s[1])],
                p = [r.p[0]]
            );
            r.p[0] = make_node_op(&mut a)?;
        }
        15 => {
            a.u[0] = 3;
            a.u[1] = u64::from(r.u32s[0]);
            a.u[2] = u64::from(r.u32s[1]);
            a.u[5] = u64::from(r.i32s[0] != 0);
            a.p[0] = r.p[0];
            a.p[1] = r.p[1];
            a.u[3] = u64::from(r.u32s[2]);
            a.u[4] = u64::from(r.u32s[3]);
            a.i[0] = i64::from(r.i32s[1]);
            r.p[0] = make_node_op(&mut a)?;
        }
        16 => r.p[0] = unary_ast(23, r.p[0], 0)?.p[0],
        17 => r.p[0] = unary_ast(24, r.p[0], 0)?.p[0],
        18 => {
            pack!(a, u = [11], p = [r.p[0], r.p[1]]);
            r.p[0] = make_node_op(&mut a)?;
        }
        19 => {
            pack!(
                a,
                u = [8],
                p = [r.p[0], r.p[1]],
                i = [i64::from(r.i32s[0]), i64::from(r.i32s[1])]
            );
            r.p[0] = make_node_op(&mut a)?;
        }
        20 => {
            pack!(a, u = [12, 1], p = [r.p[0]]);
            r.p[0] = make_node_op(&mut a)?;
        }
        21 => r.p[0] = unary_ast(45, r.p[0], i64::from(r.i32s[0]))?.p[0],
        22 => r.p[0] = ap_host::ast_op(43, r.p[1], r.p[0], ptr::null_mut(), 0, 0, 0, 0)?.p[0],
        23 => {
            r.p[0] = ap_host::ast_op(
                44,
                r.p[1],
                r.p[0],
                ptr::null_mut(),
                0,
                0,
                i64::from(r.i32s[0]),
                0,
            )?
            .p[0]
        }
        24 => r.p[0] = unary_ast(50, r.p[0], i64::from(r.i32s[0]))?.p[0],
        25 => {
            ap_host::ast_op(
                28,
                r.p[0],
                ptr::null_mut(),
                ptr::null_mut(),
                u64::from(r.u32s[0]),
                u64::from(r.u32s[1]),
                i64::from(r.i32s[0]),
                0,
            )?;
        }
        26 => {
            unary_ast(31, r.p[0], 0)?;
        }
        27 => r.u64s[0] = unary_ast(6, r.p[0], 0)?.u[0],
        28 => r.u64s[0] = unary_ast(8, r.p[0], 0)?.u[0],
        29 => r.u64s[0] = unary_ast(9, r.p[0], 0)?.u[0],
        30 => r.u64s[0] = unary_ast(11, r.p[0], 0)?.u[0],
        31 => r.u64s[0] = unary_ast(12, r.p[0], 0)?.u[0],
        32 => {
            host_op!(a, 5, u = [2], p = [r.p[0]])?;
            r.p[0] = a.p[0];
        }
        33 | 34 => {
            a.u[0] = if op == 33 { 3 } else { 4 };
            a.u[1] = r.i32s[0] as u64;
            a.i[0] = i64::from(r.i32s[1]);
            a.p[0..5].copy_from_slice(&r.p[0..5]);
            ap_op(5, &mut a)?;
            if op == 33 {
                r.p[0] = a.p[0];
            } else {
                r.u64s[0] = a.u[0];
            }
        }
        35 | 36 => ast_make_or_set(op, &mut r)?,
        37 => {
            unary_ast(33, ptr::null_mut(), 0)?;
        }
        38 => {
            let out = unary_ast(37, r.p[0], i64::from(r.i32s[0]))?;
            r.p[0] = out.p[0];
            r.p[1] = out.p[1];
        }
        _ => r.p[0] = ap_host::ast_op(51, r.p[0], r.p[1], ptr::null_mut(), 0, 0, 0, 0)?.p[0],
    }
    Ok(r)
}

pub fn cat_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    let mut a = SiftApArgs::default();
    match op {
        1..=3 => {
            host_op!(a, 101, u = [1, u64::from(r.u32s[0])])?;
            r.u64s[0] = a.u[(op - 1) as usize];
        }
        4..=6 | 8 | 11 => {
            host_op!(a, 102, u = [4, u64::from(r.u32s[0])])?;
            match op {
                4 => r.u64s[0] = a.u[0],
                5 => r.u64s[0] = a.u[2],
                6 => r.u64s[0] = a.u[3],
                8 => r.p[0] = a.p[0],
                _ => r.u64s[0] = a.u[1],
            }
        }
        7 | 12 | 13 => {
            host_op!(a, 102, u = [5, u64::from(r.u32s[0])])?;
            r.u64s[0] = match op {
                7 => a.u[1],
                12 => a.u[2],
                _ => a.u[3] as u8 as i8 as i64 as u64,
            };
        }
        9 => r.u64s[0] = scalar_op(101, &[5, u64::from(r.u32s[0])])?.u[0],
        10 => {
            host_op!(a, 102, u = [2, u64::from(r.u32s[0]), u64::from(r.u32s[1])])?;
            r.u64s[0] = (a.u[0] >> 1) & 1;
        }
        14 => {
            host_op!(a, 101, u = [0, u64::from(r.u32s[0])])?;
            r = SiftUnPgReq::default();
            r.i32s[0] = a.i[0] as i32;
            r.i32s[1] = a.u[0] as i32;
            r.i32s[2] = a.u[1] as i32;
        }
        15 | 16 => {
            host_op!(
                a,
                103,
                u = [1, u64::from(r.u32s[0])],
                i = [if op == 15 { 1 } else { 0x200 }]
            )?;
            r.u64s[0] = if op == 15 { a.u[0] } else { a.u[3] };
        }
        17 => {
            host_op!(a, 101, u = [6, u64::from(r.u32s[0])])?;
            let opc = a.u[0];
            host_op!(a, 101, u = [9, opc])?;
            r.u64s[0] = a.u[0];
        }
        18 => r.u64s[0] = scalar_op(101, &[7, u64::from(r.u32s[0])])?.u[0],
        19 => r.u64s[0] = scalar_op(102, &[8, u64::from(r.u32s[0]), u64::from(r.u32s[1])])?.u[0],
        20 => {
            host_op!(
                a,
                102,
                u = [
                    10,
                    u64::from(r.u32s[0]),
                    u64::from(r.u32s[1]),
                    u64::from(r.u32s[2])
                ],
                i = [i64::from(r.i32s[0])]
            )?;
            r.u64s[0] = a.u[0];
        }
        21 => {
            host_op!(
                a,
                103,
                u = [0, u64::from(r.u32s[0])],
                i = [i64::from(r.i32s[0])]
            )?;
            r.u32s[0] = a.u[0] as u32;
            r.i32s[0] = a.i[0] as i32;
            r.u32s[1] = a.u[1] as u32;
        }
        22 => {
            host_op!(
                a,
                102,
                u = [7, u64::from(r.u32s[0]), u64::from(r.u32s[1]), 1],
                p = [r.p[0]]
            )?;
            r.u64s[0] = a.u[0];
        }
        23 => r.f64s[0] = scalar_op(105, &[5, u64::from(r.u32s[0])])?.d[0],
        24 => r.u64s[0] = scalar_op(103, &[7, u64::from(r.u32s[0])])?.u[0],
        25 => {
            a.u[0] = 10;
            a.p[0] = r.p[0];
            ap_q(11, &mut a);
            r.u64s[0] = a.u[4];
        }
        26 => {
            host_op!(a, 103, u = [17], p = [r.p[0]])?;
            r.p[0] = a.p[0];
        }
        27 => r.p[0] = scalar_op(101, &[3, u64::from(r.u32s[0])])?.p[0],
        28 => {
            a.u[0] = 2;
            ap_q(10, &mut a);
            r.u64s[0] = a.u[2];
        }
        29 => {
            ap_q(10, &mut a);
            r = SiftUnPgReq::default();
            r.f64s[..2].copy_from_slice(&a.d[..2]);
            r.i64s[0] = a.i[0];
            r.u32s[0] = (u32::from((a.u[0] & 8) != 0)) | (u32::from((a.u[0] & 128) != 0) << 1);
        }
        30 => {
            host_op!(a, 105, u = [2], d = [r.f64s[0]])?;
            r.f64s[0] = a.d[0];
        }
        31 => {
            host_op!(a, 105, u = [4], p = [r.p[0], r.p[1]])?;
            r = SiftUnPgReq::default();
            r.f64s[..2].copy_from_slice(&a.d[..2]);
        }
        32 => {
            host_op!(
                a,
                105,
                u = [0],
                p = [r.p[0], r.p[1]],
                i = [i64::from(r.i32s[0]), i64::from(r.i32s[1])]
            )?;
            r.f64s[0] = a.d[0];
        }
        33 => {
            host_op!(
                a,
                105,
                u = [6],
                i = [1],
                p = [r.p[0], r.p[1]],
                d[1] = [r.f64s[0]]
            )?;
            r.f64s[0] = a.d[1];
        }
        34..=36 => {
            a.u[0] = 12;
            a.u[1] = match op {
                34 => 58,
                35 => 59,
                _ => 60,
            };
            host_op!(a, 300, u[2] = [u64::from(r.u32s[0])], p = [r.p[0], r.p[1]])?;
            r.u64s[0] = a.u[0];
        }
        _ => {}
    }
    Ok(r)
}
