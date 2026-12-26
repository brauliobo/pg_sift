use super::{p2u, u2p};
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, fd_batch, fd_get, fd_set, fd_set_batch, mem_op,
};
use crate::agg::plan::host::fields::*;
use crate::agg::plan::unnest::host::SiftUnPgReq;
use core::ptr;
use sift_host::SiftError;

pub(crate) fn plan_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    let mut a = SiftApArgs::default();
    match op {
        1 => {
            a.u[0] = 0;
            a.p[0] = r.p[0];
            a.p[1] = r.p[1];
            ap_op(300, &mut a)?;
            r.u32s[0] = a.u[0] as u32;
        }
        2 => {
            a.u[0] = 1;
            a.p[0..4].copy_from_slice(&r.p[0..4]);
            ap_op(300, &mut a)?;
            r.p[0] = a.p[0];
        }
        3 => {
            let [parse, glob, br, oj, ji, pr, pp, sz] = fd_batch(
                r.p[0],
                [
                    FD_PLANNERINFO_PARSE,
                    FD_PLANNERINFO_GLOB,
                    FD_PLANNERINFO_ALL_BASERELS,
                    FD_PLANNERINFO_OUTER_JOIN_RELS,
                    FD_PLANNERINFO_JOIN_INFO_LIST,
                    FD_PLANNERINFO_PARENT_ROOT,
                    FD_PLANNERINFO_PLAN_PARAMS,
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                ],
            );
            let ip = fd_get(r.p[0], FD_PLANNERINFO_INIT_PLANS);
            let [sr, sp] = if glob != 0 {
                fd_batch(
                    u2p(glob),
                    [FD_PLANNERGLOBAL_SUBROOTS, FD_PLANNERGLOBAL_SUBPLANS],
                )
            } else {
                [0, 0]
            };
            r = SiftUnPgReq::default();
            r.p = [
                u2p(parse),
                u2p(sr),
                u2p(sp),
                u2p(br),
                u2p(oj),
                u2p(ji),
                u2p(pr),
                u2p(pp),
            ];
            r.i32s[0] = sz as i32;
            r.u64s[0] = glob;
            r.u64s[1] = ip;
        }
        4 => match r.i32s[0] {
            0 => {
                a.u[0] = 8;
                a.u[1] = 1;
                a.p[0] = r.p[0];
                a.i[0] = i64::from(r.i32s[1]);
                r.p[0] = u2p(ap_q(11, &mut a));
            }
            1 => {
                a.u[0] = 3;
                a.p[0] = r.p[0];
                a.u[1] = u64::from(r.u32s[0]);
                ap_op(201, &mut a)?;
                r.p[0] = a.p[0];
            }
            3 => fd_set(r.p[0], FD_PLANNERINFO_INIT_PLANS, p2u(r.p[1])),
            _ => {
                a.u[0] = 0;
                a.p[0] = r.p[0];
                a.i[0] = i64::from(r.i32s[1]);
                ap_op(201, &mut a)?;
                r.p[0] = a.p[0];
            }
        },
        5 => {
            let [rid, rok, rk, ts, rw, tp, rids, lrel] = fd_batch(
                r.p[0],
                [
                    FD_RELOPTINFO_RELID,
                    FD_RELOPTINFO_RELOPTKIND,
                    FD_RELOPTINFO_RTEKIND,
                    FD_RELOPTINFO_RELTABLESPACE,
                    FD_RELOPTINFO_ROWS,
                    FD_RELOPTINFO_TUPLES,
                    FD_RELOPTINFO_RELIDS,
                    FD_RELOPTINFO_LATERAL_RELIDS,
                ],
            );
            let [ji, bri, rt, ctp, pl] = fd_batch(
                r.p[0],
                [
                    FD_RELOPTINFO_JOININFO,
                    FD_RELOPTINFO_BASERESTRICTINFO,
                    FD_RELOPTINFO_RELTARGET,
                    FD_RELOPTINFO_CHEAPEST_TOTAL_PATH,
                    FD_RELOPTINFO_PATHLIST,
                ],
            );
            let rtex = if rt != 0 {
                u2p(fd_get(u2p(rt), FD_PATHTARGET_EXPRS))
            } else {
                ptr::null_mut()
            };
            r = SiftUnPgReq::default();
            r.i32s[0..3].copy_from_slice(&[rid as i32, rok as i32, rk as i32]);
            r.u32s[0] = ts as u32;
            r.f64s[0] = f64::from_bits(rw);
            r.f64s[1] = f64::from_bits(tp);
            r.p = [
                u2p(rids),
                u2p(lrel),
                u2p(ji),
                u2p(bri),
                u2p(rt),
                rtex,
                u2p(ctp),
                u2p(pl),
            ];
        }
        6 => {
            let bits = r.f64s[0].to_bits();
            fd_set_batch(
                r.p[0],
                [(FD_RELOPTINFO_ROWS, bits), (FD_RELOPTINFO_TUPLES, bits)],
            );
        }
        7 => {
            if r.i32s[0] != 0 {
                fd_set(r.p[0], FD_PATH_ROWS, r.f64s[0].to_bits());
            } else {
                let [tc, rw] = fd_batch(r.p[0], [FD_PATH_TOTAL_COST, FD_PATH_ROWS]);
                a.u[0] = 5;
                a.p[0] = r.p[0];
                let dis = ap_q(11, &mut a);
                r = SiftUnPgReq::default();
                r.f64s[0] = f64::from_bits(tc);
                r.f64s[1] = f64::from_bits(rw);
                r.u64s[0] = dis;
            }
        }
        8 => {
            let [oid, nc, ik, ip] = fd_batch(
                r.p[0],
                [
                    FD_INDEXOPTINFO_INDEXOID,
                    FD_INDEXOPTINFO_NCOLUMNS,
                    FD_INDEXOPTINFO_INDEXKEYS,
                    FD_INDEXOPTINFO_INDEXPRS,
                ],
            );
            r = SiftUnPgReq::default();
            r.u32s[0] = oid as u32;
            r.i32s[0] = nc as i32;
            r.p[0] = u2p(ik);
            r.p[1] = u2p(ip);
        }
        9 => {
            r.p[0] = if r.p[0].is_null() {
                ptr::null_mut()
            } else {
                u2p(fd_get(r.p[0], FD_GROUPPATHEXTRADATA_HAVINGQUAL))
            }
        }
        13 => {
            a.u[0] = 2;
            a.p[0] = r.p[0];
            a.p[1] = r.p[1];
            ap_op(300, &mut a)?;
            r.p[0] = a.p[0];
            r.i32s[0] = a.i[0] as i32;
        }
        14 => {
            a.u[0] = 13;
            a.p[0] = r.p[0];
            a.i[0] = i64::from(r.i32s[0]);
            let s = u2p(ap_q(11, &mut a));
            let [oid, tbl] = fd_batch(
                s,
                [FD_SIFTAGGRELSOURCE_RELOID, FD_SIFTAGGRELSOURCE_IS_TABLE],
            );
            r = SiftUnPgReq::default();
            r.u32s[0] = oid as u32;
            r.i32s[0] = tbl as i32;
            r.p[0] = s;
        }
        16 => {
            a.u[0] = 4;
            a.p[0] = r.p[0];
            a.i[0] = i64::from(r.i32s[0]);
            ap_op(300, &mut a)?;
        }
        19 => {
            a.u[0] = 5;
            a.p[0..4].copy_from_slice(&r.p[0..4]);
            a.d[0..3].copy_from_slice(&r.f64s[0..3]);
            ap_op(300, &mut a)?;
        }
        40 => {
            a.u[0] = 6;
            a.p[0] = r.p[0];
            a.p[1] = r.p[1];
            ap_op(300, &mut a)?;
            r.p[0] = a.p[0];
            r.i32s[0] = a.i[0] as i32;
        }
        46 => {
            a.u[0] = 7;
            a.p[0] = r.p[0];
            a.p[1] = r.p[1];
            ap_op(300, &mut a)?;
            r.i32s[0] = a.i[0] as i32;
        }
        47 => {
            a.u[0] = 8;
            a.p[0] = r.p[0];
            a.i[0] = i64::from(r.i32s[0]);
            ap_op(300, &mut a)?;
            r.u64s[0] = a.u[0];
            r.p[0] = a.p[0];
            r.p[1] = a.p[1];
        }
        53 => {
            a.u[0] = 3;
            a.p[0] = r.p[0];
            ap_op(300, &mut a)?;
            r = SiftUnPgReq::default();
            r.u64s[0] = a.u[0];
            r.i32s[0] = a.i[0] as i32;
            r.p[0..3].copy_from_slice(&a.p[0..3]);
        }
        55 => {
            a.u[0] = 9;
            a.i[0] = i64::from(r.i32s[0]);
            a.p[0] = r.p[0];
            a.p[1] = r.p[1];
            a.u[1] = if r.i32s[0] == 1 {
                u64::from(r.u32s[1])
            } else {
                u64::from(r.u32s[0])
            };
            a.d[0] = r.f64s[0];
            a.d[1] = r.f64s[1];
            ap_op(300, &mut a)?;
            r.u64s[0] = a.u[0];
        }
        56 => {
            a.u[0] = 10;
            a.i[0] = i64::from(r.i32s[0]);
            a.i[1] = i64::from(r.i32s[1]);
            a.p[0] = r.p[0];
            a.p[1] = r.p[1];
            a.u[1] = u64::from(r.u32s[0]);
            a.u[2] = u64::from(r.u32s[1]);
            ap_op(300, &mut a)?;
            r.p[0] = a.p[0];
            r.u64s[0] = a.u[0];
        }
        57 => {
            a.u[0] = 11;
            a.i[0] = i64::from(r.i32s[0]);
            a.i[1] = i64::from(r.i32s[1]);
            a.u[1] = u64::from(r.u32s[0]);
            a.p[0..3].copy_from_slice(&r.p[0..3]);
            a.d[2] = r.f64s[2];
            ap_op(300, &mut a)?;
            r.p[0] = a.p[0];
            r.p[1] = a.p[1];
            r.u64s[0] = a.u[0];
            r.f64s[0] = a.d[0];
            r.f64s[1] = a.d[1];
        }
        _ => {
            a.u[0] = 12;
            a.u[1] = u64::from(op);
            a.u[2] = u64::from(r.u32s[0]);
            a.u[3] = u64::from(r.u32s[1]);
            a.i[0] = i64::from(r.i32s[0]);
            a.i[1] = i64::from(r.i32s[1]);
            a.p[0..4].copy_from_slice(&r.p[0..4]);
            ap_op(300, &mut a)?;
            r.p[0] = a.p[0];
            r.p[2] = a.p[2];
            r.u64s[0] = a.u[0];
        }
    }
    Ok(r)
}

