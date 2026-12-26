//! Catalog / stats / planner `pg_try` arms (`op >= 59`) for `agg::plan::host::rewrite`.
#![cfg(feature = "host-pg")]
use super::u2p;
use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{SiftApArgs, ap_op, mem_op};
use core::ptr;
use sift_host::SiftError;
use std::ffi::CString;

pub(crate) fn pg_try_cat(op: u32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| args.get(i).copied().unwrap_or(0);
    let mut a = SiftApArgs::default();
    let mut out = [0u64; 4];
    match op {
        59 => {
            a.u[0] = 0;
            a.u[1] = g(0);
            a.u[2] = g(1);
            a.u[3] = g(2);
            ap_op(102, &mut a)?;
            out[0..3].copy_from_slice(&a.u[0..3]);
        }
        68 => {
            a.p[0] = u2p(g(0));
            ap_op(100, &mut a)?;
            out[0] = a.u[0];
            out[1] = a.i[0] as u64;
            out[2] = a.u[1];
        }
        69 => {
            if g(0) != 0 {
                a.u[0] = 5;
                a.u[1] = g(0);
                ap_op(102, &mut a)?;
                out[0] = a.p[0] as usize as u64;
                out[1] = a.u[0];
                out[2] = a.u[1];
            }
        }
        70 => {
            if g(0) != 0 {
                a.u[0] = 4;
                a.u[1] = g(0);
                ap_op(102, &mut a)?;
                out[0..4].copy_from_slice(&a.u[0..4]);
            }
        }
        71 => {
            if g(0) != 0 {
                a.u[0] = 4;
                a.u[1] = g(0);
                ap_op(102, &mut a)?;
                out[0] = a.p[0] as usize as u64;
                out[1] = a.u[4];
            }
            if g(1) != 0 {
                a = SiftApArgs::default();
                a.u[0] = 5;
                a.u[1] = g(1);
                ap_op(102, &mut a)?;
                out[2] = a.u[2];
            }
            if g(2) != 0 {
                a = SiftApArgs::default();
                a.u[0] = 9;
                a.u[1] = g(2);
                ap_op(101, &mut a)?;
                out[3] = a.u[0];
            }
        }
        72 => {
            if g(0) != 0 && g(1) != 0 {
                a.u[0] = 8;
                a.u[1] = g(0);
                a.u[2] = g(1);
                ap_op(102, &mut a)?;
                out[0] = a.u[0];
                a.u[0] = 9;
                a.u[1] = g(0);
                a.u[2] = g(1);
                ap_op(102, &mut a)?;
                out[1] = a.u[0];
            }
            if g(0) != 0 && g(2) != 0 {
                a.u[0] = 2;
                a.u[1] = g(0);
                a.u[2] = g(2);
                ap_op(102, &mut a)?;
                out[2] = (a.u[0] >> 1) & 1;
                out[3] = a.u[0] & 1;
            }
        }
        73 => {
            match g(4) {
                0 => {
                    a.u[0] = 10;
                    a.u[1] = g(0);
                    a.u[2] = g(1);
                    a.u[3] = g(2);
                    a.i[0] = g(3) as i64;
                    ap_op(102, &mut a)?;
                }
                1 => {
                    a.u[0] = 12;
                    a.u[1] = g(0);
                    a.u[2] = g(1);
                    ap_op(102, &mut a)?;
                }
                2 => {
                    a.u[0] = 4;
                    a.u[1] = g(0);
                    a.u[2] = g(1);
                    ap_op(101, &mut a)?;
                }
                _ => {
                    a.u[0] = 7;
                    a.p[0] = u2p(g(1));
                    a.u[1] = g(2);
                    a.u[2] = g(3);
                    a.u[3] = u64::from(g(0) != 0);
                    ap_op(102, &mut a)?;
                }
            }
            out[0] = a.u[0];
        }
        75 => {
            a.u[0] = 1;
            a.u[1] = g(0);
            ap_op(102, &mut a)?;
            out[0] = a.u[0];
            out[1] = a.u[1];
        }
        77 => {
            a.u[0] = 6;
            a.p[0] = u2p(g(0));
            a.u[1] = g(1);
            ap_op(102, &mut a)?;
            out[0] = a.u[0];
        }
        78 => match g(4) {
            0 => {
                if g(0) != 0 {
                    a.u[0] = 1;
                    a.u[1] = g(0);
                    ap_op(101, &mut a)?;
                    out[0..4].copy_from_slice(&a.u[0..4]);
                }
            }
            1 => {
                if g(0) != 0 && g(1) != 0 {
                    a.u[0] = 4;
                    a.u[1] = g(0);
                    a.i[0] = g(1) as i64;
                    ap_op(103, &mut a)?;
                    out[0] = a.u[0];
                }
                if g(2) != 0 {
                    a = SiftApArgs::default();
                    a.u[0] = 1;
                    a.u[1] = g(2);
                    ap_op(101, &mut a)?;
                    out[1] = a.u[6];
                }
                if g(3) != 0 {
                    a = SiftApArgs::default();
                    a.u[0] = 5;
                    a.u[1] = g(3);
                    ap_op(101, &mut a)?;
                    out[2] = a.u[0];
                }
                if g(0) != 0 {
                    a = SiftApArgs::default();
                    a.u[0] = 7;
                    a.u[1] = g(0);
                    ap_op(103, &mut a)?;
                    out[3] = a.u[0];
                }
            }
            3 => {
                if g(0) != 0 {
                    a.u[0] = 11;
                    a.u[1] = g(0);
                    ap_op(101, &mut a)?;
                    out[0] = a.u[0];
                }
            }
            _ => {
                if g(0) != 0 {
                    a.u[0] = 14;
                    a.u[1] = g(0);
                    ap_op(103, &mut a)?;
                    out[0] = a.p[0] as usize as u64;
                    a = SiftApArgs::default();
                    a.u[0] = 5;
                    a.u[1] = g(0);
                    ap_op(103, &mut a)?;
                    out[1] = a.u[0];
                }
            }
        },
        80 => {
            a.u[0] = 0;
            a.u[1] = g(0);
            a.i[0] = g(1) as i64;
            ap_op(103, &mut a)?;
            out[0] = a.u[0];
            out[1] = a.i[0] as u64;
            out[2] = a.u[1];
        }
        81 => {
            a.u[0] = 0;
            a.u[1] = g(0);
            ap_op(101, &mut a)?;
            out[0] = a.i[0] as u64;
            out[1] = a.u[0];
            out[2] = a.u[1];
            out[3] = a.i[1] as u64;
        }
        83 => {
            a.u[0] = 1;
            a.u[1] = g(0);
            a.i[0] = g(1) as i64;
            ap_op(103, &mut a)?;
            if g(2) == 1 {
                out[0..4].copy_from_slice(&a.u[0..4]);
            } else {
                out[0] = a.u[4];
                out[1] = a.p[0] as usize as u64;
                out[2] = a.u[5];
            }
        }
        84 => {
            a.u[0] = if g(0) == 0 { 1 } else { 0 };
            a.u[1] = g(1);
            ap_op(104, &mut a)?;
            if a.u[0] != 0 {
                if g(0) == 0 {
                    out[0] = 1;
                    out[1] = a.u[1];
                } else {
                    out[0] = 1;
                    out[1] = (a.u[1] >> 1) & 1;
                    out[2] = (a.u[1] >> 4) & 1;
                    out[3] = a.u[2];
                }
            }
        }
        85 => {
            a.u[0] = 2;
            a.i[0] = i64::from(g(0) != 0);
            a.u[1] = g(1);
            a.i[1] = g(2) as i64;
            a.u[2] = g(3);
            a.i[2] = g(4) as i64;
            a.u[3] = g(5);
            a.u[4] = g(6);
            a.u[5] = g(7);
            ap_op(103, &mut a)?;
            out[0..3].copy_from_slice(&a.u[0..3]);
        }
        86 => match g(0) {
            0 => {
                a.u[0] = 13;
                a.u[1] = g(1);
                a.u[2] = g(2);
                a.u[3] = g(3);
                ap_op(106, &mut a)?;
                out[0] = a.u[0];
            }
            1 => {
                a.u[0] = 14;
                a.u[1] = g(1);
                a.u[2] = g(2);
                a.u[3] = g(3);
                a.u[4] = g(4);
                ap_op(106, &mut a)?;
                out[0] = a.u[0];
            }
            _ => {
                a.u[0] = 15;
                a.p[0] = u2p(g(1));
                a.u[1] = g(2);
                a.u[2] = g(3);
                ap_op(106, &mut a)?;
                out[0] = a.i[0] as u64;
            }
        },
        87 => match g(0) {
            0 => {
                a.u[0] = 2;
                a.u[1] = g(1);
                a.u[2] = g(2);
                a.i[0] = i64::from(g(3) != 0);
                a.i[1] = g(4) as i64;
                ap_op(106, &mut a)?;
                out[0] = a.u[0];
            }
            1 => {
                a.u[0] = 3;
                a.u[1] = g(1);
                a.i[0] = i64::from(g(2) != 0);
                a.i[1] = g(3) as i64;
                ap_op(106, &mut a)?;
                out[0] = a.u[0];
            }
            2 => {
                a.u[0] = 4;
                a.u[1] = g(1);
                a.u[2] = g(2);
                a.i[0] = i64::from(g(3) != 0);
                a.i[1] = g(4) as i64;
                ap_op(106, &mut a)?;
                out[0] = a.u[0];
            }
            3 => {
                a.u[0] = 0;
                a.u[1] = g(1);
                ap_op(108, &mut a)?;
                out[0] = a.u[0];
            }
            _ => {
                a.u[0] = 12;
                a.p[0] = u2p(g(1));
                a.i[0] = g(2) as i64;
                ap_op(106, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
        },
        88 => {
            a.u[0] = 2;
            a.p[0] = u2p(g(0));
            a.p[1] = if g(6) != 0 {
                u2p(g(1))
            } else {
                ptr::null_mut()
            };
            a.i[0] = g(2) as i64;
            a.u[1] = g(3);
            a.i[1] = g(4) as i64;
            a.u[2] = g(5);
            ap_op(107, &mut a)?;
            out[0] = a.p[0] as usize as u64;
        }
        89 => {
            a.u[0] = 1;
            a.p[0] = u2p(g(0));
            a.u[1] = g(1);
            a.u[2] = g(2);
            a.u[3] = g(3);
            ap_op(108, &mut a)?;
            out[0] = a.u[0];
        }
        91 => {
            a.u[0] = 6;
            a.u[1] = g(0);
            ap_op(106, &mut a)?;
            out[0] = a.p[0] as usize as u64;
            out[1] = a.u[0];
        }
        93 => {
            a.u[0] = 5;
            a.u[1] = g(0);
            a.i[0] = i64::from(g(1) != 0);
            a.i[1] = g(2) as i64;
            ap_op(106, &mut a)?;
            out[0] = a.u[0];
        }
        94 => match g(0) {
            0 => {
                a.u[0] = 20;
                a.u[1] = g(1);
                a.i[0] = 1; // AccessShareLock
                ap_op(103, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            1 => {
                a.u[0] = 12;
                a.p[0] = u2p(g(1));
                a.i[0] = 0;
                ap_op(103, &mut a)?;
            }
            2 => {
                a.u[0] = 20;
                a.p[0] = u2p(g(3));
                a.p[1] = u2p(g(1));
                a.p[2] = u2p(g(2));
                ap_op(201, &mut a)?;
            }
            3 => {
                a.u[0] = 21;
                a.p[0] = u2p(g(3));
                a.p[1] = u2p(g(1));
                a.i[0] = g(2) as i64;
                ap_op(201, &mut a)?;
            }
            _ => {
                a.u[0] = 22;
                a.p[0] = u2p(g(3));
                a.p[1] = u2p(g(1));
                a.p[2] = u2p(g(2));
                ap_op(201, &mut a)?;
            }
        },
        96 => {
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
        97 => {
            match g(6) {
                0 => {
                    a.u[0] = 4;
                    a.p[0] = u2p(g(0));
                    a.p[1] = u2p(g(1));
                    a.p[2] = u2p(g(2));
                    a.p[3] = u2p(g(3));
                    a.d[0] = f64::from_bits(g(4));
                }
                1 => {
                    a.u[0] = 5;
                    a.p[0] = u2p(g(0));
                    a.p[1] = u2p(g(1));
                    a.p[2] = u2p(g(2));
                    a.p[3] = u2p(g(3));
                    a.i[0] = g(4) as i64;
                    a.d[0] = f64::from_bits(g(5));
                }
                2 => {
                    a.u[0] = 6;
                    a.p[0] = u2p(g(0));
                    a.p[1] = u2p(g(1));
                    a.p[2] = u2p(g(2));
                    a.p[3] = u2p(g(3));
                }
                _ => {
                    a.u[0] = 7;
                    a.p[0] = u2p(g(0));
                    a.p[1] = u2p(g(1));
                    a.p[2] = u2p(g(2));
                    a.u[1] = u64::from(g(3) != 0);
                    a.p[3] = u2p(g(4));
                    a.p[4] = u2p(g(5));
                }
            }
            ap_op(200, &mut a)?;
            out[0] = a.p[0] as usize as u64;
        }
        99 | 100 => {
            a.u[0] = if op == 99 { 8 } else { 9 };
            a.p[0] = u2p(g(0));
            a.p[1] = u2p(g(1));
            a.p[2] = u2p(g(2));
            a.p[3] = u2p(g(3));
            a.u[1] = g(4);
            a.p[4] = u2p(g(5));
            a.p[5] = u2p(g(6));
            a.d[0] = f64::from_bits(g(7));
            ap_op(200, &mut a)?;
            out[0] = a.p[0] as usize as u64;
        }
        103 => match g(3) {
            0 => {
                a.u[0] = 0;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                ap_op(200, &mut a)?;
            }
            1 => {
                a.u[0] = 2;
                a.p[0] = u2p(g(0));
                ap_op(200, &mut a)?;
            }
            2 => {
                a.u[0] = 3;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                ap_op(200, &mut a)?;
                out[0] = a.i[0] as u64;
            }
            3 => {
                a.u[0] = 2;
                a.d[0] = f64::from_bits(g(0));
                ap_op(105, &mut a)?;
                out[0] = a.d[0].to_bits();
            }
            4 => {
                a.u[0] = 5;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                ap_op(201, &mut a)?;
                out[0] = a.u[0];
            }
            5 => {
                a.u[0] = 7;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                a.p[2] = u2p(g(2));
                ap_op(201, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            6 => {
                a.u[0] = 11;
                a.p[0] = u2p(g(0));
                ap_op(200, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            7 => {
                a.u[0] = 13;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                ap_op(200, &mut a)?;
            }
            8 => {
                a.u[0] = 3;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                a.d[0] = f64::from_bits(g(2));
                ap_op(105, &mut a)?;
                out[0] = a.d[0].to_bits();
            }
            _ => {
                a.u[0] = 9;
                ap_op(201, &mut a)?;
                out[0] = a.u[0];
            }
        },
        108 => {
            a.u[0] = 6;
            a.p[0] = u2p(g(0));
            a.p[1] = u2p(g(1));
            ap_op(201, &mut a)?;
            out[0] = a.u[0];
            out[1] = a.i[0] as u64;
        }
        112 => {
            a.u[0] = 4;
            a.p[0] = u2p(g(0));
            a.p[1] = u2p(g(1));
            ap_op(105, &mut a)?;
            out[0] = a.d[0].to_bits();
            out[1] = a.d[1].to_bits();
        }
        114 => {
            a.u[0] = 5;
            a.u[1] = g(0);
            ap_op(105, &mut a)?;
            out[0] = a.d[0].to_bits();
        }
        116 => match g(4) {
            0 => {
                a.u[0] = 0;
                a.p[0] = u2p(g(0));
                a.i[0] = g(1) as i64;
                ap_op(201, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            1 => {
                a.u[0] = 1;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                ap_op(201, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            2 => {
                a.u[0] = 2;
                a.p[0] = u2p(g(0));
                a.u[1] = g(1);
                ap_op(201, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            3 => {
                a.u[0] = 4;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                ap_op(201, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            4 => {
                out[0] = ap_host::ast_op(49, u2p(g(0)), u2p(g(1)), u2p(g(2)), 0, 0, 0, 0)?.p[0]
                    as usize as u64
            }
            5 => {
                a.u[0] = 55;
                a.p[0] = u2p(g(1));
                a.p[1] = u2p(g(0));
                a.p[2] = u2p(g(2));
                a.p[3] = u2p(g(3));
                ap_op(4, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            6 => {
                out[0] =
                    ap_host::ast_op(16, u2p(g(0)), u2p(g(1)), ptr::null_mut(), 0, 0, 0, 0)?.u[0]
            }
            7 => {
                out[0] =
                    ap_host::ast_op(54, u2p(g(0)), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p
                        [0] as usize as u64
            }
            _ => {
                a.u[0] = 3;
                a.p[0] = u2p(g(1));
                a.u[1] = g(0);
                ap_op(201, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
        },
        124 => {
            a.u[0] = 11;
            a.p[0] = u2p(g(0));
            a.i[0] = g(1) as i64;
            ap_op(201, &mut a)?;
            out[0] = a.p[0] as usize as u64;
        }
        125 => {
            a.u[0] = 14;
            a.p[0] = u2p(g(0));
            a.d[0] = f64::from_bits(g(1));
            a.d[1] = f64::from_bits(g(2));
            a.i[0] = g(3) as i64;
            a.d[2] = f64::from_bits(g(4));
            a.i[1] = g(5) as i64;
            a.d[3] = f64::from_bits(g(6));
            ap_op(200, &mut a)?;
            out[0] = a.d[0].to_bits();
            out[1] = a.d[1].to_bits();
        }
        126 => match g(3) {
            0 => {
                a.u[0] = 8;
                a.p[0] = u2p(g(0));
                ap_op(201, &mut a)?;
                out[0] = a.u[0];
            }
            1 => {
                a.u[0] = 5;
                a.p[0] = u2p(g(0));
                out[0] = ap_host::ap_q(11, &mut a);
            }
            2 => {
                a.u[0] = 15;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                a.p[2] = u2p(g(2));
                ap_op(200, &mut a)?;
            }
            3 => {
                a.u[0] = 16;
                ap_op(200, &mut a)?;
                out[0] = a.d[0].to_bits();
            }
            4 => {
                a.u[0] = 17;
                a.p[0] = u2p(g(0));
                a.u[1] = g(1);
                ap_op(200, &mut a)?;
                out[0] = a.u[0];
            }
            5 => {
                a.u[0] = 18;
                a.p[0] = u2p(g(0));
                ap_op(200, &mut a)?;
                out[0] = a.u[0];
            }
            6 => {
                a.u[0] = 19;
                a.p[0] = u2p(g(0));
                a.p[1] = u2p(g(1));
                ap_op(200, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            7 => {
                a.u[0] = 20;
                a.p[0] = u2p(g(0));
                ap_op(200, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            8 => {
                a.u[0] = 6;
                a.p[0] = u2p(g(0));
                a.i[0] = g(1) as i64;
                ap_op(7, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            9 => {
                a.u[0] = 9;
                ap_op(201, &mut a)?;
                let lim_kb = a.u[0] / 1024;
                let msg = format!(
                    "{:.0} groups need {:.0} kB, a hash aggregate gets {lim_kb} kB",
                    f64::from_bits(g(0)),
                    f64::from_bits(g(1))
                );
                if let Ok(cs) = CString::new(msg) {
                    out[0] = mem_op(
                        4,
                        cs.as_ptr().cast_mut().cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                    )? as usize as u64;
                }
            }
            10 => {
                a.u[0] = 5;
                a.p[0] = c"%s() OVER is not an aggregate: only aggregates over the whole set are computed with the top-N".as_ptr().cast_mut().cast();
                a.p[1] = u2p(g(1));
                ap_op(7, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
            _ => {
                a.u[0] = 5;
                a.p[0] = if g(0) != 0 {
                    u2p(g(0))
                } else {
                    c"%s OVER () is not an aggregate the scan computes over its arguments and filter".as_ptr().cast_mut().cast()
                };
                a.p[1] = u2p(g(1));
                ap_op(7, &mut a)?;
                out[0] = a.p[0] as usize as u64;
            }
        },
        _ => {}
    }
    Ok(out)
}
