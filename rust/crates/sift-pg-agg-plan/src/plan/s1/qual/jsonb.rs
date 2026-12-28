#![cfg(feature = "host-pg")]
use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_length;
use crate::plan::host::inlines::pack;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, pg};
use core::ffi::c_void;
use core::slice;
pub fn set_op(a0: *mut sift_abi::PgNode, a1: u64) -> Result<(), SiftError> {
    fd_set(a0, FD_OPEXPR_OPNO, a1);
    fd_set(a0, FD_OPEXPR_OPFUNCID, 0);
    let _ = pg::ast_set_op(a0)?;
    Ok(())
}
pub fn set_opexpr_args(a0: u64, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    fd_set_ptr(u2p(a0), FD_OPEXPR_ARGS, a1);
    Ok(a0)
}
pub fn family_member() -> Result<u64, SiftError> {
    let ap = pg::family_member(1976, 20, 20, 3)?;
    Ok(ap)
}
pub fn json_datum(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ap = pg::json_datum(a0)?;
    Ok(ap)
}
pub fn features(a0: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let rid = fd_get(u2p(a0), FD_SIFTAGGREL_RELID);
        let tbl = fd_ptr(u2p(a0), FD_SIFTAGGREL_TABLE);
        let cr = fd_ptr(u2p(a0), FD_SIFTAGGREL_COLREL);
        let ops = fd_ptr(u2p(a0), FD_SIFTAGGREL_OPS);
        let jb = fd_ptr(ops, FD_SIFTSTOREOPS_JSONB);
        let features = inspect::features(ops);
        let g6 = snapshot::path_settings();
        let ncr = (g6.flags >> 6) & 1;
        out[1] = u64::from(!jb.is_null());
        out[2] = u64::from(
            (features.json & (1 << 15)) != 0 || (!jb.is_null() && (features.json & 2) != 0),
        );
        out[3] = if !tbl.is_null() {
            fd_get(tbl, FD_SIFTSTORESCHEMA_LEAVES)
        } else {
            fd_get(cr, FD_SIFTCOLREL_SCHEMA)
        };
        (rid & 0xFFFF_FFFF) | (u64::from(!tbl.is_null()) << 32) | (ncr << 33)
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn json_literal(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let mut lit = ApLit {
            kind: 0,
            b: false,
            num: ptr::null_mut(),
            s: ptr::null(),
            len: 0,
        };
        let ap = pg::json_literal(a0, (&raw mut lit).cast())?;
        if ap == 0 {
            return {
                out[0] = (-1i64) as u64;
                Ok((out[0], out[1], out[2], out[3]))
            };
        }
        match lit.kind {
            b'z' => Ok(0),
            b's' => {
                out[2] = (lit.s.cast_mut().cast::<c_void>()) as usize as u64;
                out[3] = lit.len as u32 as u64;
                Ok(1)
            }
            b'b' => {
                out[2] = u64::from(lit.b);
                Ok(2)
            }
            b'n' => {
                let na = pg::exact_integer(lit.num.cast())?;
                out[1..3].copy_from_slice(&[na.exact, na.integer as u64]);
                Ok(3)
            }
            _ => Ok((-1i64) as u64),
        }
    };
    out[0] = value?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn json_path_leaf(a0: u64, a1: u64, a2: u64, i1: i64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    out[0] = {
        pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2], i = [i1]);
        let r = op_d(8, ap)?;
        out[1..3].copy_from_slice(&[r.value, r.flags]);
        r.action
    };
    Ok((out[0], out[1], out[2]))
}
pub fn json_iter(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    unsafe {
        let it_a = pg::json_iter(a0)?;
        let nx = pg::json_next(it_a, core::ptr::null_mut(), 1)?;
        let cnt = (*a0.cast::<u32>()) & 0x0FFF_FFFF;
        if cnt != 0 && nx.token == 6 {
            *a1.cast::<*mut sift_abi::PgNode>() = nx.iterator;
            Ok(1)
        } else {
            Ok(0)
        }
    }
}
pub fn json_next(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        out[0] = {
            let it = *a0.cast::<*mut sift_abi::PgNode>();
            let ka = pg::json_next(it, core::ptr::null_mut(), 1)?;
            if ka.token != 1 {
                *a0.cast::<*mut sift_abi::PgNode>() = ka.iterator;
                return {
                    out[0] = 0;
                    Ok((out[0], out[1], out[2], out[3]))
                };
            }
            let (ks, klen) = (ka.data, ka.len);
            let va = pg::json_next(ka.iterator, a1, 1)?;
            *a0.cast::<*mut sift_abi::PgNode>() = va.iterator;
            out[1..3].copy_from_slice(&[(ks) as usize as u64, klen as u32 as u64]);
            out[3] = if va.kind == 18 {
                if (va.flags & 1) != 0 {
                    (va.data) as usize as u64
                } else {
                    1
                }
            } else {
                0
            };
            1
        };
        Ok((out[0], out[1], out[2], out[3]))
    }
}
pub fn json_root(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let ap = pg::json_root(read::const_value(a0), core::ptr::null_mut())?;
        out[1..3].copy_from_slice(&[u64::from((ap.flags & 2) != 0), ap.count as u64]);
        (ap.root) as usize as u64
    };
    Ok((out[0], out[1], out[2]))
}
pub fn jsonb_json_root(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let ap = pg::json_root(read::const_value(a0), a1)?;
    Ok(u64::from((ap.flags & 8) != 0))
}
pub fn member(a0: u64, i1: i64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::client::bitmap(field_pointer(u2p(a0), FD_SIFTAGGREL_NOTNULL).cast())
            .member((i1) as i32),
    ))
}
pub fn path_vars(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let vars = if !a2.is_null() {
            let va = pg::path_vars(a2)?;
            if va.ok == 0 {
                return {
                    out[0] = 0;
                    Ok((out[0], out[1]))
                };
            }
            va.vars
        } else {
            ptr::null_mut()
        };
        let jp = pg::json_path(read::const_value(a0))?;
        if (jp.header & 0x8000_0000) != 0 {
            return {
                out[0] = 0;
                Ok((out[0], out[1]))
            };
        }
        pg::path_init(jp.path, a1)?;
        out[1] = (vars) as usize as u64;
        1
    };
    Ok((out[0], out[1]))
}
pub fn path_next(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        let value: Result<u64, SiftError> = {
            let na = pg::path_next(a0, a1)?;
            if na.found == 0 {
                return {
                    out[0] = 0;
                    Ok((out[0], out[1], out[2]))
                };
            }
            if na.kind == 2 {
                let sa = pg::path_string(a1)?;
                out[1..3].copy_from_slice(&[(sa.data) as usize as u64, sa.len as u32 as u64]);
                let sz = pg::json_sizes()?;
                ptr::copy_nonoverlapping(a1.cast::<u8>(), a0.cast::<u8>(), sz.item as usize);
                Ok(1)
            } else {
                let hn = pg::path_has_next(a1)?;
                Ok(if na.current != 1 && na.kind == 4 && hn == 0 {
                    2
                } else {
                    0
                })
            }
        };
        out[0] = value?;
        Ok((out[0], out[1], out[2]))
    }
}
pub fn path_arg(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        out[0] = {
            let mut cmp = [0u64; 16];
            let mut lhs = [0u64; 16];
            let mut rhs = [0u64; 16];
            let ga = pg::path_arg(a0, cmp.as_mut_ptr().cast())?;
            let is_eq = ga == 9;
            let is_ne = ga == 10;
            if !is_eq && !is_ne {
                return {
                    out[0] = 0;
                    Ok(out[0])
                };
            }
            let lr = pg::path_args(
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
            let try_side = |cur: *mut sift_abi::PgNode,
                            cur_code: i64,
                            val: *mut sift_abi::PgNode,
                            lit: &mut ApLit|
             -> Result<bool, SiftError> {
                if cur_code != 8 {
                    return Ok(false);
                }
                let hn = pg::path_has_next(cur)?;
                if hn != 0 {
                    return Ok(false);
                }
                let la = pg::path_literal(val, a1, core::ptr::from_mut(lit).cast())?;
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
                return {
                    out[0] = 0;
                    Ok(out[0])
                };
            }
            let o = slice::from_raw_parts_mut(a2.cast::<u64>(), 8);
            o[1] = u64::from(is_ne);
            o[2] = u64::from(lit.kind);
            if lit.kind == b'n' {
                let na = pg::exact_integer(lit.num.cast())?;
                o[3] = na.exact;
                o[4] = na.integer as u64;
            } else {
                o[3] = 0;
                o[4] = 0;
            }
            o[5] = if lit.kind == b's' {
                (lit.s.cast_mut().cast::<c_void>()) as usize as u64
            } else {
                0
            };
            o[6] = if lit.kind == b's' {
                lit.len as u32 as u64
            } else {
                0
            };
            o[7] = u64::from(lit.b);
            1
        };
        Ok(out[0])
    }
}
pub fn is_not(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if pg::ast_is_not(a0) != 0 {
        Ok(pg::ast_not_arg(a0))
    } else {
        Ok(core::ptr::null_mut())
    }
}
pub fn lookup_operator(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let oa = pg::lookup_operator(3802, 25, 1, c"->".as_ptr().cast_mut().cast())?;
    Ok(pg::make_op(oa, 3802, 0, a0, a1, 0, 0, 0)?)
}
pub fn jsonb_u2p(a0: u64, a1: u64, a2: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let mut ty: u32 = 0;
        let r = invoke::int_ptr_ptr_ptr(
            u2p(a0),
            a1 as usize as *mut sift_abi::PgNode,
            a2,
            (&raw mut ty).cast(),
        )?;
        out[1] = u64::from(ty);
        r
    };
    Ok((out[0], out[1]))
}
pub fn jsonb_list_ptr(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let tag = node_tags(a0, false).1;
    if tag == 33 {
        Ok(fd_get(a0, FD_COERCEVIAIO_ARG))
    } else if tag == 10 {
        let ff = fd_get(a0, FD_FUNCEXPR_FUNCFORMAT);
        let args = fd_ptr(a0, FD_FUNCEXPR_ARGS);
        if ff != 0 && list_length(args.cast()) == 1 {
            Ok((list_ptr(args.cast(), 0)) as usize as u64)
        } else {
            Ok(0)
        }
    } else {
        Ok(0)
    }
}
pub fn placeholdervar_phnullingrels_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if node_tags(a0, false).1 == 21 && field_pointer(a0, FD_PLACEHOLDERVAR_PHNULLINGRELS).is_null()
    {
        Ok(fd_ptr(a0, FD_PLACEHOLDERVAR_PHEXPR))
    } else {
        Ok(core::ptr::null_mut())
    }
}
pub fn string_value(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut out = [core::ptr::null_mut(); 4];

    out[0] = {
        let ks = inspect::string_value(a1);
        let ap = pg::json_find(a0, ks)?;
        out[1] = ap.size;
        ap.value.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn jsonb_string_value(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        out[0] = {
            let s = inspect::string_value(a0);
            let len = if s.is_null() {
                0
            } else {
                CStr::from_ptr(s.cast()).to_bytes().len()
            };
            out[1] = len as u64;
            (s) as usize as u64
        };
        Ok(out[0])
    }
}
pub fn append_json_scan_key(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0, a3, a4].map(|p| p.cast::<c_void>()),
        u[1] = [a1, a2]
    );
    let _ = op_d(9, ap)?;
    Ok(())
}
pub fn subscriptingref_refcontainertype(a0: u64) -> Result<u64, SiftError> {
    Ok(Ok::<u64, SiftError>(u64::from(
        node_tags(u2p(a0), false).1 == 37
            && fd_get(u2p(a0), FD_SUBSCRIPTINGREF_REFCONTAINERTYPE) == 3802,
    ))?)
}
pub fn aggrel_relid_fields(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let tbl = fd_ptr(a0, FD_SIFTAGGREL_TABLE);
        let idx = fd_ptr(a0, FD_SIFTAGGREL_INDEX);
        let cr = fd_ptr(a0, FD_SIFTAGGREL_COLREL);
        if !tbl.is_null() {
            let natts = fd_get(tbl, FD_SIFTSTORESCHEMA_NATTS);
            let anl = fd_ptr(tbl, FD_SIFTSTORESCHEMA_ATT_NLEAVES);
            out[1] = (natts as i64 + 1) as u64;
            Ok(anl)
        } else {
            let nc = fd_get(idx, FD_INDEXOPTINFO_NCOLUMNS);
            let ik = fd_ptr(idx, FD_INDEXOPTINFO_INDEXKEYS);
            out[1..4].copy_from_slice(&[
                nc,
                fd_get(cr, FD_SIFTCOLREL_JSON),
                (nc as i64 + 1) as u64,
            ]);
            Ok(ik)
        }
    };
    out[0] = value? as usize as u64;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn text_with_len(
    a0: *mut sift_abi::PgNode,
    a1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::text_with_len(a0, a1 as i64)?;
    Ok(ap)
}
pub fn duplicate_n(a0: *mut sift_abi::PgNode, a1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let s = pg::duplicate_n(a0, a1)?;
    Ok(pg::make_string(s, 0)?)
}
pub fn make_integer(i1: i64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::make_integer(i1)?)
}
pub fn text_cstring(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64), SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        let value: Result<u64, SiftError> = {
            let ct = fd_get(a0, FD_CONST_CONSTTYPE);
            let cv = fd_get(a0, FD_CONST_CONSTVALUE);
            if ct == 25 {
                let raw = cv as usize as *const u8;
                if !raw.is_null() {
                    let b0 = *raw;
                    if (b0 & 0x01) != 0 && b0 != 0x01 {
                        let total = usize::from(b0 >> 1);
                        if total >= 1 {
                            out[1] = (total - 1) as u64;
                            return Ok((
                                crate::plan::join::pg::u64_p(raw.add(1).cast_mut()),
                                out[1],
                                out[2],
                            ));
                        }
                    } else if (b0 & 0x03) == 0 {
                        let hdr = raw.cast::<u32>().read_unaligned();
                        let total = (hdr >> 2) as usize;
                        if total >= 4 {
                            out[1] = (total - 4) as u64;
                            return Ok((
                                crate::plan::join::pg::u64_p(raw.add(4).cast_mut()),
                                out[1],
                                out[2],
                            ));
                        }
                    }
                }
                let ap = pg::text_cstring(cv)?;
                let len = if ap.is_null() {
                    0
                } else {
                    CStr::from_ptr(ap.cast()).to_bytes().len()
                };
                out[1] = len as u64;
                Ok((ap) as usize as u64)
            } else if ct == 1009 {
                let ap = pg::array_info(cv)?;
                let nd = ap.dimensions as i32;
                out[1] = if nd > 0 { ap.count as u64 } else { 0 };
                Ok(nd as u32 as u64)
            } else {
                let ap = pg::json_root(cv, core::ptr::null_mut())?;
                if (ap.flags & 4) != 0 && !ap.numeric.is_null() {
                    let na = pg::exact_integer(ap.numeric)?;
                    out[1..3].copy_from_slice(&[na.exact, na.integer as u64]);
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
        };
        out[0] = value?;
        Ok((out[0], out[1], out[2]))
    }
}
pub fn coll_det(a0: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_coll_det(a0)?))
}
pub fn operator_info(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_info(a0)?;
    Ok(ap.function)
}
pub fn subscriptingref_refexpr_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let tag = node_tags(a0, false).1;
        if tag == 37 {
            let re = fd_get(a0, FD_SUBSCRIPTINGREF_REFEXPR);
            let ui = fd_get(a0, FD_SUBSCRIPTINGREF_REFUPPERINDEXPR);
            let ae = fd_ptr(a0, FD_SUBSCRIPTINGREF_REFASSGNEXPR);
            let li = fd_ptr(a0, FD_SUBSCRIPTINGREF_REFLOWERINDEXPR);
            let ct = fd_get(a0, FD_SUBSCRIPTINGREF_REFCONTAINERTYPE);
            out[1..4].copy_from_slice(&[re, ui, u64::from(!ae.is_null() || !li.is_null())]);
            Ok(ct | (1u64 << 32))
        } else if tag == 46 {
            out[2] = fd_get(a0, FD_ARRAYEXPR_ELEMENTS);
            Ok(2u64 << 32)
        } else {
            Ok(0)
        }
    };
    out[0] = value?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn const_value(a0: *mut sift_abi::PgNode, i1: i64) -> Result<(u64, u64, u64), SiftError> {
    unsafe {
        let mut out = [0u64; 4];

        out[0] = {
            let cv = read::const_value(a0);
            let ap = pg::array_info(cv)?;
            let da = pg::array_values(ap.array, 25, -1, 0, b'i' as i64)?;
            let n = da.count;
            if i1 < 0 || i1 >= n {
                return {
                    out[0] = 0;
                    Ok((out[0], out[1], out[2]))
                };
            }
            let isnull = *da.nulls.cast::<bool>().add(i1 as usize);
            if isnull {
                return {
                    out[0] = 0;
                    Ok((out[0], out[1], out[2]))
                };
            }
            let d = *da.values.cast::<u64>().add(i1 as usize);
            let ta = pg::text_cstring(d)?;
            let len = if ta.is_null() {
                0
            } else {
                CStr::from_ptr(ta.cast()).to_bytes().len()
            };
            out[1..3].copy_from_slice(&[(ta) as usize as u64, len as u64]);
            1
        };
        Ok((out[0], out[1], out[2]))
    }
}
