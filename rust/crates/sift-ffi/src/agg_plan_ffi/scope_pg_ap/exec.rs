//! `exec` backend for `agg_plan_ffi::scope_pg_ap`.

#![cfg(feature = "host-pg")]

use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_q, fd_batch, fd_get, fd_set, fd_set_batch, mem_op,
};

pub(crate) fn exec_ap(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64; 16],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    let code = op * 8 + c as u32;
    let g = |i: usize| in_u64[i];
    match code {
        8 => {
            if b == 1 {
                ap_q(10, &mut ap);
                out = [
                    ap.d[0].to_bits(),
                    ap.d[1].to_bits(),
                    ap.d[2].to_bits(),
                    ap.d[3].to_bits(),
                ];
            } else if b == 2 {
                ap_q(10, &mut ap);
                let rpc = ap.d[4].to_bits();
                let psc = ap.d[5].to_bits();
                let csb = ap.u[2];
                let mut g2 = SiftApArgs::default();
                g2.u[0] = 2;
                ap_q(10, &mut g2);
                out = [rpc, psc, g2.u[4], csb];
            } else {
                ap_q(10, &mut ap);
                let fl = ap.u[0];
                let pg_ver = ap.u[5] & 0xFFFF_FFFF;
                let wm = ap.i[0] as u64;
                let mpw = ap.i[1] as u64;
                let mut g2 = SiftApArgs::default();
                g2.u[0] = 2;
                ap_q(10, &mut g2);
                let rme = g2.u[3];
                let mut g3 = SiftApArgs::default();
                g3.u[0] = 3;
                ap_q(10, &mut g3);
                let juo = g3.u[4] & 0xFFFF;
                let bits = ((fl >> 2) & 1)
                    | ((fl & 1) << 1)
                    | (((fl >> 6) & 1) << 2)
                    | (((fl >> 1) & 1) << 3)
                    | (((fl >> 3) & 1) << 4)
                    | (((fl >> 4) & 1) << 5)
                    | (((fl >> 5) & 1) << 6)
                    | (((fl >> 7) & 1) << 7)
                    | (u64::from(pg_ver >= 190_000) << 8)
                    | (juo << 16);
                out = [bits, wm, mpw, rme];
            }
        }
        9 => match b {
            0 => {
                ap_q(10, &mut ap);
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                out[0] = p2u(mem_op(
                    6,
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?)
            }
            2 => out[0] = p2u(mem_op(13, u2p(a), u2p(g(0)), ptr::null_mut(), 0, 0, 0)?),
            3 => {
                mem_op(10, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
            4 => {
                out[0] = p2u(mem_op(
                    7,
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    g(0),
                    0,
                    0,
                )?)
            }
            5 => {
                out[0] = p2u(mem_op(
                    8,
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    g(0),
                    0,
                    0,
                )?)
            }
            6 => {
                ap.u[0] = 33;
                ap_op(404, &mut ap)?;
                let cb = ap.p[0];
                mem_op(16, u2p(a), cb, u2p(a), 0, 0, 0)?;
            }
            7 => {
                out[0] = p2u(mem_op(
                    17,
                    u2p(a),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    g(0),
                    0,
                    0,
                )?)
            }
            _ => out[0] = p2u(mem_op(14, u2p(a), u2p(g(0)), u2p(g(1)), 0, 0, 0)?),
        },
        16 => {
            ap.u[0] = g(7);
            ap.p[0] = u2p(a);
            ap.p[1] = u2p(b);
            ap.p[2] = u2p(g(0));
            ap.i[0] = g(0) as i64;
            ap_op(404, &mut ap)?;
            match g(7) {
                0 | 3 | 4 | 5 => out[0] = p2u(ap.p[0]),
                6 => out = [ap.u[0], ap.u[1], ap.u[2], 0],
                7 => out[0] = ap.u[0],
                _ => {}
            }
        }
        17 => match b {
            0 => {
                let [ec, st, pl] = fd_batch(
                    u2p(a),
                    [
                        FD_PLANSTATE_PS_EXPRCONTEXT,
                        FD_PLANSTATE_STATE,
                        FD_PLANSTATE_PLAN,
                    ],
                );
                let [sn, qc] = fd_batch(u2p(st), [FD_ESTATE_ES_SNAPSHOT, FD_ESTATE_ES_QUERY_CXT]);
                out = [ec, sn, qc, pl];
            }
            1 => {
                let [cps, pi, ec] = fd_batch(
                    u2p(a),
                    [
                        FD_CUSTOMSCANSTATE_CUSTOM_PS,
                        FD_PLANSTATE_PS_PROJINFO,
                        FD_PLANSTATE_PS_EXPRCONTEXT,
                    ],
                );
                let pt = if ec != 0 {
                    fd_get(u2p(ec), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY)
                } else {
                    0
                };
                // ScanState.ss_ScanTupleSlot: read via ap_op(404) or add FD_SCANSTATE_SS_SCANTUPLESLOT!
                // Using ap_fds: let's add FD_SCANSTATE_SS_SCANTUPLESLOT in agg_plan_pg_a.c!
                let sl = fd_get(u2p(a), FD_SCANSTATE_SS_SCANTUPLESLOT);
                out = [sl, cps, pi, pt];
            }
            2 => {
                fd_set(u2p(a), FD_CUSTOMSCANSTATE_CUSTOM_PS, g(0));
                if g(1) != 0 {
                    fd_set(u2p(a), FD_PLANSTATE_LEFTTREE, g(1));
                }
            }
            3 => {
                if a == 0 {
                    out[0] = 1;
                } else {
                    ap.u[0] = 14;
                    ap.p[0] = u2p(a);
                    ap_op(404, &mut ap)?;
                    out = [ap.u[0], ap.u[1], p2u(ap.p[0]), p2u(ap.p[1])];
                }
            }
            4 => {
                if a != 0 {
                    ap.u[0] = 14;
                    ap.p[0] = u2p(a);
                    ap_op(404, &mut ap)?;
                    out[0] = p2u(ap.p[2]);
                }
                if g(0) != 0 {
                    ap = SiftApArgs::default();
                    ap.u[0] = 30;
                    ap.p[0] = u2p(g(0));
                    ap_op(404, &mut ap)?;
                    out[1] = ap.u[0];
                }
            }
            5 | 6 => {
                ap.u[0] = 32;
                ap.p[0] = u2p(a);
                ap.i[0] = i64::from(g(0) != 0);
                ap.p[1] = u2p(g(1));
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            7 => {
                let st = fd_get(u2p(a), FD_PLANSTATE_STATE);
                out[0] = fd_get(u2p(st), FD_ESTATE_ES_PARAM_LIST_INFO);
            }
            8 => {
                let ext = fd_get(u2p(a), FD_SIFTAGGSPEC_EXT);
                out[0] = if ext != 0 {
                    fd_get(u2p(ext), FD_SIFTAGGEXT_UNNEST)
                } else {
                    0
                };
            }
            _ => match g(0) {
                0 => fd_set(u2p(a), FD_SIFTAGGSPEC_RELID, g(1)),
                1 => out[0] = fd_get(u2p(a), FD_SIFTAGGSPEC_INDEXQUAL),
                2 => fd_set(u2p(a), FD_SIFTAGGSPEC_SCOPE_WEIGHTS, g(1)),
                _ => fd_set_batch(
                    u2p(a),
                    [(FD_SIFTAGGSPEC_RELID, 0), (FD_SIFTAGGSPEC_IS_TABLE, 0)],
                ),
            },
        },
        18 => match b {
            0 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
            }
            1 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            2 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(g(0));
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            3 => {
                ap.u[0] = 13;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
                out[0] = p2u(ap.p[0]);
            }
            4 => {
                ap.u[0] = 14;
                ap.p[0] = u2p(a);
                ap.i[0] = 1;
                ap_op(404, &mut ap)?;
            }
            5 => fd_set_batch(
                u2p(a),
                [
                    (FD_EXPRCONTEXT_ECXT_SCANTUPLE, g(0)),
                    (FD_EXPRCONTEXT_ECXT_OUTERTUPLE, g(1)),
                ],
            ),
            6 => {
                ap.u[0] = 15;
                ap.p[0] = u2p(a);
                ap.i[0] = g(0) as i64;
                ap_op(404, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.u[1];
            }
            10 => out[0] = fd_get(u2p(a), FD_EXPLAINSTATE_ANALYZE),
            11 => {
                ap.u[0] = 20;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(g(0));
                ap.p[2] = u2p(g(1));
                ap_op(201, &mut ap)?;
            }
            12 => {
                ap.u[0] = 21;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(g(0));
                ap.i[0] = g(1) as i64;
                ap_op(201, &mut ap)?;
            }
            13 => {
                ap.u[0] = 16;
                ap.p[0] = u2p(a);
                ap_op(404, &mut ap)?;
            }
            14 | 15 => {
                ap.u[0] = 0;
                ap.u[1] = u64::from(b == 15);
                ap.p[0] = u2p(a);
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(405, &mut ap)?;
            }
            _ => {}
        },
        24 => {
            ap.u[0] = 1;
            ap.p[0] = u2p(a);
            ap.p[1] = u2p(b);
            ap.p[2] = in_u64.as_ptr().cast_mut().cast();
            ap_op(405, &mut ap)?;
            if g(0) == 1 {
                out[0] = p2u(ap.p[0]);
                out[1] = p2u(ap.p[1]);
            } else {
                out[0] = ap.u[0];
            }
        }
        25 => {
            ap.u[0] = 2;
            ap.u[1] = b;
            ap.p[0] = u2p(a);
            ap.i[0] = a as i64;
            ap.p[2] = in_u64.as_ptr().cast_mut().cast();
            ap_op(405, &mut ap)?;
            if b == 0 {
                out[0] = p2u(ap.p[0]);
            } else if b == 2 {
                out[0] = p2u(ap.p[0]);
                out[1] = ap.u[0];
            } else if b > 3 {
                out[0] = p2u(ap.p[0]);
                out[1] = p2u(ap.p[1]);
            } else {
                out[0] = ap.u[0];
            }
        }
        32 | 33 | 34 | 40 | 41 => {
            ap.u[0] = match code {
                32 => 3,
                33 => 4,
                34 => 5,
                40 => 6,
                _ => 7,
            };
            ap.u[1] = b;
            ap.p[0] = u2p(a);
            ap.p[1] = u2p(b);
            ap.p[2] = in_u64.as_ptr().cast_mut().cast();
            ap_op(405, &mut ap)?;
            out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
        }
        _ => {}
    }
    Ok(out)
}
