#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;
use crate::plan::host::client::list_length;
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn jsonb_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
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
                    let features = inspect::features(u2p(ops));
                    let g6 = crate::plan::host::snapshot::path_settings();
                    let ncr = (g6.flags >> 6) & 1;
                    io.out[1] = u64::from(jb != 0);
                    io.out[2] = u64::from(
                        (features.json & (1 << 15)) != 0 || (jb != 0 && (features.json & 2) != 0),
                    );
                    io.out[3] = if tbl != 0 {
                        fd_get(u2p(tbl), FD_SIFTSTORESCHEMA_LEAVES)
                    } else {
                        fd_get(u2p(cr), FD_SIFTCOLREL_SCHEMA)
                    };
                    Ok((rid & 0xFFFF_FFFF) | (u64::from(tbl != 0) << 32) | (ncr << 33))
                }
            }
            3 => {
                let ap = pg_leaf::text_with_len(u2p(a0), a1 as i64)?;
                Ok(p2u(ap))
            }
            4 => {
                let s = pg_leaf::duplicate_n(u2p(a0), a1)?;
                Ok(p2u(pg_leaf::make_string(s, 0)?))
            }
            5 => Ok(p2u(pg_leaf::make_integer(i1)?)),
            6 => {
                let s = inspect::string_value(u2p(a0));
                let len = if s == 0 {
                    0
                } else {
                    CStr::from_ptr(u2p(s).cast()).to_bytes().len()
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
                    let ap = pg_leaf::text_cstring(cv)?;
                    let len = if ap.is_null() {
                        0
                    } else {
                        CStr::from_ptr(ap.cast()).to_bytes().len()
                    };
                    io.out[1] = len as u64;
                    Ok(p2u(ap))
                } else if ct == 1009 {
                    let ap = pg_leaf::array_info(cv)?;
                    let nd = ap.dimensions as i32;
                    io.out[1] = if nd > 0 { ap.count as u64 } else { 0 };
                    Ok(nd as u32 as u64)
                } else {
                    let ap = pg_leaf::json_root(cv, core::ptr::null_mut())?;
                    if (ap.flags & 4) != 0 && !ap.numeric.is_null() {
                        let na = pg_leaf::exact_integer(ap.numeric)?;
                        io.out[1..3].copy_from_slice(&[na.exact, na.integer as u64]);
                        Ok(1)
                    } else {
                        Ok(0)
                    }
                }
            }
            9 => Ok(u64::from(crate::plan::host::inlines::agg_coll_det(a0)?)),
            10 => {
                let ap = pg_leaf::operator_info(a0)?;
                Ok(ap.function)
            }
            11 => {
                let cv = read::const_value(a0);
                let ap = pg_leaf::array_info(cv)?;
                let da = pg_leaf::array_values(ap.array, 25, -1, 0, b'i' as i64)?;
                let n = da.count;
                if i1 < 0 || i1 >= n {
                    return Ok(0);
                }
                let isnull = *da.nulls.cast::<bool>().add(i1 as usize);
                if isnull {
                    return Ok(0);
                }
                let d = *da.values.cast::<u64>().add(i1 as usize);
                let ta = pg_leaf::text_cstring(d)?;
                let len = if ta.is_null() {
                    0
                } else {
                    CStr::from_ptr(ta.cast()).to_bytes().len()
                };
                io.out[1..3].copy_from_slice(&[p2u(ta), len as u64]);
                Ok(1)
            }
            12 => {
                pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2], i = [i1]);
                let r = op_d(8, ap)?;
                io.out[1..3].copy_from_slice(&[r.u[1], r.u[2]]);
                Ok(r.u[0])
            }
            13 => {
                let ap = pg_leaf::family_member(a0, a1, a2, a3 as i16 as i64)?;
                Ok(ap)
            }
            14 => {
                fd_set(u2p(a0), FD_OPEXPR_OPNO, a1);
                fd_set(u2p(a0), FD_OPEXPR_OPFUNCID, 0);
                let _ = pg_leaf::ast_set_op(u2p(a0))?;
                Ok(0)
            }
            17 => {
                let ap = pg_leaf::json_datum(u2p(a0))?;
                Ok(ap)
            }
            18 => {
                let mut lit = ApLit {
                    kind: 0,
                    b: false,
                    num: ptr::null_mut(),
                    s: ptr::null(),
                    len: 0,
                };
                let ap = pg_leaf::json_literal(u2p(a0), (&raw mut lit).cast())?;
                if ap == 0 {
                    return Ok((-1i64) as u64);
                }
                match lit.kind {
                    b'z' => Ok(0),
                    b's' => {
                        io.out[2] = p2u(lit.s);
                        io.out[3] = lit.len as u32 as u64;
                        Ok(1)
                    }
                    b'b' => {
                        io.out[2] = u64::from(lit.b);
                        Ok(2)
                    }
                    b'n' => {
                        let na = pg_leaf::exact_integer(lit.num)?;
                        io.out[1..3].copy_from_slice(&[na.exact, na.integer as u64]);
                        Ok(3)
                    }
                    _ => Ok((-1i64) as u64),
                }
            }
            19 => {
                let it_a = pg_leaf::json_iter(u2p(a0))?;
                let nx = pg_leaf::json_next(it_a, core::ptr::null_mut(), 1)?;
                // WJB_BEGIN_OBJECT == 6 in PG jsonb.h; check non-empty via container header != 0
                let cnt = (*u2p(a0).cast::<u32>()) & 0x0FFF_FFFF;
                if cnt != 0 && nx.token == 6 {
                    *u2p(a1).cast::<*mut c_void>() = nx.iterator;
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
            20 => {
                let it = *u2p(a0).cast::<*mut c_void>();
                let ka = pg_leaf::json_next(it, core::ptr::null_mut(), 1)?;
                // WJB_KEY == 1
                if ka.token != 1 {
                    *u2p(a0).cast::<*mut c_void>() = ka.iterator;
                    return Ok(0);
                }
                let (ks, klen) = (ka.data, ka.len);
                let va = pg_leaf::json_next(ka.iterator, u2p(a1), 1)?;
                *u2p(a0).cast::<*mut c_void>() = va.iterator;
                io.out[1..3].copy_from_slice(&[p2u(ks), klen as u32 as u64]);
                // jbvBinary == 18
                io.out[3] = if va.kind == 18 {
                    if (va.flags & 1) != 0 { p2u(va.data) } else { 1 }
                } else {
                    0
                };
                Ok(1)
            }
            21 => {
                let ap = pg_leaf::json_root(read::const_value(a0), core::ptr::null_mut())?;
                io.out[1..3].copy_from_slice(&[u64::from((ap.flags & 2) != 0), ap.count as u64]);
                Ok(p2u(ap.root))
            }
            22 => {
                let ap = pg_leaf::json_root(read::const_value(a0), u2p(a1))?;
                Ok(u64::from((ap.flags & 8) != 0))
            }
            23 => Ok(u64::from(
                crate::plan::host::client::bitmap(
                    u2p(fd_get(u2p(a0), FD_SIFTAGGREL_NOTNULL)).cast(),
                )
                .member((i1) as i32),
            )),
            24 => {
                if i1 == 0 {
                    let vars = if a2 != 0 {
                        let va = pg_leaf::path_vars(u2p(a2))?;
                        if va.ok == 0 {
                            return Ok(0);
                        }
                        va.vars
                    } else {
                        ptr::null_mut()
                    };
                    let jp = pg_leaf::json_path(read::const_value(a0))?;
                    // JSONPATH_LAX == 0x80000000
                    if (jp.header & 0x8000_0000) != 0 {
                        return Ok(0);
                    }
                    pg_leaf::path_init(jp.path, u2p(a1))?;
                    io.out[1] = p2u(vars);
                    Ok(1)
                } else if i1 == 1 {
                    let na = pg_leaf::path_next(u2p(a0), u2p(a1))?;
                    if na.found == 0 {
                        return Ok(0);
                    }
                    // ap_jpi_code: 2 == jpiKey, 3 == jpiFilter, 1 == jpiRoot
                    if na.kind == 2 {
                        let sa = pg_leaf::path_string(u2p(a1))?;
                        io.out[1..3].copy_from_slice(&[p2u(sa.data), sa.len as u32 as u64]);
                        let sz = pg_leaf::json_sizes()?;

                        ptr::copy_nonoverlapping(
                            u2p(a1).cast::<u8>(),
                            u2p(a0).cast::<u8>(),
                            sz.item as usize,
                        );
                        Ok(1)
                    } else {
                        let hn = pg_leaf::path_has_next(u2p(a1))?;
                        // ap_jpi_code: 1 == jpiRoot, 4 == jpiFilter
                        Ok(if na.current != 1 && na.kind == 4 && hn == 0 {
                            2
                        } else {
                            0
                        })
                    }
                } else {
                    let mut cmp = [0u64; 16];
                    let mut lhs = [0u64; 16];
                    let mut rhs = [0u64; 16];
                    let ga = pg_leaf::path_arg(u2p(a0), cmp.as_mut_ptr().cast())?;
                    // ap_jpi_code: 9 == jpiEqual, 10 == jpiNotEqual
                    let is_eq = ga == 9;
                    let is_ne = ga == 10;
                    if !is_eq && !is_ne {
                        return Ok(0);
                    }
                    let lr = pg_leaf::path_args(
                        cmp.as_mut_ptr().cast(),
                        lhs.as_mut_ptr().cast(),
                        rhs.as_mut_ptr().cast(),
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
                        let hn = pg_leaf::path_has_next(cur)?;
                        if hn != 0 {
                            return Ok(false);
                        }
                        let la =
                            pg_leaf::path_literal(val, u2p(a1), core::ptr::from_mut(lit).cast())?;
                        Ok(la != 0)
                    };
                    if !try_side(
                        lhs.as_mut_ptr().cast(),
                        lr.lhs,
                        rhs.as_mut_ptr().cast(),
                        &mut lit,
                    )? && !try_side(
                        rhs.as_mut_ptr().cast(),
                        lr.rhs,
                        lhs.as_mut_ptr().cast(),
                        &mut lit,
                    )? {
                        return Ok(0);
                    }
                    let o = core::slice::from_raw_parts_mut(u2p(a2).cast::<u64>(), 8);
                    o[1] = u64::from(is_ne);
                    o[2] = u64::from(lit.kind);
                    if lit.kind == b'n' {
                        let na = pg_leaf::exact_integer(lit.num)?;
                        o[3] = na.exact;
                        o[4] = na.integer as u64;
                    } else {
                        o[3] = 0;
                        o[4] = 0;
                    }
                    o[5] = if lit.kind == b's' { p2u(lit.s) } else { 0 };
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
                if pg_leaf::ast_is_not(u2p(a0)) != 0 {
                    Ok(p2u(pg_leaf::ast_not_arg(u2p(a0))))
                } else {
                    Ok(0)
                }
            }
            26 => {
                let oa = pg_leaf::lookup_operator(3802, 25, 1, c"->".as_ptr().cast_mut().cast())?;
                Ok(p2u(pg_leaf::make_op(
                    oa,
                    3802,
                    0,
                    u2p(a0),
                    u2p(a1),
                    0,
                    0,
                    0,
                )?))
            }
            27 => {
                let mut ty: u32 = 0;
                let r = invoke::int_ptr_ptr_ptr(u2p(a0), a1, a2, p2u(&raw mut ty))?;
                io.out[1] = u64::from(ty);
                Ok(r)
            }
            31 => {
                let tag = node_tags(u2p(a0), false).1;
                if tag == 33 {
                    Ok(fd_get(u2p(a0), FD_COERCEVIAIO_ARG))
                } else if tag == 10 {
                    let [ff, args] = fd_batch(u2p(a0), [FD_FUNCEXPR_FUNCFORMAT, FD_FUNCEXPR_ARGS]);
                    if ff != 0 && list_length(u2p(args).cast()) == 1 {
                        Ok(list_ptr(u2p(args).cast(), 0))
                    } else {
                        Ok(0)
                    }
                } else {
                    Ok(0)
                }
            }
            33 => {
                if node_tags(u2p(a0), false).1 == 21
                    && u2p(fd_get(u2p(a0), FD_PLACEHOLDERVAR_PHNULLINGRELS)).is_null()
                {
                    Ok(fd_get(u2p(a0), FD_PLACEHOLDERVAR_PHEXPR))
                } else {
                    Ok(0)
                }
            }
            34 => {
                let ks = inspect::string_value(u2p(a1));
                let ap = pg_leaf::json_find(u2p(a0), u2p(ks))?;
                io.out[1] = ap.size;
                Ok(p2u(ap.value))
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
}
