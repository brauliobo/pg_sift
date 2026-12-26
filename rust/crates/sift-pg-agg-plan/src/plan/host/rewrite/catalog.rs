//! Catalog / stats / planner `pg_try` arms (`op >= 59`) for `agg::plan::host::rewrite`.
#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{SiftApArgs, ap_op, mem_op};
use core::ptr;
use sift_host::SiftError;
use std::ffi::CString;

fn catalog_call(
    op: u32,
    words: &[u64],
    pointers: &[u64],
    ints: &[i64],
    costs: &[f64],
) -> Result<SiftApArgs, SiftError> {
    let mut a = SiftApArgs::default();
    a.u[..words.len()].copy_from_slice(words);
    for (slot, &value) in a.p.iter_mut().zip(pointers) {
        *slot = u2p(value);
    }
    a.i[..ints.len()].copy_from_slice(ints);
    a.d[..costs.len()].copy_from_slice(costs);
    ap_op(op, &mut a)?;
    Ok(a)
}

fn oid_word(op: u32, sub: u64, oid: u64, index: usize) -> Result<u64, SiftError> {
    if oid == 0 {
        return Ok(0);
    }
    Ok(catalog_call(op, &[sub, oid], &[], &[], &[])?.u[index])
}

pub fn pg_try_cat(op: u32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| args.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match op {
        59 => {
            let a = catalog_call(102, &[0, g(0), g(1), g(2)], &[], &[], &[])?;
            out[0..3].copy_from_slice(&a.u[0..3]);
        }
        68 => {
            let a = catalog_call(100, &[], &[g(0)], &[], &[])?;
            out[0] = a.u[0];
            out[1] = a.i[0] as u64;
            out[2] = a.u[1];
        }
        69 => {
            if g(0) != 0 {
                let a = catalog_call(102, &[5, g(0)], &[], &[], &[])?;
                out[0] = a.p[0] as u64;
                out[1] = a.u[0];
                out[2] = a.u[1];
            }
        }
        70 | 71 => {
            if g(0) != 0 {
                let a = catalog_call(102, &[4, g(0)], &[], &[], &[])?;
                if op == 70 {
                    out.copy_from_slice(&a.u[..4]);
                } else {
                    out[..2].copy_from_slice(&[a.p[0] as u64, a.u[4]]);
                }
            }
            if op == 71 {
                out[2] = oid_word(102, 5, g(1), 2)?;
                out[3] = oid_word(101, 9, g(2), 0)?;
            }
        }
        72 => {
            if g(0) != 0 && g(1) != 0 {
                out[0] = catalog_call(102, &[8, g(0), g(1)], &[], &[], &[])?.u[0];
                out[1] = catalog_call(102, &[9, g(0), g(1)], &[], &[], &[])?.u[0];
            }
            if g(0) != 0 && g(2) != 0 {
                let a = catalog_call(102, &[2, g(0), g(2)], &[], &[], &[])?;
                out[2] = (a.u[0] >> 1) & 1;
                out[3] = a.u[0] & 1;
            }
        }
        73 => {
            let a = match g(4) {
                0 => {
                    catalog_call(102, &[10, g(0), g(1), g(2)], &[], &[g(3) as i64], &[])?
                }
                1 => {
                    catalog_call(102, &[12, g(0), g(1)], &[], &[], &[])?
                }
                2 => {
                    catalog_call(101, &[4, g(0), g(1)], &[], &[], &[])?
                }
                _ => {
                    catalog_call(102, &[7, g(2), g(3), u64::from(g(0) != 0)], &[g(1)], &[], &[])?
                }
            };
            out[0] = a.u[0];
        }
        75 => {
            let a = catalog_call(102, &[1, g(0)], &[], &[], &[])?;
            out[0] = a.u[0];
            out[1] = a.u[1];
        }
        77 => out[0] = catalog_call(102, &[6, g(1)], &[g(0)], &[], &[])?.u[0],
        78 => match g(4) {
            0 => {
                if g(0) != 0 {
                    let a = catalog_call(101, &[1, g(0)], &[], &[], &[])?;
                    out[0..4].copy_from_slice(&a.u[0..4]);
                }
            }
            1 => {
                if g(0) != 0 && g(1) != 0 {
                    out[0] = catalog_call(103, &[4, g(0)], &[], &[g(1) as i64], &[])?.u[0];
                }
                out[1] = oid_word(101, 1, g(2), 6)?;
                out[2] = oid_word(101, 5, g(3), 0)?;
                out[3] = oid_word(103, 7, g(0), 0)?;
            }
            3 => {
                out[0] = oid_word(101, 11, g(0), 0)?;
            }
            _ => {
                if g(0) != 0 {
                    out[0] = catalog_call(103, &[14, g(0)], &[], &[], &[])?.p[0] as u64;
                        out[1] = catalog_call(103, &[5, g(0)], &[], &[], &[])?.u[0];
                }
            }
        },
        80 => {
            let a = catalog_call(103, &[0, g(0)], &[], &[g(1) as i64], &[])?;
            out[0] = a.u[0];
            out[1] = a.i[0] as u64;
            out[2] = a.u[1];
        }
        81 => {
            let a = catalog_call(101, &[0, g(0)], &[], &[], &[])?;
            out[0] = a.i[0] as u64;
            out[1] = a.u[0];
            out[2] = a.u[1];
            out[3] = a.i[1] as u64;
        }
        83 => {
            let a = catalog_call(103, &[1, g(0)], &[], &[g(1) as i64], &[])?;
            if g(2) == 1 {
                out[0..4].copy_from_slice(&a.u[0..4]);
            } else {
                out[0] = a.u[4];
                out[1] = a.p[0] as u64;
                out[2] = a.u[5];
            }
        }
        84 => {
            let a = catalog_call(104, &[if g(0) == 0 { 1 } else { 0 }, g(1)], &[], &[], &[])?;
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
            let a = catalog_call(103, &[2, g(1), g(3), g(5), g(6), g(7)], &[], &[i64::from(g(0) != 0), g(2) as i64, g(4) as i64], &[])?;
            out[0..3].copy_from_slice(&a.u[0..3]);
        }
        86 => match g(0) {
            0 => out[0] = catalog_call(106, &[13, g(1), g(2), g(3)], &[], &[], &[])?.u[0],
            1 => out[0] = catalog_call(106, &[14, g(1), g(2), g(3), g(4)], &[], &[], &[])?.u[0],
            _ => out[0] = catalog_call(106, &[15, g(2), g(3)], &[g(1)], &[], &[])?.i[0] as u64,
        },
        87 => match g(0) {
            0 => out[0] = catalog_call(106, &[2, g(1), g(2)], &[], &[i64::from(g(3) != 0), g(4) as i64], &[])?.u[0],
            1 => out[0] = catalog_call(106, &[3, g(1)], &[], &[i64::from(g(2) != 0), g(3) as i64], &[])?.u[0],
            2 => out[0] = catalog_call(106, &[4, g(1), g(2)], &[], &[i64::from(g(3) != 0), g(4) as i64], &[])?.u[0],
            3 => out[0] = catalog_call(108, &[0, g(1)], &[], &[], &[])?.u[0],
            _ => out[0] = catalog_call(106, &[12], &[g(1)], &[g(2) as i64], &[])?.p[0] as u64,
        },
        88 => out[0] = catalog_call(107, &[2, g(3), g(5)], &[g(0), if g(6) != 0 { g(1) } else { 0 }], &[g(2) as i64, g(4) as i64], &[])?.p[0] as u64,
        89 => out[0] = catalog_call(108, &[1, g(1), g(2), g(3)], &[g(0)], &[], &[])?.u[0],
        91 => {
            let a = catalog_call(106, &[6, g(0)], &[], &[], &[])?;
            out[0] = a.p[0] as u64;
            out[1] = a.u[0];
        }
        93 => out[0] = catalog_call(106, &[5, g(0)], &[], &[i64::from(g(1) != 0), g(2) as i64], &[])?.u[0],
        94 => match g(0) {
            0 => out[0] = catalog_call(103, &[20, g(1)], &[], &[1], &[])?.p[0] as u64,
            1 => {
                catalog_call(103, &[12], &[g(1)], &[0], &[])?;
            }
            2 => {
                catalog_call(201, &[20], &[g(3), g(1), g(2)], &[], &[])?;
            }
            3 => {
                catalog_call(201, &[21], &[g(3), g(1)], &[g(2) as i64], &[])?;
            }
            _ => {
                catalog_call(201, &[22], &[g(3), g(1), g(2)], &[], &[])?;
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
            let mut a = SiftApArgs::default();
            a.p[..3].copy_from_slice(&[u2p(g(0)), u2p(g(1)), u2p(g(2))]);
            a.p[3] = u2p(g(3));
            a.u[0] = 4 + g(6).min(3);
            match g(6) {
                0 => a.d[0] = f64::from_bits(g(4)),
                1 => {
                    a.i[0] = g(4) as i64;
                    a.d[0] = f64::from_bits(g(5));
                }
                2 => {}
                _ => {
                    a.u[1] = u64::from(g(3) != 0);
                    a.p[3] = u2p(g(4));
                    a.p[4] = u2p(g(5));
                }
            }
            ap_op(200, &mut a)?;
            out[0] = a.p[0] as u64;
        }
        99 | 100 => out[0] = catalog_call(200, &[if op == 99 { 8 } else { 9 }, g(4)], &[g(0), g(1), g(2), g(3), g(5), g(6)], &[], &[f64::from_bits(g(7))])?.p[0] as u64,
        103 => match g(3) {
            0 => {
                catalog_call(200, &[0], &[g(0), g(1)], &[], &[])?;
            }
            1 => {
                catalog_call(200, &[2], &[g(0)], &[], &[])?;
            }
            2 => out[0] = catalog_call(200, &[3], &[g(0), g(1)], &[], &[])?.i[0] as u64,
            3 => out[0] = catalog_call(105, &[2], &[], &[], &[f64::from_bits(g(0))])?.d[0].to_bits(),
            4 => out[0] = catalog_call(201, &[5], &[g(0), g(1)], &[], &[])?.u[0],
            5 => out[0] = catalog_call(201, &[7], &[g(0), g(1), g(2)], &[], &[])?.p[0] as u64,
            6 => out[0] = catalog_call(200, &[11], &[g(0)], &[], &[])?.p[0] as u64,
            7 => {
                catalog_call(200, &[13], &[g(0), g(1)], &[], &[])?;
            }
            8 => out[0] = catalog_call(105, &[3], &[g(0), g(1)], &[], &[f64::from_bits(g(2))])?.d[0].to_bits(),
            _ => out[0] = catalog_call(201, &[9], &[], &[], &[])?.u[0],
        },
        108 => {
            let a = catalog_call(201, &[6], &[g(0), g(1)], &[], &[])?;
            out[0] = a.u[0];
            out[1] = a.i[0] as u64;
        }
        112 => {
            let a = catalog_call(105, &[4], &[g(0), g(1)], &[], &[])?;
            out[0] = a.d[0].to_bits();
            out[1] = a.d[1].to_bits();
        }
        114 => out[0] = catalog_call(105, &[5, g(0)], &[], &[], &[])?.d[0].to_bits(),
        116 => match g(4) {
            0 => out[0] = catalog_call(201, &[0], &[g(0)], &[g(1) as i64], &[])?.p[0] as u64,
            1 => out[0] = catalog_call(201, &[1], &[g(0), g(1)], &[], &[])?.p[0] as u64,
            2 => out[0] = catalog_call(201, &[2, g(1)], &[g(0)], &[], &[])?.p[0] as u64,
            3 => out[0] = catalog_call(201, &[4], &[g(0), g(1)], &[], &[])?.p[0] as u64,
            4 => {
                out[0] = ap_host::ast_op(49, u2p(g(0)), u2p(g(1)), u2p(g(2)), 0, 0, 0, 0)?.p[0]
                    as u64
            }
            5 => out[0] = catalog_call(4, &[55], &[g(1), g(0), g(2), g(3)], &[], &[])?.p[0] as u64,
            6 => {
                out[0] =
                    ap_host::ast_op(16, u2p(g(0)), u2p(g(1)), ptr::null_mut(), 0, 0, 0, 0)?.u[0]
            }
            7 => {
                out[0] =
                    ap_host::ast_op(54, u2p(g(0)), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p
                        [0] as u64
            }
            _ => out[0] = catalog_call(201, &[3, g(0)], &[g(1)], &[], &[])?.p[0] as u64,
        },
        124 => out[0] = catalog_call(201, &[11], &[g(0)], &[g(1) as i64], &[])?.p[0] as u64,
        125 => {
            let a = catalog_call(200, &[14], &[g(0)], &[g(3) as i64, g(5) as i64], &[f64::from_bits(g(1)), f64::from_bits(g(2)), f64::from_bits(g(4)), f64::from_bits(g(6))])?;
            out[0] = a.d[0].to_bits();
            out[1] = a.d[1].to_bits();
        }
        126 => match g(3) {
            0 => out[0] = catalog_call(201, &[8], &[g(0)], &[], &[])?.u[0],
            1 => {
                let mut a = SiftApArgs::default();
                a.u[0] = 5;
                a.p[0] = u2p(g(0));
                out[0] = ap_host::ap_q(11, &mut a);
            }
            2 => {
                catalog_call(200, &[15], &[g(0), g(1), g(2)], &[], &[])?;
            }
            3 => out[0] = catalog_call(200, &[16], &[], &[], &[])?.d[0].to_bits(),
            4 => out[0] = catalog_call(200, &[17, g(1)], &[g(0)], &[], &[])?.u[0],
            5 => out[0] = catalog_call(200, &[18], &[g(0)], &[], &[])?.u[0],
            6 => out[0] = catalog_call(200, &[19], &[g(0), g(1)], &[], &[])?.p[0] as u64,
            7 => out[0] = catalog_call(200, &[20], &[g(0)], &[], &[])?.p[0] as u64,
            8 => out[0] = catalog_call(7, &[6], &[g(0)], &[g(1) as i64], &[])?.p[0] as u64,
            9 => {
                let a = catalog_call(201, &[9], &[], &[], &[])?;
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
                    )? as u64;
                }
            }
            10 => out[0] = catalog_call(7, &[5], &[c"%s() OVER is not an aggregate: only aggregates over the whole set are computed with the top-N".as_ptr() as u64, g(1)], &[], &[])?.p[0] as u64,
            _ => {
                let msg = if g(0) != 0 {
                    u2p(g(0))
                } else {
                    c"%s OVER () is not an aggregate the scan computes over its arguments and filter".as_ptr().cast_mut().cast()
                };
                out[0] = catalog_call(7, &[5], &[msg as u64, g(1)], &[], &[])?.p[0] as u64;
            }
        },
        _ => {}
    }
    Ok(out)
}
