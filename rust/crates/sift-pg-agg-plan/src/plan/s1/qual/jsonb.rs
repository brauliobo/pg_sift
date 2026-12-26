#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;
use crate::plan::host::client::list_length;
use crate::plan::host::inlines::{guc_args, host_op, pack, read_fields, scalar_op, unary_ast};

pub fn jsonb_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let [a0, a1, a2, a3, a4, _] = io.a;
    let i1 = io.i[1];
    let mut ap = SiftApArgs::default();
    match sub {
        0 => Ok(u64::from(
            node_tags(u2p(a0), false).1 == 37
                && fd_get(u2p(a0), FD_SUBSCRIPTINGREF_REFCONTAINERTYPE) == 3802,
        )),
        1 => {
            read_fields!(
                u2p(a0),
                rid = FD_SIFTAGGREL_RELID,
                tbl = FD_SIFTAGGREL_TABLE,
                idx = FD_SIFTAGGREL_INDEX,
                cr = FD_SIFTAGGREL_COLREL,
                ops = FD_SIFTAGGREL_OPS
            );
            if i1 != 0 {
                if tbl != 0 {
                    let [natts, anl] = fd_batch(
                        u2p(tbl),
                        [FD_SIFTSTORESCHEMA_NATTS, FD_SIFTSTORESCHEMA_ATT_NLEAVES],
                    );
                    io.out[1] = (natts as i64 + 1) as u64;
                    Ok(anl)
                } else {
                    let [nc, ik] = fd_batch(
                        u2p(idx),
                        [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_INDEXKEYS],
                    );
                    io.out[1..4].copy_from_slice(&[
                        nc,
                        fd_get(u2p(cr), FD_SIFTCOLREL_JSON),
                        (nc as i64 + 1) as u64,
                    ]);
                    Ok(ik)
                }
            } else {
                let jb = fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB);
                let mut oa = SiftApArgs::default();
                oa.u[0] = 11;
                oa.p[0] = u2p(ops);
                ap_q(11, &mut oa);
                let g6 = guc_args(6);
                let ncr = (g6.u[6] >> 6) & 1;
                io.out[1] = u64::from(jb != 0);
                io.out[2] =
                    u64::from((oa.u[2] & (1 << 15)) != 0 || (jb != 0 && (oa.u[2] & 2) != 0));
                io.out[3] = if tbl != 0 {
                    fd_get(u2p(tbl), FD_SIFTSTORESCHEMA_LEAVES)
                } else {
                    fd_get(u2p(cr), FD_SIFTCOLREL_SCHEMA)
                };
                Ok((rid & 0xFFFF_FFFF) | (u64::from(tbl != 0) << 32) | (ncr << 33))
            }
        }
        3 => {
            host_op!(ap, 106, u = [12], p = [u2p(a0)], i = [a1 as i64])?;
            Ok(p2u(ap.p[0]))
        }
        4 => {
            let s = mem_op(5, u2p(a0), ptr::null_mut(), ptr::null_mut(), a1, 0, 0)?;
            ap.u[0] = 12;
            ap.p[0] = s;
            Ok(p2u(make_node_op(&mut ap)?))
        }
        5 => {
            ap.u[0] = 13;
            ap.i[0] = i1;
            Ok(p2u(make_node_op(&mut ap)?))
        }
        6 => {
            ap.u[0] = 3;
            ap.p[0] = u2p(a0);
            let s = ap_q(11, &mut ap);
            let len = if s == 0 {
                0
            } else {
                unsafe { CStr::from_ptr(u2p(s).cast()) }.to_bytes().len()
            };
            io.out[1] = len as u64;
            Ok(s)
        }
        7 => {
            let tag = node_tags(u2p(a0), false).1;
            if tag == 37 {
                read_fields!(
                    u2p(a0),
                    re = FD_SUBSCRIPTINGREF_REFEXPR,
                    ui = FD_SUBSCRIPTINGREF_REFUPPERINDEXPR,
                    ae = FD_SUBSCRIPTINGREF_REFASSGNEXPR,
                    li = FD_SUBSCRIPTINGREF_REFLOWERINDEXPR,
                    ct = FD_SUBSCRIPTINGREF_REFCONTAINERTYPE
                );
                io.out[1..4].copy_from_slice(&[re, ui, u64::from(ae != 0 || li != 0)]);
                Ok(ct | (1u64 << 32))
            } else if tag == 46 {
                io.out[2] = fd_get(u2p(a0), FD_ARRAYEXPR_ELEMENTS);
                Ok(2u64 << 32)
            } else {
                Ok(0)
            }
        }
        8 => {
            let [ct, cv] = fd_batch(u2p(a0), [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
            if ct == 25 {
                host_op!(ap, 106, u = [11, cv])?;
                let len = if ap.p[0].is_null() {
                    0
                } else {
                    unsafe { CStr::from_ptr(ap.p[0].cast()) }.to_bytes().len()
                };
                io.out[1] = len as u64;
                Ok(p2u(ap.p[0]))
            } else if ct == 1009 {
                host_op!(ap, 107, u = [0, cv])?;
                let nd = ap.i[0] as i32;
                io.out[1] = if nd > 0 { ap.i[1] as u64 } else { 0 };
                Ok(nd as u32 as u64)
            } else {
                host_op!(ap, 109, u = [0, cv])?;
                if (ap.u[0] & 4) != 0 && !ap.p[1].is_null() {
                    let mut na = SiftApArgs::default();
                    host_op!(na, 107, u = [3], p = [ap.p[1]])?;
                    io.out[1..3].copy_from_slice(&[na.u[0], na.i[0] as u64]);
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
        }
        9 => Ok(u64::from(crate::plan::host::inlines::agg_coll_det(a0)?)),
        10 => {
            host_op!(ap, 102, u = [4, a0])?;
            Ok(ap.u[0])
        }
        11 => {
            let cv = read::const_value(a0);
            host_op!(ap, 107, u = [0, cv])?;
            let mut da = SiftApArgs::default();
            host_op!(
                da,
                107,
                u = [1, 25],
                p = [ap.p[0]],
                i = [-1, 0, b'i' as i64]
            )?;
            let n = da.i[0];
            if i1 < 0 || i1 >= n {
                return Ok(0);
            }
            // SAFETY: `da.p[1]` is `bool[n]` and `da.p[0]` is `Datum[n]` from `deconstruct_array`.
            let isnull = unsafe { *da.p[1].cast::<bool>().add(i1 as usize) };
            if isnull {
                return Ok(0);
            }
            let d = unsafe { *da.p[0].cast::<u64>().add(i1 as usize) };
            let ta = scalar_op(106, &[11, d])?;
            let len = if ta.p[0].is_null() {
                0
            } else {
                unsafe { CStr::from_ptr(ta.p[0].cast()) }.to_bytes().len()
            };
            io.out[1..3].copy_from_slice(&[p2u(ta.p[0]), len as u64]);
            Ok(1)
        }
        12 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2], i = [i1]);
            let r = op_d(8, ap)?;
            io.out[1..3].copy_from_slice(&[r.u[1], r.u[2]]);
            Ok(r.u[0])
        }
        13 => {
            host_op!(ap, 102, u = [10, a0, a1, a2], i = [a3 as i16 as i64])?;
            Ok(ap.u[0])
        }
        14 => {
            fd_set(u2p(a0), FD_OPEXPR_OPNO, a1);
            fd_set(u2p(a0), FD_OPEXPR_OPFUNCID, 0);
            let _ = unary_ast(32, u2p(a0), 0)?;
            Ok(0)
        }
        17 => {
            host_op!(ap, 109, u = [4], p = [u2p(a0)])?;
            Ok(ap.u[0])
        }
        18 => {
            let mut lit = ApLit {
                kind: 0,
                b: false,
                num: ptr::null_mut(),
                s: ptr::null(),
                len: 0,
            };
            host_op!(
                ap,
                109,
                u = [6],
                p = [u2p(a0), (&mut lit as *mut ApLit).cast()]
            )?;
            if ap.u[0] == 0 {
                return Ok((-1i64) as u64);
            }
            match lit.kind {
                b'z' => Ok(0),
                b's' => {
                    io.out[2] = p2u(lit.s.cast());
                    io.out[3] = lit.len as u32 as u64;
                    Ok(1)
                }
                b'b' => {
                    io.out[2] = u64::from(lit.b);
                    Ok(2)
                }
                b'n' => {
                    let mut na = SiftApArgs::default();
                    host_op!(na, 107, u = [3], p = [lit.num])?;
                    io.out[1..3].copy_from_slice(&[na.u[0], na.i[0] as u64]);
                    Ok(3)
                }
                _ => Ok((-1i64) as u64),
            }
        }
        19 => {
            let mut it_a = SiftApArgs::default();
            host_op!(it_a, 109, u = [1], p = [u2p(a0)])?;
            let mut nx = SiftApArgs::default();
            host_op!(nx, 109, u = [2], p = [it_a.p[0]], i = [1])?;
            // WJB_BEGIN_OBJECT == 6 in PG jsonb.h; check non-empty via container header != 0
            // SAFETY: `a0` is `JsonbContainer *` whose first u32 has `JB_CMASK = 0x0FFFFFFF` count.
            let cnt = unsafe { *u2p(a0).cast::<u32>() } & 0x0FFF_FFFF;
            if cnt != 0 && nx.i[0] == 6 {
                // SAFETY: `a1` is `*mut *mut JsonbIterator`.
                unsafe { *u2p(a1).cast::<*mut c_void>() = nx.p[0] };
                Ok(1)
            } else {
                Ok(0)
            }
        }
        20 => {
            // SAFETY: `a0` is `*mut *mut JsonbIterator`.
            let it = unsafe { *u2p(a0).cast::<*mut c_void>() };
            let mut ka = SiftApArgs::default();
            host_op!(ka, 109, u = [2], p = [it], i = [1])?;
            // WJB_KEY == 1
            if ka.i[0] != 1 {
                unsafe { *u2p(a0).cast::<*mut c_void>() = ka.p[0] };
                return Ok(0);
            }
            let (ks, klen) = (ka.p[1], ka.i[2]);
            let mut va = SiftApArgs::default();
            host_op!(va, 109, u = [2], p = [ka.p[0], u2p(a1)], i = [1])?;
            unsafe { *u2p(a0).cast::<*mut c_void>() = va.p[0] };
            io.out[1..3].copy_from_slice(&[p2u(ks), klen as u32 as u64]);
            // jbvBinary == 18
            io.out[3] = if va.i[1] == 18 {
                if (va.u[0] & 1) != 0 { p2u(va.p[1]) } else { 1 }
            } else {
                0
            };
            Ok(1)
        }
        21 => {
            host_op!(ap, 109, u = [0, read::const_value(a0)])?;
            io.out[1..3].copy_from_slice(&[u64::from((ap.u[0] & 2) != 0), ap.i[0] as u64]);
            Ok(p2u(ap.p[0]))
        }
        22 => {
            host_op!(ap, 109, u = [0, read::const_value(a0)], p[2] = [u2p(a1)])?;
            Ok(u64::from((ap.u[0] & 8) != 0))
        }
        23 => Ok(bms_q(
            2,
            u2p(fd_get(u2p(a0), FD_SIFTAGGREL_NOTNULL)),
            ptr::null(),
            i1,
        )),
        24 => {
            if i1 == 0 {
                let vars = if a2 != 0 {
                    let mut va = SiftApArgs::default();
                    host_op!(va, 109, u = [15], p = [u2p(a2)])?;
                    if va.u[0] == 0 {
                        return Ok(0);
                    }
                    va.p[0]
                } else {
                    ptr::null_mut()
                };
                let jp = scalar_op(109, &[8, read::const_value(a0)])?;
                // JSONPATH_LAX == 0x80000000
                if (jp.u[0] & 0x8000_0000) != 0 {
                    return Ok(0);
                }
                let mut ia = SiftApArgs::default();
                host_op!(ia, 109, u = [9], p = [jp.p[0], u2p(a1)])?;
                io.out[1] = p2u(vars);
                Ok(1)
            } else if i1 == 1 {
                let mut na = SiftApArgs::default();
                host_op!(na, 109, u = [10], p = [u2p(a0), u2p(a1)])?;
                if na.u[0] == 0 {
                    return Ok(0);
                }
                // ap_jpi_code: 2 == jpiKey, 3 == jpiFilter, 1 == jpiRoot
                if na.i[0] == 2 {
                    let mut sa = SiftApArgs::default();
                    host_op!(sa, 109, u = [13], p = [u2p(a1)])?;
                    io.out[1..3].copy_from_slice(&[p2u(sa.p[0]), sa.i[0] as u32 as u64]);
                    let sz = scalar_op(109, &[7])?;
                    // SAFETY: `a0` and `a1` are valid `JsonPathItem *` of size `sz.u[2]`.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            u2p(a1).cast::<u8>(),
                            u2p(a0).cast::<u8>(),
                            sz.u[2] as usize,
                        )
                    };
                    Ok(1)
                } else {
                    let mut hn = SiftApArgs::default();
                    host_op!(hn, 109, u = [16], p = [u2p(a1)])?;
                    // ap_jpi_code: 1 == jpiRoot, 4 == jpiFilter
                    Ok(if na.i[1] != 1 && na.i[0] == 4 && hn.u[0] == 0 {
                        2
                    } else {
                        0
                    })
                }
            } else {
                let mut cmp = [0u64; 16];
                let mut lhs = [0u64; 16];
                let mut rhs = [0u64; 16];
                let mut ga = SiftApArgs::default();
                host_op!(ga, 109, u = [11], p = [u2p(a0), cmp.as_mut_ptr().cast()])?;
                // ap_jpi_code: 9 == jpiEqual, 10 == jpiNotEqual
                let is_eq = ga.i[0] == 9;
                let is_ne = ga.i[0] == 10;
                if !is_eq && !is_ne {
                    return Ok(0);
                }
                let mut lr = SiftApArgs::default();
                host_op!(
                    lr,
                    109,
                    u = [12],
                    p = [
                        cmp.as_mut_ptr().cast(),
                        lhs.as_mut_ptr().cast(),
                        rhs.as_mut_ptr().cast()
                    ]
                )?;
                let mut lit = ApLit {
                    kind: 0,
                    b: false,
                    num: ptr::null_mut(),
                    s: ptr::null(),
                    len: 0,
                };
                let try_side = |cur: *mut c_void,
                                cur_code: i64,
                                val: *mut c_void,
                                lit: &mut ApLit|
                 -> Result<bool, SiftError> {
                    if cur_code != 8 {
                        return Ok(false); // 8 == jpiCurrent
                    }
                    let mut hn = SiftApArgs::default();
                    host_op!(hn, 109, u = [16], p = [cur])?;
                    if hn.u[0] != 0 {
                        return Ok(false);
                    }
                    let mut la = SiftApArgs::default();
                    host_op!(
                        la,
                        109,
                        u = [18],
                        p = [val, u2p(a1), (lit as *mut ApLit).cast()]
                    )?;
                    Ok(la.u[0] != 0)
                };
                if !try_side(
                    lhs.as_mut_ptr().cast(),
                    lr.i[0],
                    rhs.as_mut_ptr().cast(),
                    &mut lit,
                )? && !try_side(
                    rhs.as_mut_ptr().cast(),
                    lr.i[1],
                    lhs.as_mut_ptr().cast(),
                    &mut lit,
                )? {
                    return Ok(0);
                }
                // SAFETY: `a2` is `*mut [u64; 8]`.
                let o = unsafe { core::slice::from_raw_parts_mut(u2p(a2).cast::<u64>(), 8) };
                o[1] = u64::from(is_ne);
                o[2] = u64::from(lit.kind);
                if lit.kind == b'n' {
                    let mut na = SiftApArgs::default();
                    host_op!(na, 107, u = [3], p = [lit.num])?;
                    o[3] = na.u[0];
                    o[4] = na.i[0] as u64;
                } else {
                    o[3] = 0;
                    o[4] = 0;
                }
                o[5] = if lit.kind == b's' {
                    p2u(lit.s.cast())
                } else {
                    0
                };
                o[6] = if lit.kind == b's' {
                    lit.len as u32 as u64
                } else {
                    0
                };
                o[7] = u64::from(lit.b);
                Ok(1)
            }
        }
        25 => {
            if unary_ast(3, u2p(a0), 0)?.u[0] != 0 {
                Ok(p2u(unary_ast(39, u2p(a0), 0)?.p[0]))
            } else {
                Ok(0)
            }
        }
        26 => {
            let mut oa = SiftApArgs::default();
            host_op!(
                oa,
                102,
                u = [7, 3802, 25, 1],
                p = [c"->".as_ptr().cast_mut().cast()]
            )?;
            ap.u[0] = 3;
            ap.u[1] = oa.u[0];
            ap.u[2] = 3802;
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            Ok(p2u(make_node_op(&mut ap)?))
        }
        27 => {
            let mut ty: u32 = 0;
            let r = tfn(144, u2p(a0), &[a1, a2, p2u((&mut ty as *mut u32).cast())])?;
            io.out[1] = u64::from(ty);
            Ok(r)
        }
        31 => {
            let tag = node_tags(u2p(a0), false).1;
            if tag == 33 {
                Ok(fd_get(u2p(a0), FD_COERCEVIAIO_ARG))
            } else if tag == 10 {
                let [ff, args] = fd_batch(u2p(a0), [FD_FUNCEXPR_FUNCFORMAT, FD_FUNCEXPR_ARGS]);
                if ff != 0 && list_length(u2p(args)) == 1 {
                    Ok(list_ptr(u2p(args), 0))
                } else {
                    Ok(0)
                }
            } else {
                Ok(0)
            }
        }
        33 => {
            if node_tags(u2p(a0), false).1 == 21
                && bms_q(
                    0,
                    u2p(fd_get(u2p(a0), FD_PLACEHOLDERVAR_PHNULLINGRELS)),
                    ptr::null(),
                    0,
                ) != 0
            {
                Ok(fd_get(u2p(a0), FD_PLACEHOLDERVAR_PHEXPR))
            } else {
                Ok(0)
            }
        }
        34 => {
            let mut sa = SiftApArgs::default();
            sa.u[0] = 3;
            sa.p[0] = u2p(a1);
            let ks = ap_q(11, &mut sa);
            host_op!(ap, 109, u = [19], p = [u2p(a0), u2p(ks)])?;
            io.out[1] = ap.u[0];
            Ok(p2u(ap.p[0]))
        }
        37 => {
            pack!(ap, p = [a0, a3, a4].map(u2p), u[1] = [a1, a2]);
            let _ = op_d(9, ap)?;
            Ok(0)
        }
        _ => {
            fd_set(u2p(a0), FD_OPEXPR_ARGS, a1);
            Ok(a0)
        }
    }
}
