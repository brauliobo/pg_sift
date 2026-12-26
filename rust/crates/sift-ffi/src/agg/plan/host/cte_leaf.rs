//! Unified `agg_plan_pg_{a,b,c,d}.c` backend for `agg::plan::cte::leaf::leaf`.
//! Replaces `sift_pg_pl_cte_leaf` from the retired `src/host_pg/agg_plan_pg_pl_cte.c`.

#![cfg(feature = "host-pg")]

use core::ffi::c_void;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, bms_op, bms_q, list_q, make_node_op, mem_op, node_tags,
};

#[inline]
fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

fn eval_pred(sub: u64, a: &[u64; 8], out: &mut [u64; 8]) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    let p1 = u2p(a[1]);
    let p2 = u2p(a[2]);
    let p3 = u2p(a[3]);
    match sub {
        0 => out[0] = ap_host::ast_op(8, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        1 => out[0] = ap_host::ast_op(9, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        2 => {
            out[0] = ap_host::ast_op(
                10,
                p1,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                a[2] as i64,
                0,
            )?
            .u[0]
        }
        3 => out[0] = ap_host::ast_op(11, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        4 => out[0] = ap_host::ast_op(13, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        5 | 6 | 10 | 11 | 12 | 22 | 29 | 107 | 108 => {
            ap.u[0] = 10;
            ap.i[0] = match sub {
                5 => 9,
                6 => 10,
                10 => 11,
                11 => 12,
                12 => 13,
                22 => 1,
                29 => 8,
                107 => 4,
                _ => 0,
            };
            ap.p[0] = p1;
            ap.p[1] = p2;
            ap.i[1] = a[2] as i64;
            ap_op(300, &mut ap)?;
            out[0] = ap.u[0];
        }
        40 => out[0] = ap_host::ast_op(18, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        41 => {
            let l1 = ap_host::list_op(5, p1, ptr::null_mut(), 0, 0)?.p[0];
            out[0] = ap_host::ast_op(17, l1, p2, ptr::null_mut(), 0, 0, 0, 0)?.u[0];
        }
        42 => {
            ap.u[0] = 12;
            ap.p[0] = p1;
            ap.p[1] = p2;
            ap_op(201, &mut ap)?;
            out[0] = ap.p[0] as usize as u64;
        }
        43 => {
            let [gs, gd] = ap_host::fd_batch(
                p1,
                [
                    crate::agg::plan::host::fields::FD_QUERY_GROUPINGSETS,
                    crate::agg::plan::host::fields::FD_QUERY_GROUPDISTINCT,
                ],
            );
            ap.u[0] = 17;
            ap.p[0] = u2p(gs);
            ap.u[1] = gd;
            ap.i[0] = a[2] as i64;
            ap_op(201, &mut ap)?;
            out[0] = ap.p[0] as usize as u64;
        }
        44 => out[0] = ap_host::ast_op(15, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        45 => {
            out[0] = ap_host::ast_op(24, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                as usize as u64
        }
        46 => {
            out[0] = ap_host::ast_op(
                48,
                p1,
                ptr::null_mut(),
                ptr::null_mut(),
                u64::from(a[2] != 0),
                u64::from(a[2] != 0),
                0,
                0,
            )?
            .p[0] as usize as u64
        }
        47 => out[0] = ap_host::ast_op(49, p1, p2, p3, 0, 0, 0, 0)?.p[0] as usize as u64,
        53 => {
            ap.u[0] = 9;
            ap.i[0] = 0;
            ap_op(300, &mut ap)?;
            out[0] = ap.u[0];
        }
        60 => {
            ap_q(10, &mut ap);
            out[0] = (ap.u[0] >> 7) & 1;
        }
        61 => {
            ap.u[0] = 7;
            ap.p[0] = p1;
            out[0] = ap_q(11, &mut ap) & 3;
        }
        62 => {
            ap.u[0] = 4;
            ap.u[1] = a[1];
            ap_op(102, &mut ap)?;
            out[0] = ap.u[0];
        }
        63 => {
            out[0] = ap_host::ast_op(20, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                as usize as u64
        }
        64 => {
            out[0] = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                a[1],
                0,
                0,
            )? as usize as u64
        }
        65 => out[0] = mem_op(4, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)? as usize as u64,
        66 => {
            ap_q(10, &mut ap);
            out[0] = ap.p[0] as usize as u64;
        }
        67 => out[0] = mem_op(6, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)? as usize as u64,
        68 => {
            let name = CString::new("sift cte proof").unwrap_or_default();
            out[0] = mem_op(
                13,
                p1,
                name.as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                0,
                0,
                0,
            )? as usize as u64;
        }
        69 => out[0] = mem_op(14, ptr::null_mut(), p1, p2, 0, 0, 0)? as usize as u64,
        70 => {
            ap.u[0] = 2;
            ap_q(10, &mut ap);
            out[0] = ap.u[0];
            out[1] = ap.u[1];
            ap = SiftApArgs::default();
            ap_q(10, &mut ap);
            out[2] = u64::from((ap.u[5] & 0xFFFF_FFFF) >= 180_000);
        }
        71 => {
            ap.p[0] = p1;
            ap_op(100, &mut ap)?;
            out[0] = ap.u[0];
            out[1] = ap.i[0] as u64;
            out[2] = ap.u[1];
        }
        72 => out[0] = list_q(0, p1, 0, ptr::null_mut(), 0),
        73 => out[0] = list_q(1, p1, a[2] as i64, ptr::null_mut(), 0),
        74 => out[0] = list_q(2, p1, a[2] as i64, ptr::null_mut(), 0),
        75 => out[0] = list_q(3, p1, a[2] as i64, ptr::null_mut(), 0),
        76 => out[0] = ap_host::list_op(0, p1, p2, 0, 0)?.p[0] as usize as u64,
        77 => out[0] = ap_host::list_op(18, p1, p2, 0, 0)?.p[0] as usize as u64,
        78 => out[0] = list_q(6, p1, 0, p2, 0),
        79 => out[0] = ap_host::list_op(12, p1, ptr::null_mut(), 0, 0)?.p[0] as usize as u64,
        80 => {
            out[0] = ap_host::list_op(14, p1, ptr::null_mut(), a[2] as i64, 0)?.p[0] as usize as u64
        }
        81 => out[0] = ap_host::list_op(3, p2, p1, 0, 0)?.p[0] as usize as u64,
        82 => {
            out[0] = ap_host::list_op(1, p1, ptr::null_mut(), a[2] as i64, 0)?.p[0] as usize as u64
        }
        83 => out[0] = ap_host::list_op(2, p1, ptr::null_mut(), 0, a[2])?.p[0] as usize as u64,
        84 => out[0] = ap_host::list_op(21, p1, p3, a[2] as i64, 0)?.p[0] as usize as u64,
        85 => out[0] = ap_host::list_op(15, p1, p2, 0, 0)?.p[0] as usize as u64,
        86 => out[0] = ap_host::list_op(19, p1, ptr::null_mut(), 0, a[2])?.p[0] as usize as u64,
        87 => out[0] = bms_q(2, p1, ptr::null(), a[2] as i64),
        88 => out[0] = bms_q(0, p1, ptr::null(), 0),
        89 => out[0] = bms_q(3, p1, ptr::null(), i64::from(a[2] as i32)),
        90 => out[0] = bms_op(1, p1, ptr::null_mut(), a[2] as i64, 0)? as usize as u64,
        91 => out[0] = bms_q(8, p1, p2, 0),
        92 => out[0] = bms_q(7, p1, p2, 0),
        93 => out[0] = bms_q(1, p1, ptr::null(), 0),
        94 => out[0] = bms_op(10, p1, ptr::null_mut(), 0, 0)? as usize as u64,
        95 => out[0] = bms_op(2, p1, ptr::null_mut(), a[2] as i64, 0)? as usize as u64,
        96 => out[0] = bms_op(9, p1, p2, 0, 0)? as usize as u64,
        97 => out[0] = bms_op(4, p1, p2, 0, 0)? as usize as u64,
        98 => out[0] = bms_op(5, p1, p2, 0, 0)? as usize as u64,
        99 => out[0] = bms_op(0, ptr::null_mut(), ptr::null_mut(), a[1] as i64, 0)? as usize as u64,
        101 => out[0] = ap_host::ast_op(0, p1, p2, ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        102 => {
            out[0] = ap_host::ast_op(23, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                as usize as u64
        }
        103 => {
            out[0] = ap_host::ast_op(
                45,
                p1,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                1 | 4 | 16,
                0,
            )?
            .p[0] as usize as u64
        }
        104 => {
            out[0] = ap_host::ast_op(43, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                as usize as u64
        }
        105 => {
            out[0] = ap_host::ast_op(
                50,
                p1,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                a[2] as i64,
                0,
            )?
            .p[0] as usize as u64
        }
        106 => out[0] = ap_host::ast_op(6, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        109 => out[0] = ap_host::ast_op(4, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        110 => {
            out[0] = ap_host::ast_op(
                5,
                p1,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                a[2] as i64,
                0,
            )?
            .u[0]
        }
        111 => out[0] = ap_host::ast_op(12, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        113 => {
            out[0] = ap_host::ast_op(
                46,
                p1,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                a[2] as i64,
                0,
            )?
            .p[0] as usize as u64
        }
        114 => out[0] = ap_host::ast_op(3, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0],
        115 => {
            out[0] = ap_host::ast_op(39, p1, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                as usize as u64
        }
        117 => {
            ap.u[0] = 12;
            ap.u[1] = 35;
            ap.p[0] = p1;
            ap_op(300, &mut ap)?;
            out[0] = ap.p[0] as usize as u64;
        }
        118 => out[0] = list_q(5, p1, a[2] as i64, ptr::null_mut(), 0),
        119..=125 => {
            ap.u[0] = 0;
            ap.u[1] = match sub {
                119 => 1,
                120 => 2,
                121 => 6,
                122 => 19,
                123 => 32,
                124 => 9,
                _ => 33,
            };
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        126 => {
            ap.u[0] = 1;
            ap.u[1] = a[1];
            ap.i[0] = a[2] as i64;
            ap.u[2] = a[3];
            ap.i[1] = i64::from(a[4] as i32);
            ap.u[3] = a[5];
            ap.u[4] = a[6];
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        127 => {
            ap.u[0] = 2;
            ap.u[1] = a[1];
            ap.i[0] = -1;
            ap.i[1] = if a[2] == 1 { 4 } else { 8 };
            ap.u[3] = if a[2] == 1 { a[3] as u32 as u64 } else { a[3] };
            ap.u[5] = 1;
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        128 => {
            ap.u[0] = 6;
            ap.u[1] = a[1];
            ap.i[0] = i64::from(a[2] as i32);
            ap.u[2] = a[3];
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        129 => {
            ap.u[0] = 5;
            ap.u[1] = u64::from(a[1] != 0);
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        130 => {
            ap.u[0] = 8;
            ap.p[0] = p1;
            ap.i[0] = a[2] as i64;
            ap.p[1] = p3;
            ap.u[1] = u64::from(a[3] != 0);
            ap.i[1] = i64::from(a[4] != 0);
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        131 => {
            ap.u[0] = 11;
            ap.p[0] = p1;
            ap.p[1] = p2;
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        132 => {
            ap.u[0] = 7;
            ap.i[0] = a[1] as i64;
            ap.p[0] = p2;
            ap.i[1] = -1;
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        134 => {
            ap.u[0] = 14;
            ap.p[0] = p1;
            ap.u[1] = 1;
            ap.p[1] = p2;
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        135 => {
            ap.u[0] = 12;
            ap.p[0] = p1;
            ap.u[1] = 1;
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        136 => {
            ap.u[0] = 13;
            ap.i[0] = a[1] as i64;
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        137 => {
            ap.u[0] = 15;
            ap.i[0] = a[1] as i64;
            ap.p[0] = p2;
            ap.i[1] = -1;
            out[0] = make_node_op(&mut ap)? as usize as u64;
        }
        142 => {
            ap.u[0] = 18;
            ap.u[1] = a[1];
            ap.i[0] = a[2] as i64;
            ap_op(103, &mut ap)?;
            out[0] = ap.p[0] as usize as u64;
        }
        143 => {
            ap.u[0] = 16;
            ap.p[0] = p1;
            ap_op(103, &mut ap)?;
            out[0] = ap.p[0] as usize as u64;
        }
        144 => {
            ap.u[0] = 20;
            ap.u[1] = a[1];
            ap.i[0] = 1;
            ap_op(103, &mut ap)?;
            out[0] = ap.p[0] as usize as u64;
        }
        145 => {
            out[0] = ap_host::ast_op(
                52,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                a[1] as i64,
                0,
            )?
            .p[0] as usize as u64
        }
        146 => {
            ap.u[0] = 21;
            ap.p[0] = p1;
            ap.i[0] = a[2] as i64;
            ap_op(103, &mut ap)?;
            out[0] = ap.p[0] as usize as u64;
        }
        149 => {
            ap.u[0] = 10;
            ap.p[0] = p1;
            ap_q(11, &mut ap);
            out[0] = ap.u[4];
        }
        150 => {
            // SAFETY: caller guarantees `p1` and `p2` are valid non-overlapping buffers of length `a[3]`.
            unsafe { ptr::copy_nonoverlapping(p2.cast::<u8>(), p1.cast::<u8>(), a[3] as usize) };
            out[0] = a[1];
        }
        151 => {
            ap.u[0] = 3;
            ap_q(10, &mut ap);
            out[0] = ap.u[5];
        }
        152 => {
            ap.u[0] = 3;
            ap_q(10, &mut ap);
            out[0] = ap.u[6];
        }
        157 => {
            let ops = ap_host::fd_get(p1, crate::agg::plan::host::fields::FD_AGGPLAN_OPS);
            ap.u[0] = 11;
            ap.p[0] = u2p(ops);
            ap_q(11, &mut ap);
            let j = ap.u[2];
            out[0] = ((j >> 5) & 1)
                | ((j & 1) << 1)
                | (((j >> 6) & 1) << 2)
                | (((j >> 7) & 1) << 3)
                | (((j >> 8) & 1) << 4)
                | (((j >> 9) & 1) << 5);
        }
        _ => {
            ap.u[0] = sub;
            ap.p[0] = p1;
            ap.p[1] = p2;
            ap.p[2] = p3;
            ap.p[3] = u2p(a[4]);
            ap.p[4] = u2p(a[5]);
            ap.u[1] = match sub {
                17 => a[5],
                26 | 49 | 50 | 54 | 116 | 133 | 138 | 148 => a[1],
                100 | 158 => a[2],
                155 => a[3],
                _ => a[2],
            };
            ap.u[2] = match sub {
                133 | 158 => a[3],
                148 => a[2],
                _ => a[3],
            };
            ap.i[0] = match sub {
                32 | 39 | 133 | 155 | 156 | 159 | 161 => a[2] as i64,
                154 => a[4] as i64,
                _ => a[2] as i64,
            };
            if sub == 156 {
                ap.p[1] = u2p(a[3]);
            }
            if sub == 154 {
                ap.p[3] = u2p(a[5]);
            }
            ap_op(301, &mut ap)?;
            out[0] = ap.u[0];
        }
    }
    Ok(())
}

pub(crate) fn leaf_ap(op: u16, a: &[u64; 8]) -> Result<[u64; 8], SiftError> {
    let mut out = [0u64; 8];
    let mut ap = SiftApArgs::default();
    match op {
        0 | 1 => {
            ap.u[0] = u64::from(op);
            ap.p[0] = u2p(a[0]);
            ap.u[1] = a[1];
            ap.i[0] = a[2] as i64;
            ap.p[1] = u2p(a[3]);
            ap.u[2] = a[4];
            ap.u[3] = a[5];
            ap_op(5, &mut ap)?;
            out[0] = ap.u[0];
        }
        2 => out[0] = ap_host::fd_get(u2p(a[0]), a[1] as u16),
        3 => ap_host::fd_set(u2p(a[0]), a[1] as u16, a[2]),
        4 => out[0] = ap_host::fd_addr(u2p(a[0]), a[1] as u16) as usize as u64,
        5 => out[0] = ap_host::arr_rw(u2p(a[0]), a[1], a[2], a[3] != 0, a[4]),
        6 => {
            let (raw, ast, plan, _, _) = node_tags(u2p(a[0]), false);
            out[0] = u64::from(raw);
            out[1] = u64::from(ast);
            out[2] = u64::from(plan);
        }
        7 => eval_pred(a[0], a, &mut out)?,
        8 => match a[0] {
            0 => {
                ap_host::ast_op(
                    29,
                    u2p(a[1]),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    i64::from(a[2] as i32),
                    i64::from(a[3] as i32),
                )?;
            }
            1 => {
                ap_host::ast_op(
                    30,
                    u2p(a[1]),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    i64::from(a[2] as i32),
                    i64::from(a[3] as i32),
                )?;
            }
            2 => {
                ap_host::ast_op(
                    28,
                    u2p(a[1]),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    a[2],
                    a[3],
                    i64::from(a[4] as i32),
                    0,
                )?;
            }
            3 => {
                ap.u[0] = 163;
                ap.p[0] = u2p(a[1]);
                ap.u[1] = a[2];
                ap.p[1] = u2p(a[3]);
                ap_op(301, &mut ap)?;
            }
            4 => {
                ap_host::ast_op(35, u2p(a[1]), u2p(a[2]), ptr::null_mut(), 0, 0, 0, 0)?;
            }
            5 => {
                mem_op(3, u2p(a[1]), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
            6 => {
                ap.u[0] = 164;
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap.p[2] = u2p(a[3]);
                ap.p[3] = u2p(a[4]);
                ap.p[4] = u2p(a[5]);
                ap_op(301, &mut ap)?;
            }
            7 => {
                ap.u[0] = 165;
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap_op(301, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.u[1];
            }
            8 => {
                ap_host::ast_op(32, u2p(a[1]), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?;
            }
            9 => {
                ap_host::list_op(28, u2p(a[1]), ptr::null_mut(), 0, 0)?;
            }
            10 => {
                bms_op(11, u2p(a[1]), ptr::null_mut(), 0, 0)?;
            }
            11 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a[1]);
                ap_op(103, &mut ap)?;
            }
            12 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a[1]);
                ap_op(103, &mut ap)?;
            }
            13 => {
                ap_host::ast_op(
                    33,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                )?;
            }
            _ => {}
        },
        10 => {
            ap.u[0] = 0;
            ap.p[0] = u2p(a[0]);
            ap.i[0] = a[1] as i64;
            ap_op(106, &mut ap)?;
            out[0..7].copy_from_slice(&ap.u[0..7]);
        }
        11 => match a[0] {
            0 | 1 => {
                ap.u[0] = 9;
                ap.i[0] = a[0] as i64;
                ap.p[0] = u2p(a[1]);
                ap_op(107, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.p[0] as usize as u64;
            }
            2 => {
                let c1 = ap_host::fd_get(
                    u2p(a[1]),
                    crate::agg::plan::host::fields::FD_CONST_CONSTVALUE,
                );
                let c2 = ap_host::fd_get(
                    u2p(a[2]),
                    crate::agg::plan::host::fields::FD_CONST_CONSTVALUE,
                );
                out[0] = if a[3] != 0 {
                    let c3 = ap_host::fd_get(
                        u2p(a[3]),
                        crate::agg::plan::host::fields::FD_CONST_CONSTVALUE,
                    );
                    ap.u[0] = 5;
                    ap.u[1] = c3;
                    ap.i[0] = 0;
                    ap_op(107, &mut ap)?;
                    ap.i[0] as u64
                } else {
                    1
                };
                ap = SiftApArgs::default();
                ap.u[0] = 5;
                ap.u[1] = c1;
                ap.u[2] = c2;
                ap_op(107, &mut ap)?;
                out[1] = ap.i[0] as u64;
            }
            3 | 4 => {
                ap.u[0] = 10;
                ap.i[0] = i64::from(a[0] == 4);
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap.p[2] = u2p(a[3]);
                ap.u[1] = a[4];
                ap_op(107, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.u[1];
                out[2] = ap.p[0] as usize as u64;
                out[3] = ap.u[2];
            }
            5 => {
                ap.u[0] = 8;
                ap.u[1] = a[1];
                ap.p[0] = u2p(a[2]);
                ap.i[0] = a[3] as i64;
                ap.i[1] = a[4] as i64;
                ap.p[1] = u2p(a[5]);
                ap_op(107, &mut ap)?;
                out[0..3].copy_from_slice(&ap.u[0..3]);
            }
            _ => {}
        },
        12 => match a[0] {
            0 => {
                ap.u[0] = 0;
                ap.u[1] = a[1];
                ap_op(104, &mut ap)?;
                let pf = ap.u[1];
                out[0] = if ap.u[0] != 0 {
                    (pf & 15) | (((pf >> 5) & 1) << 4)
                } else {
                    0
                };
                out[1] = ap.u[3];
                if a[2] != 0 && ap.u[0] != 0 {
                    out[2] = ap.u[4];
                }
            }
            1 => {
                if a[1] != 0 {
                    ap.u[0] = 2;
                    ap_q(10, &mut ap);
                    let fno = ap.u[5];
                    ap = SiftApArgs::default();
                    ap.u[0] = 4;
                    ap.u[1] = a[1];
                    ap_op(102, &mut ap)?;
                    let imm = a[1] < fno && ap.u[5] == u64::from(b'i');
                    ap = SiftApArgs::default();
                    ap.u[0] = 2;
                    ap.u[1] = a[1];
                    ap.u[2] = a[2];
                    ap_op(102, &mut ap)?;
                    let hm = ap.u[0];
                    out[0] = u64::from(imm) | ((hm & 1) << 1) | (((hm >> 1) & 1) << 2);
                }
            }
            2 => {
                if a[3] == 1 {
                    ap.u[0] = 166;
                    ap.u[1] = a[1];
                    ap_op(301, &mut ap)?;
                    out[0] = if (ap.u[0] & 1) != 0 { 4 } else { 0 };
                } else if a[2] == 0 && a[3] == 0 {
                    ap.u[0] = 7;
                    ap.u[1] = a[1];
                    ap_op(103, &mut ap)?;
                    let hs = ap.u[0];
                    ap = SiftApArgs::default();
                    ap.u[0] = 166;
                    ap.u[1] = a[1];
                    ap_op(301, &mut ap)?;
                    out[0] = u64::from(hs != 0) | if (ap.u[0] & 2) != 0 { 2 } else { 0 };
                }
                if a[3] == 2 {
                    ap = SiftApArgs::default();
                    ap.u[0] = 6;
                    ap.u[1] = a[1];
                    ap_op(103, &mut ap)?;
                    out[1] = ap.u[0];
                }
                if a[2] != 0 {
                    ap = SiftApArgs::default();
                    ap.u[0] = 4;
                    ap.u[1] = a[1];
                    ap.i[0] = a[2] as i64;
                    ap_op(103, &mut ap)?;
                    out[2] = ap.u[0];
                }
            }
            3 => {
                ap.u[0] = 19;
                ap.p[0] = u2p(a[1]);
                ap_op(303, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.i[0] as u64;
            }
            4 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(a[1]);
                ap_op(107, &mut ap)?;
                out[0] = ap.u[0];
                out[1] = ap.i[0] as u64;
                out[2] = ap.i[1] as u64;
            }
            5 => {
                ap_q(10, &mut ap);
                out[0] = ap.d[1].to_bits();
                out[1] = ap.d[3].to_bits();
                out[2] = (ap.i[0] as f64).to_bits();
                out[3] = ((ap.u[4] & 0xFFFF_FFFF) as f64).to_bits();
            }
            6 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a[1]);
                ap.i[0] = a[2] as i64;
                ap_q(11, &mut ap);
                if a[2] == 0 {
                    out[0] = ap.u[0];
                } else {
                    out[0] = (ap.u[3] >> 2) & 1;
                    out[1] = ap.u[0];
                    out[2] = ap.u[1];
                    out[3] = ap.u[2];
                }
            }
            7 => {
                let vars =
                    ap_host::ast_op(34, u2p(a[1]), ptr::null_mut(), ptr::null_mut(), 1, 0, 0, 0)?.p
                        [0];
                ap.u[0] = 2;
                ap_q(10, &mut ap);
                out[0] = vars as usize as u64;
                out[1] = i64::from((ap.u[7] >> 32) as i32) as u64;
            }
            8 => {
                out[0] = ap_host::ast_op(36, u2p(a[1]), u2p(a[2]), ptr::null_mut(), 0, 0, 1, 0)?.p
                    [0] as usize as u64;
            }
            _ => {}
        },
        13 => {
            if a[0] == 11 {
                ap.u[0] = 3;
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap.i[0] = a[3] as i64;
                ap_op(103, &mut ap)?;
            } else {
                ap.u[0] = a[0];
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap.p[2] = u2p(a[3]);
                ap.p[3] = u2p(a[4]);
                ap.u[1] = a[2];
                ap.i[0] = a[3] as i64;
                if a[0] == 6 {
                    ap.p[1] = u2p(a[3]);
                    ap.p[2] = u2p(a[4]);
                    ap.p[3] = u2p(a[5]);
                } else if a[0] == 9 {
                    ap.u[1] = a[1];
                    ap.p[1] = u2p(a[2]);
                }
                ap_op(303, &mut ap)?;
                match a[0] {
                    0 | 2 | 3 | 9 => out[0] = ap.p[0] as usize as u64,
                    4 => {
                        out[0] = ap.p[0] as usize as u64;
                        out[1] = ap.p[1] as usize as u64;
                    }
                    5 => out[0] = ap.u[0],
                    6 => {
                        if a[2] == 2 {
                            out[0] = ap.u[0];
                            out[1] = ap.p[0] as usize as u64;
                        } else if a[2] == 3 {
                            out[0] = ap.p[0] as usize as u64;
                            out[1] = ap.u[0];
                            out[2] = ap.p[1] as usize as u64;
                        }
                    }
                    _ => {}
                }
            }
        }
        14 => {
            if a[0] == 4 {
                ap.u[0] = a[4];
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap.p[2] = u2p(a[3]);
                ap.p[3] = u2p(a[5]);
                ap.u[1] = a[5];
                ap.u[2] = a[6];
                ap_op(302, &mut ap)?;
                out[0..3].copy_from_slice(&ap.u[0..3]);
            } else {
                ap.u[0] = a[0] + 10;
                ap.p[0] = u2p(a[1]);
                ap.p[1] = u2p(a[2]);
                ap.p[2] = u2p(a[3]);
                ap.p[3] = u2p(a[4]);
                ap.p[4] = u2p(a[5]);
                if a[0] == 3 {
                    ap.i[0] = a[3] as i64;
                } else if a[0] == 5 {
                    ap.u[1] = a[4];
                    ap.u[2] = a[5];
                } else if a[0] == 7 {
                    ap.u[1] = a[2];
                    ap.p[1] = u2p(a[3]);
                } else if a[0] == 8 {
                    ap.u[1] = a[2];
                    ap.p[1] = u2p(a[3]);
                    ap.p[2] = u2p(a[4]);
                    ap.p[3] = u2p(a[5]);
                    ap.p[4] = u2p(a[6]);
                    ap.i[0] = a[5] as i64;
                    ap.i[1] = a[6] as i64;
                    ap.u[2] = a[3];
                }
                ap_op(303, &mut ap)?;
                match a[0] {
                    5 => {
                        out[0] = ap.u[0];
                        out[1] = ap.u[1];
                    }
                    6 | 7 => out[0] = ap.p[0] as usize as u64,
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(out)
}
