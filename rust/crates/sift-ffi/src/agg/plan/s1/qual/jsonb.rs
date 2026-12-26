#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;

pub(crate) fn jsonb_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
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
            let [rid, tbl, idx, cr, ops] = fd_batch(
                u2p(a0),
                [
                    FD_SIFTAGGREL_RELID,
                    FD_SIFTAGGREL_TABLE,
                    FD_SIFTAGGREL_INDEX,
                    FD_SIFTAGGREL_COLREL,
                    FD_SIFTAGGREL_OPS,
                ],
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
                    io.out[1] = nc;
                    io.out[2] = fd_get(u2p(cr), FD_SIFTCOLREL_JSON);
                    io.out[3] = (nc as i64 + 1) as u64;
                    Ok(ik)
                }
            } else {
                let jb = if ops != 0 {
                    fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB)
                } else {
                    0
                };
                let mut oa = SiftApArgs::default();
                oa.u[0] = 11;
                oa.p[0] = u2p(ops);
                ap_q(11, &mut oa);
                let mut g6 = SiftApArgs::default();
                g6.u[0] = 6;
                ap_q(10, &mut g6);
                let ncr = (g6.u[6] >> 6) & 1;
                io.out[1] = u64::from(jb != 0);
                io.out[2] =
                    u64::from((oa.u[2] & (1 << 15)) != 0 || (jb != 0 && (oa.u[2] & 2) != 0));
                io.out[3] = if tbl != 0 {
                    fd_get(u2p(tbl), FD_SIFTSTORESCHEMA_LEAVES)
                } else if cr != 0 {
                    fd_get(u2p(cr), FD_SIFTCOLREL_SCHEMA)
                } else {
                    0
                };
                Ok((rid & 0xFFFF_FFFF) | (u64::from(tbl != 0) << 32) | (ncr << 33))
            }
        }
        3 => {
            ap.u[0] = 12;
            ap.p[0] = u2p(a0);
            ap.i[0] = a1 as i64;
            ap_op(106, &mut ap)?;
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
                let [re, ui, ae, li, ct] = fd_batch(
                    u2p(a0),
                    [
                        FD_SUBSCRIPTINGREF_REFEXPR,
                        FD_SUBSCRIPTINGREF_REFUPPERINDEXPR,
                        FD_SUBSCRIPTINGREF_REFASSGNEXPR,
                        FD_SUBSCRIPTINGREF_REFLOWERINDEXPR,
                        FD_SUBSCRIPTINGREF_REFCONTAINERTYPE,
                    ],
                );
                io.out[1] = re;
                io.out[2] = ui;
                io.out[3] = u64::from(ae != 0 || li != 0);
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
                ap.u[0] = 11;
                ap.u[1] = cv;
                ap_op(106, &mut ap)?;
                let len = if ap.p[0].is_null() {
                    0
                } else {
                    unsafe { CStr::from_ptr(ap.p[0].cast()) }.to_bytes().len()
                };
                io.out[1] = len as u64;
                Ok(p2u(ap.p[0]))
            } else if ct == 1009 {
                ap.u[0] = 0;
                ap.u[1] = cv;
                ap_op(107, &mut ap)?;
                let nd = ap.i[0] as i32;
                io.out[1] = if nd > 0 { ap.i[1] as u64 } else { 0 };
                Ok(nd as u32 as u64)
            } else {
                ap.u[0] = 0;
                ap.u[1] = cv;
                ap_op(109, &mut ap)?;
                if (ap.u[0] & 4) != 0 && !ap.p[1].is_null() {
                    let mut na = SiftApArgs::default();
                    na.u[0] = 3;
                    na.p[0] = ap.p[1];
                    ap_op(107, &mut na)?;
                    io.out[1] = na.u[0];
                    io.out[2] = na.i[0] as u64;
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
        }
        9 => Ok(u64::from(crate::agg::plan::host::inlines::agg_coll_det(
            a0,
        )?)),
        10 => {
            ap.u[0] = 4;
            ap.u[1] = a0;
            ap_op(102, &mut ap)?;
            Ok(ap.u[0])
        }
        11 => {
            let cv = fd_get(u2p(a0), FD_CONST_CONSTVALUE);
            ap.u[0] = 0;
            ap.u[1] = cv;
            ap_op(107, &mut ap)?;
            let mut da = SiftApArgs::default();
            da.u[0] = 1;
            da.p[0] = ap.p[0];
            da.u[1] = 25;
            da.i[0] = -1;
            da.i[1] = 0;
            da.i[2] = b'i' as i64;
            ap_op(107, &mut da)?;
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
            let mut ta = SiftApArgs::default();
            ta.u[0] = 11;
            ta.u[1] = d;
            ap_op(106, &mut ta)?;
            let len = if ta.p[0].is_null() {
                0
            } else {
                unsafe { CStr::from_ptr(ta.p[0].cast()) }.to_bytes().len()
            };
            io.out[1] = p2u(ta.p[0]);
            io.out[2] = len as u64;
            Ok(1)
        }
        12 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = a2;
            ap.i[0] = i1;
            let r = op_d(8, ap)?;
            io.out[1] = r.u[1];
            io.out[2] = r.u[2];
            Ok(r.u[0])
        }
        13 => {
            ap.u[0] = 10;
            ap.u[1] = a0;
            ap.u[2] = a1;
            ap.u[3] = a2;
            ap.i[0] = a3 as i16 as i64;
            ap_op(102, &mut ap)?;
            Ok(ap.u[0])
        }
        14 => {
            fd_set(u2p(a0), FD_OPEXPR_OPNO, a1);
            fd_set(u2p(a0), FD_OPEXPR_OPFUNCID, 0);
            let _ = ast_op(32, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?;
            Ok(0)
        }
        17 => {
            ap.u[0] = 4;
            ap.p[0] = u2p(a0);
            ap_op(109, &mut ap)?;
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
            ap.u[0] = 6;
            ap.p[0] = u2p(a0);
            ap.p[1] = (&mut lit as *mut ApLit).cast();
            ap_op(109, &mut ap)?;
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
                    na.u[0] = 3;
                    na.p[0] = lit.num;
                    ap_op(107, &mut na)?;
                    io.out[1] = na.u[0];
                    io.out[2] = na.i[0] as u64;
                    Ok(3)
                }
                _ => Ok((-1i64) as u64),
            }
        }
        19 => {
            let mut it_a = SiftApArgs::default();
            it_a.u[0] = 1;
            it_a.p[0] = u2p(a0);
            ap_op(109, &mut it_a)?;
            let mut nx = SiftApArgs::default();
            nx.u[0] = 2;
            nx.p[0] = it_a.p[0];
            nx.i[0] = 1;
            ap_op(109, &mut nx)?;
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
            ka.u[0] = 2;
            ka.p[0] = it;
            ka.i[0] = 1;
            ap_op(109, &mut ka)?;
            // WJB_KEY == 1
            if ka.i[0] != 1 {
                unsafe { *u2p(a0).cast::<*mut c_void>() = ka.p[0] };
                return Ok(0);
            }
            let (ks, klen) = (ka.p[1], ka.i[2]);
            let mut va = SiftApArgs::default();
            va.u[0] = 2;
            va.p[0] = ka.p[0];
            va.p[1] = u2p(a1);
            va.i[0] = 1;
            ap_op(109, &mut va)?;
            unsafe { *u2p(a0).cast::<*mut c_void>() = va.p[0] };
            io.out[1] = p2u(ks);
            io.out[2] = klen as u32 as u64;
            // jbvBinary == 18
            io.out[3] = if va.i[1] == 18 {
                if (va.u[0] & 1) != 0 { p2u(va.p[1]) } else { 1 }
            } else {
                0
            };
            Ok(1)
        }
        21 => {
            ap.u[0] = 0;
            ap.u[1] = fd_get(u2p(a0), FD_CONST_CONSTVALUE);
            ap_op(109, &mut ap)?;
            io.out[1] = u64::from((ap.u[0] & 2) != 0);
            io.out[2] = ap.i[0] as u64;
            Ok(p2u(ap.p[0]))
        }
        22 => {
            ap.u[0] = 0;
            ap.u[1] = fd_get(u2p(a0), FD_CONST_CONSTVALUE);
            ap.p[2] = u2p(a1);
            ap_op(109, &mut ap)?;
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
                    va.u[0] = 15;
                    va.p[0] = u2p(a2);
                    ap_op(109, &mut va)?;
                    if va.u[0] == 0 {
                        return Ok(0);
                    }
                    va.p[0]
                } else {
                    ptr::null_mut()
                };
                let mut jp = SiftApArgs::default();
                jp.u[0] = 8;
                jp.u[1] = fd_get(u2p(a0), FD_CONST_CONSTVALUE);
                ap_op(109, &mut jp)?;
                // JSONPATH_LAX == 0x80000000
                if (jp.u[0] & 0x8000_0000) != 0 {
                    return Ok(0);
                }
                let mut ia = SiftApArgs::default();
                ia.u[0] = 9;
                ia.p[0] = jp.p[0];
                ia.p[1] = u2p(a1);
                ap_op(109, &mut ia)?;
                io.out[1] = p2u(vars);
                Ok(1)
            } else if i1 == 1 {
                let mut na = SiftApArgs::default();
                na.u[0] = 10;
                na.p[0] = u2p(a0);
                na.p[1] = u2p(a1);
                ap_op(109, &mut na)?;
                if na.u[0] == 0 {
                    return Ok(0);
                }
                // ap_jpi_code: 2 == jpiKey, 3 == jpiFilter, 1 == jpiRoot
                if na.i[0] == 2 {
                    let mut sa = SiftApArgs::default();
                    sa.u[0] = 13;
                    sa.p[0] = u2p(a1);
                    ap_op(109, &mut sa)?;
                    io.out[1] = p2u(sa.p[0]);
                    io.out[2] = sa.i[0] as u32 as u64;
                    let mut sz = SiftApArgs::default();
                    sz.u[0] = 7;
                    ap_op(109, &mut sz)?;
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
                    hn.u[0] = 16;
                    hn.p[0] = u2p(a1);
                    ap_op(109, &mut hn)?;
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
                ga.u[0] = 11;
                ga.p[0] = u2p(a0);
                ga.p[1] = cmp.as_mut_ptr().cast();
                ap_op(109, &mut ga)?;
                // ap_jpi_code: 9 == jpiEqual, 10 == jpiNotEqual
                let is_eq = ga.i[0] == 9;
                let is_ne = ga.i[0] == 10;
                if !is_eq && !is_ne {
                    return Ok(0);
                }
                let mut lr = SiftApArgs::default();
                lr.u[0] = 12;
                lr.p[0] = cmp.as_mut_ptr().cast();
                lr.p[1] = lhs.as_mut_ptr().cast();
                lr.p[2] = rhs.as_mut_ptr().cast();
                ap_op(109, &mut lr)?;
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
                    hn.u[0] = 16;
                    hn.p[0] = cur;
                    ap_op(109, &mut hn)?;
                    if hn.u[0] != 0 {
                        return Ok(false);
                    }
                    let mut la = SiftApArgs::default();
                    la.u[0] = 18;
                    la.p[0] = val;
                    la.p[1] = u2p(a1);
                    la.p[2] = (lit as *mut ApLit).cast();
                    ap_op(109, &mut la)?;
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
                    na.u[0] = 3;
                    na.p[0] = lit.num;
                    ap_op(107, &mut na)?;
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
            if ast_op(3, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0] != 0 {
                Ok(p2u(ast_op(
                    39,
                    u2p(a0),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                )?
                .p[0]))
            } else {
                Ok(0)
            }
        }
        26 => {
            let mut oa = SiftApArgs::default();
            oa.u[0] = 7;
            oa.p[0] = c"->".as_ptr().cast_mut().cast();
            oa.u[1] = 3802;
            oa.u[2] = 25;
            oa.u[3] = 1;
            ap_op(102, &mut oa)?;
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
                if ff != 0 && list_q(0, u2p(args), 0, ptr::null_mut(), 0) == 1 {
                    Ok(list_q(1, u2p(args), 0, ptr::null_mut(), 0))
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
            ap.u[0] = 19;
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(ks);
            ap_op(109, &mut ap)?;
            io.out[1] = ap.u[0];
            Ok(p2u(ap.p[0]))
        }
        37 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a3);
            ap.p[2] = u2p(a4);
            ap.u[1] = a1;
            ap.u[2] = a2;
            let _ = op_d(9, ap)?;
            Ok(0)
        }
        _ => {
            fd_set(u2p(a0), FD_OPEXPR_ARGS, a1);
            Ok(a0)
        }
    }
}