pub(crate) fn exec_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    let mut a = SiftApArgs::default();
    let k = r.i32s[0];
    match op {
        1 => r.p[0] = mem_op(6, r.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?,
        2 => {
            r.p[0] = match k {
                0 => mem_op(7, r.p[0], ptr::null_mut(), ptr::null_mut(), r.u64s[0], 0, 0)?,
                1 => mem_op(8, r.p[0], ptr::null_mut(), ptr::null_mut(), r.u64s[0], 0, 0)?,
                2 => mem_op(
                    9,
                    r.p[0],
                    ptr::null_mut(),
                    ptr::null_mut(),
                    r.u64s[0],
                    r.u64s[1],
                    i64::from(r.i32s[1]),
                )?,
                3 => mem_op(2, r.p[1], ptr::null_mut(), ptr::null_mut(), r.u64s[0], 0, 0)?,
                5 => mem_op(12, r.p[1], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?,
                6 => mem_op(13, r.p[0], r.p[1], ptr::null_mut(), 0, 0, 0)?,
                _ => {
                    ap_q(10, &mut a);
                    a.p[0]
                }
            };
        }
        3 => match k {
            0 => {
                a.u[0] = 1;
                a.u[1] = r.u64s[0];
                a.i[0] = i64::from(r.i32s[1]);
                a.i[1] = i64::from(r.i32s[2]);
                ap_op(106, &mut a)?;
                r.u64s[0] = a.u[0];
            }
            1 => {
                a.u[0] = 10;
                a.p[0] = r.p[0];
                ap_op(106, &mut a)?;
                r.u64s[0] = a.u[0];
            }
            2 => {
                a.u[0] = 11;
                a.u[1] = r.u64s[0];
                ap_op(106, &mut a)?;
                r.p[0] = a.p[0];
            }
            3 => {
                a.u[0] = 12;
                a.p[0] = r.p[0];
                a.i[0] = i64::from(r.i32s[1]);
                ap_op(106, &mut a)?;
                r.p[0] = a.p[0];
            }
            4 => {
                r.p[0] = mem_op(
                    5,
                    r.p[0],
                    ptr::null_mut(),
                    ptr::null_mut(),
                    r.i32s[1] as u64,
                    0,
                    0,
                )?
            }
            5 => {
                a.u[0] = 6;
                a.u[1] = r.u64s[0];
                ap_op(106, &mut a)?;
                r = SiftUnPgReq::default();
                r.p[0] = a.p[0];
                r.u32s[0] = a.u[0] as u32;
            }
            6 => {
                a.u[0] = 7;
                a.p[0] = r.p[0];
                a.u[1] = r.u64s[0];
                ap_op(106, &mut a)?;
                r.p[0] = a.p[0];
            }
            7 => {
                a.u[0] = 8;
                a.p[0] = r.p[0];
                a.u[1] = r.u64s[0];
                ap_op(106, &mut a)?;
            }
            8 => {
                a.u[0] = 9;
                a.u[1] = r.u64s[0];
                ap_op(106, &mut a)?;
                r.f64s[0] = a.d[0];
            }
            _ => {
                a.u[0] = 7;
                a.u[1] = r.u64s[0];
                a.i[0] = i64::from(r.i32s[1]);
                ap_op(107, &mut a)?;
                r.i32s[0] = a.i[0] as i32;
            }
        },
        4 => match k {
            0 => {
                a.u[0] = 0;
                a.u[1] = r.u64s[0];
                ap_op(107, &mut a)?;
                r = SiftUnPgReq::default();
                r.i32s[0..3].copy_from_slice(&[a.i[0] as i32, a.i[1] as i32, a.i[2] as i32]);
                r.u32s[0] = a.u[0] as u32;
                r.p[0] = a.p[0];
            }
            1 => {
                a.u[0] = 1;
                a.p[0] = r.p[0];
                a.u[1] = u64::from(r.u32s[0]);
                a.i[0] = i64::from(r.i32s[1]);
                a.i[1] = i64::from(r.i32s[2]);
                a.i[2] = i64::from(r.i32s[3]);
                ap_op(107, &mut a)?;
                r.p[0] = a.p[0];
                r.p[1] = a.p[1];
                r.i32s[0] = a.i[0] as i32;
            }
            2 => {
                a.u[0] = 3;
                a.p[0] = r.p[0];
                ap_op(107, &mut a)?;
                r = SiftUnPgReq::default();
                r.u64s[0] = a.u[0];
                r.i64s[0] = a.i[0];
            }
            3 => {
                a.u[0] = 4;
                a.p[0] = r.p[0];
                ap_op(107, &mut a)?;
                r.f64s[0] = a.d[0];
                r.u64s[0] = a.u[0];
            }
            4 => {
                a.u[0] = 5;
                a.u[1] = r.u64s[0];
                a.i[0] = r.i64s[0];
                ap_op(107, &mut a)?;
                r.i32s[0] = a.i[0] as i32;
            }
            _ => {
                a.u[0] = 6;
                a.u[1] = r.u64s[0];
                ap_op(107, &mut a)?;
                r.p[0] = a.p[0];
            }
        },
        5 => {
            a.i[0] = i64::from(k);
            a.i[1] = i64::from(r.i32s[1]);
            a.u[0] = u64::from(r.u32s[0]);
            a.p[0..5].copy_from_slice(&r.p[0..5]);
            ap_op(401, &mut a)?;
            if k == 10 {
                r = SiftUnPgReq::default();
                r.i32s[0] = a.i[0] as i32;
                r.p[0] = a.p[0];
                r.p[1] = a.p[1];
            } else {
                r.p[0] = a.p[0];
                r.u64s[0] = a.u[0];
            }
        }
        6 => {
            if k == 13 {
                r.p[0] = mem_op(14, r.p[0], r.p[1], r.p[2], 0, 0, 0)?;
            } else if k == 14 {
                mem_op(15, r.p[0], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            } else {
                a.i[0] = i64::from(k);
                a.i[1] = i64::from(r.i32s[1]);
                a.p[0..5].copy_from_slice(&r.p[0..5]);
                ap_op(402, &mut a)?;
                r.p[0] = a.p[0];
            }
        }
        7 => {
            a.i[0] = i64::from(k);
            a.i[1] = i64::from(r.i32s[1]);
            a.i[2] = i64::from(r.i32s[2]);
            a.u[0] = r.u64s[0];
            a.u[1] = r.u64s[1];
            a.p[0..6].copy_from_slice(&r.p[0..6]);
            ap_op(403, &mut a)?;
            if k == 3 || k == 4 {
                r = SiftUnPgReq::default();
                r.p[0] = a.p[0];
                r.p[1] = a.p[1];
            } else {
                r.p[0] = a.p[0];
                r.u64s[0] = a.u[0];
            }
        }
        8 => {
            a.i[0] = i64::from(k);
            a.i[1] = i64::from(r.i32s[1]);
            a.u[0] = if k == 4 || k == 9 || k == 11 || k == 12 {
                r.u64s[0]
            } else {
                u64::from(r.u32s[0])
            };
            a.u[1] = u64::from(r.u32s[1]);
            a.p[0..3].copy_from_slice(&r.p[0..3]);
            ap_op(400, &mut a)?;
            match k {
                5 => {
                    r = SiftUnPgReq::default();
                    r.u64s[0] = a.u[0];
                    r.p[0] = a.p[0];
                }
                10 => {
                    r = SiftUnPgReq::default();
                    r.u64s[0] = a.u[0];
                    r.u64s[1] = a.u[1];
                    r.p[0] = a.p[0];
                }
                12 => {
                    r = SiftUnPgReq::default();
                    r.u32s[0] = a.u[0] as u32;
                    r.u64s[0] = a.u[1];
                }
                _ => {
                    r.p[0] = a.p[0];
                    r.p[1] = a.p[1];
                    r.u64s[0] = a.u[0];
                    r.u64s[1] = a.u[1];
                }
            }
        }
        9 | 10 => {
            if op == 9 {
                a.u[0] = if k == 7 || k == 8 { 7 } else { k as u64 };
                a.u[1] = r.u64s[0];
                a.i[0] = i64::from(r.i32s[1]);
                a.p[0..2].copy_from_slice(&r.p[0..2]);
                ap_op(109, &mut a)?;
                match k {
                    0 => {
                        r = SiftUnPgReq::default();
                        r.p[0] = a.p[0];
                        r.p[1] = a.p[1];
                        r.i32s[0] = a.i[0] as i32;
                        r.i32s[1] = a.i[1] as i32;
                        r.u32s[0] = a.u[0] as u32;
                    }
                    2 => {
                        r = SiftUnPgReq::default();
                        r.p[0] = a.p[0];
                        r.p[1] = a.p[1];
                        r.i32s[0..3].copy_from_slice(&[
                            a.i[0] as i32,
                            a.i[1] as i32,
                            a.i[2] as i32,
                        ]);
                        r.u32s[0] = a.u[0] as u32;
                    }
                    3 => {
                        r = SiftUnPgReq::default();
                        r.i32s[0] = a.i[0] as i32;
                        r.i32s[1] = a.i[1] as i32;
                        r.p[0] = a.p[0];
                    }
                    5 => {
                        r = SiftUnPgReq::default();
                        r.p[0] = a.p[0];
                        r.i32s[0] = a.i[0] as i32;
                    }
                    7 => r.u64s[0] = a.u[0],
                    8 => r.u64s[0] = a.u[1],
                    _ => {
                        r.p[0] = a.p[0];
                        r.u64s[0] = a.u[0];
                    }
                }
            } else {
                a.u[0] = match k {
                    0 => 8,
                    1 => 9,
                    2 => 10,
                    3 => 16,
                    4 => 11,
                    5 => 12,
                    6 => 13,
                    7 => 17,
                    8 => 14,
                    9 => 18,
                    10 => 15,
                    _ => 7,
                };
                a.u[1] = r.u64s[0];
                a.p[0..3].copy_from_slice(&r.p[0..3]);
                ap_op(109, &mut a)?;
                match k {
                    0 => {
                        r = SiftUnPgReq::default();
                        r.p[0] = a.p[0];
                        r.u32s[0] = a.u[0] as u32;
                    }
                    1 | 2 | 4 => {
                        r.u64s[0] = a.u[0];
                        r.i32s[0] = a.i[0] as i32;
                    }
                    5 => {
                        r.i32s[0] = a.i[0] as i32;
                        r.i32s[1] = a.i[1] as i32;
                    }
                    6 => {
                        r.p[0] = a.p[0];
                        r.i32s[0] = a.i[0] as i32;
                    }
                    10 => {
                        r.p[0] = a.p[0];
                        r.u64s[0] = a.u[0];
                    }
                    11 => r.u64s[0] = a.u[2],
                    _ => {
                        r.p[0] = a.p[0];
                        r.u64s[0] = a.u[0];
                    }
                }
            }
        }
        _ => {}
    }
    Ok(r)
}
