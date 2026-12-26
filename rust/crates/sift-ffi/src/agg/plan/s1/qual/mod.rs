//! `s1_ast` op 30 (`s1_qual_leaf_op`) and op 31 (`s1_jsonb_leaf_op`) over `ap_host`.

#[cfg(feature = "host-pg")]
pub(crate) mod jsonb;

use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{op_d, p2u, tfn, u2p};
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, arr_rw, ast_op, bms_q, fd_batch, fd_get, fd_set, fd_set_batch,
    list_op, list_q, make_node_op, mem_op, node_tags, struct_size,
};
use crate::agg::plan::host::fields::*;
use crate::agg::plan::s1::host::S1Io;

/// Mirrors `Lit` (`src/agg/jsonpath.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct ApLit {
    kind: u8,
    s: *const core::ffi::c_char,
    len: c_int,
    num: *mut c_void,
    b: bool,
}

use crate::agg::plan::expr::lower::sift_agg_input_add_text;
use crate::agg::plan::expr::lower::sift_agg_input_add_var;
use crate::agg::plan::expr::lower::sift_agg_input_init_info;
use crate::agg::plan::pb::exports::part3::sift_agg_calendar_step;
use crate::agg::plan::pb::exports::part3::sift_agg_step_open;
use crate::agg::plan::pb::exports::sift_text_qual_of;
use crate::agg::plan::qual::exports::sift_agg_qual_private_strategy;
use crate::agg_core_b_ffi::shells_vexpr::sift_vexpr_ctx_new;
use crate::ile::safety_pred::agg_node_has_param;
use crate::ile::util::sift_agg_input_holds;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
use crate::sys::csys::store_ops::sift_store_ops_any;

use crate::agg::plan::host::externs::ExecIndexBuildScanKeys;

unsafe extern "C" {}

pub(crate) use crate::agg::plan::s1::qual::jsonb::jsonb_leaf;

pub(crate) fn qual_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let i1 = io.i[1];
    let mut ap = SiftApArgs::default();
    match sub {
        1 => {
            let [is_tbl, idx_oid] = fd_batch(
                u2p(a0),
                [FD_SIFTAGGINPUT_IS_TABLE, FD_SIFTAGGINPUT_INDEXOID],
            );
            let ok_jb = if a1 != 3802 {
                true
            } else if is_tbl == 0 {
                false
            } else {
                let ops = tfn(27, sift_store_ops_for_oid as *mut c_void, &[idx_oid, 1])?;
                let mut oa = SiftApArgs::default();
                oa.u[0] = 11;
                oa.p[0] = u2p(ops);
                ap_q(11, &mut oa);
                (oa.u[2] & 1) != 0
            };
            if !ok_jb || tfn(68, sift_store_ops_any as *mut c_void, &[])? == 0 {
                return Ok(0);
            }
            tfn(
                406,
                sift_agg_input_holds as *mut c_void,
                &[a0, i1 as u64, a2],
            )
        }
        2 => {
            ap.u[1] = a0;
            ap.u[2] = a1;
            ap.i[0] = 11;
            Ok(op_d(10, ap)?.i[0] as u64)
        }
        4 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a3);
            ap.p[4] = u2p(a5);
            ap.u[1] = a4;
            ap.i[0] = i1;
            let r = op_d(3, ap)?;
            Ok(if i1 == 1 { p2u(r.p[0]) } else { r.u[0] })
        }
        6 => {
            let mut qbuf = [0u64; 16];
            let mut col: *const c_void = ptr::null();
            if i1 != 0 {
                let is_tq = tfn(
                    19,
                    sift_text_qual_of as *mut c_void,
                    &[
                        a0,
                        1,
                        p2u(qbuf.as_mut_ptr().cast()),
                        p2u((&mut col as *mut *const c_void).cast()),
                    ],
                )?;
                if is_tq != 0 {
                    return Ok(0);
                }
                let mut loc = false;
                return Ok(tfn(
                    154,
                    sift_agg_calendar_step as *mut c_void,
                    &[
                        a0,
                        1,
                        p2u((&mut col as *mut *const c_void).cast()),
                        p2u((&mut loc as *mut bool).cast()),
                    ],
                )?);
            }
            let dst = if a2 != 0 {
                a2
            } else {
                p2u(qbuf.as_mut_ptr().cast())
            };
            let ok = tfn(
                19,
                sift_text_qual_of as *mut c_void,
                &[a1, 1, dst, p2u((&mut col as *mut *const c_void).cast())],
            )?;
            if ok == 0 {
                return Ok((-1i64) as u64);
            }
            tfn(58, sift_agg_input_add_text as *mut c_void, &[a0, p2u(col)])
        }
        8 => Ok(p2u(mem_op(
            8,
            u2p(a0),
            ptr::null_mut(),
            ptr::null_mut(),
            128,
            0,
            0,
        )?)),
        9 => {
            let st = mem_op(8, u2p(a0), ptr::null_mut(), ptr::null_mut(), 128, 0, 0)?;
            let mut v: *const c_void = ptr::null();
            tfn(
                79,
                sift_agg_step_open as *mut c_void,
                &[
                    a0,
                    a1,
                    1,
                    p2u(st),
                    p2u((&mut v as *mut *const c_void).cast()),
                ],
            )?;
            io.out[1] = tfn(
                58,
                sift_agg_input_add_var as *mut c_void,
                &[a2, p2u(v.cast_mut())],
            )?;
            Ok(p2u(st))
        }
        10 => {
            ap.p[0] = u2p(a0);
            ap.u[1] = a1;
            ap.i[0] = i1;
            let r = op_d(4, ap)?;
            if a0 == 0 {
                return Ok(0);
            }
            if i1 < 0 {
                io.out[1] = r.u[1];
                io.out[2] = r.u[2];
                Ok(p2u(r.p[0]))
            } else {
                Ok(r.u[0])
            }
        }
        11 | 12 => {
            let [vt, vm, vc] = fd_batch(
                u2p(a2),
                [FD_VAR_VARTYPE, FD_VAR_VARTYPMOD, FD_VAR_VARCOLLID],
            );
            let mut bt = SiftApArgs::default();
            bt.u[0] = 1;
            bt.u[1] = vt;
            ap_op(101, &mut bt)?;
            let mut g2 = SiftApArgs::default();
            g2.u[0] = 2;
            ap_q(10, &mut g2);
            let idx_var = g2.u[7] & 0xFFFF_FFFF;
            let mut va = SiftApArgs::default();
            va.u[0] = 1;
            va.u[1] = idx_var;
            va.u[2] = bt.u[0];
            va.u[3] = vc;
            va.i[0] = i1;
            va.i[1] = vm as i64;
            let nv = make_node_op(&mut va)?;
            let cp_arg = ast_op(20, u2p(a3), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            let args = list_op(6, nv, cp_arg, 0, 0)?.p[0];
            let q = ast_op(20, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            if sub == 11 {
                let mut oa = SiftApArgs::default();
                oa.u[0] = 4;
                oa.u[1] = a1;
                ap_op(102, &mut oa)?;
                fd_set(q, FD_OPEXPR_OPNO, a1);
                fd_set(q, FD_OPEXPR_OPFUNCID, oa.u[0]);
                fd_set(q, FD_OPEXPR_ARGS, p2u(args));
            } else {
                fd_set(q, FD_SCALARARRAYOPEXPR_ARGS, p2u(args));
            }
            Ok(p2u(q))
        }
        16 => tfn(0, agg_node_has_param as *mut c_void, &[a0]),
        18 => {
            let _ = ast_op(28, u2p(a0), ptr::null_mut(), ptr::null_mut(), a1, a2, 0, 0)?;
            Ok(0)
        }
        19 => {
            let cur = u2p(fd_get(u2p(a0), FD_SIFTAGGSPLITQUALS_TEXT));
            let nw = list_op(0, cur, u2p(a1), 0, 0)?.p[0];
            fd_set(u2p(a0), FD_SIFTAGGSPLITQUALS_TEXT, p2u(nw));
            Ok(0)
        }
        20 => tfn(21, sift_vexpr_ctx_new as *mut c_void, &[a0]),
        21 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a2);
            ap.p[2] = u2p(a3);
            ap.u[1] = a1;
            ap.i[0] = 12;
            Ok(p2u(op_d(10, ap)?.p[0]))
        }
        23 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a3);
            ap.p[4] = u2p(a4);
            ap.u[1] = a5;
            ap.i[0] = 10;
            Ok(op_d(10, ap)?.u[0])
        }
        24 => {
            fd_set(
                u2p(a1),
                FD_SIFTAGGINPUT_INDEXOID,
                fd_get(u2p(a0), FD_INDEXOPTINFO_INDEXOID),
            );
            tfn(32, sift_agg_input_init_info as *mut c_void, &[a1, a0])?;
            Ok(a1)
        }
        26 => {
            ap.p[0] = u2p(a0);
            ap.u[1] = a1;
            ap.i[0] = i1 - 1;
            Ok(op_d(4, ap)?.u[0] & 0xFFFF)
        }
        27 => {
            let (mut sk, mut rt) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
            let (mut nstd, mut nrt): (c_int, c_int) = (0, 0);
            tfn(
                233,
                ExecIndexBuildScanKeys as *mut c_void,
                &[
                    a0,
                    a1,
                    a2,
                    0,
                    p2u((&mut sk as *mut *mut c_void).cast()),
                    p2u((&mut nstd as *mut c_int).cast()),
                    p2u((&mut rt as *mut *mut c_void).cast()),
                    p2u((&mut nrt as *mut c_int).cast()),
                    0,
                    0,
                ],
            )?;
            let (sk_sz, rt_sz) = (
                struct_size(SZ_SCANKEYDATA) as usize,
                struct_size(SZ_INDEXRUNTIMEKEYINFO) as usize,
            );
            let dst = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (((nstd as usize + a3 as usize).max(1)) * sk_sz) as u64,
                0,
                0,
            )?;
            let drt = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (((nrt as usize + a4 as usize).max(1)) * rt_sz) as u64,
                0,
                0,
            )?;
            // SAFETY: `sk`/`rt` hold `nstd`/`nrt` initialized structs from `ExecIndexBuildScanKeys`.
            unsafe {
                if nstd > 0 {
                    ptr::copy_nonoverlapping(
                        sk.cast::<u8>(),
                        dst.cast::<u8>(),
                        (nstd as usize) * sk_sz,
                    );
                }
                if nrt > 0 {
                    ptr::copy_nonoverlapping(
                        rt.cast::<u8>(),
                        drt.cast::<u8>(),
                        (nrt as usize) * rt_sz,
                    );
                }
            }
            io.out[1] = p2u(drt);
            io.out[2] = (nstd as u32 as u64) | ((nrt as u32 as u64) << 32);
            io.out[3] = p2u(sk);
            Ok(p2u(dst))
        }
        28 => {
            // SAFETY: `a0` points to writable `SiftAggSplitQuals` (zero-init matching C `{.text = NIL}`).
            fd_set(u2p(a0), FD_SIFTAGGSPLITQUALS_TEXT, 0);
            fd_set(u2p(a0), FD_SIFTAGGSPLITQUALS_HAS_MACHINE, 0);
            Ok(0)
        }
        29 => Ok(fd_get(u2p(a0), FD_SIFTAGGSPLITQUALS_TEXT)),
        31 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            let r = op_d(6, ap)?;
            io.out[1] = p2u(r.p[1]);
            Ok(p2u(r.p[0]))
        }
        32 => {
            let (sk_sz, rt_sz) = (
                struct_size(SZ_SCANKEYDATA),
                struct_size(SZ_INDEXRUNTIMEKEYINFO),
            );
            if i1 < 0 {
                let rk = u2p(a0 + a1 * rt_sz);
                let old_sk = fd_get(rk, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY);
                fd_set(rk, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY, a2 + (old_sk - a3));
                Ok(0)
            } else {
                let args = u2p(fd_get(u2p(a2), FD_OPEXPR_ARGS));
                let v = u2p(list_q(1, args, 0, ptr::null_mut(), 0));
                let arg = u2p(list_q(1, args, 1, ptr::null_mut(), 0));
                let vatt = fd_get(v, FD_VAR_VARATTNO) as i64;
                let [opno, coll] = fd_batch(u2p(a2), [FD_OPEXPR_OPNO, FD_OPEXPR_INPUTCOLLID]);
                let opf = arr_rw(
                    u2p(fd_get(u2p(a1), FD_RELATIONDATA_RD_OPFAMILY)),
                    4,
                    (vatt - 1) as u64,
                    false,
                    0,
                );
                let strat = tfn(
                    59,
                    sift_agg_qual_private_strategy as *mut c_void,
                    &[opno, opf],
                )?;
                let mut aty = SiftApArgs::default();
                aty.p[0] = arg;
                ap_op(100, &mut aty)?;
                let k = u2p(a3 + (i1 as u64) * sk_sz);
                // SAFETY: `k` points to a writable `ScanKeyData` slot.
                unsafe { ptr::write_bytes(k.cast::<u8>(), 0, sk_sz as usize) };
                fd_set_batch(
                    k,
                    [
                        (FD_SCANKEYDATA_SK_ATTNO, vatt as u64),
                        (FD_SCANKEYDATA_SK_STRATEGY, strat),
                        (FD_SCANKEYDATA_SK_SUBTYPE, aty.u[0]),
                        (FD_SCANKEYDATA_SK_COLLATION, coll),
                    ],
                );
                if node_tags(arg, false).1 == 7 {
                    fd_set(
                        k,
                        FD_SCANKEYDATA_SK_ARGUMENT,
                        fd_get(arg, FD_CONST_CONSTVALUE),
                    );
                    Ok(0)
                } else {
                    let mut ei = SiftApArgs::default();
                    ei.u[0] = 4;
                    ei.p[0] = arg;
                    ei.p[1] = u2p(a0);
                    ap_op(404, &mut ei)?;
                    let mut ti = SiftApArgs::default();
                    ti.u[0] = 0;
                    ti.u[1] = aty.u[0];
                    ap_op(101, &mut ti)?;
                    let rk = u2p(a4 + a5 * rt_sz);
                    fd_set_batch(
                        rk,
                        [
                            (FD_INDEXRUNTIMEKEYINFO_SCAN_KEY, p2u(k)),
                            (FD_INDEXRUNTIMEKEYINFO_KEY_EXPR, p2u(ei.p[0])),
                            (
                                FD_INDEXRUNTIMEKEYINFO_KEY_TOASTABLE,
                                u64::from(ti.i[0] == -1),
                            ),
                            (
                                FD_INDEXRUNTIMEKEYINFO_KEY_TOASTABLE,
                                u64::from(ti.i[0] == -1),
                            ),
                        ],
                    );
                    Ok(1)
                }
            }
        }
        33 => {
            ap.u[0] = 14;
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap_op(406, &mut ap)?;
            Ok(ap.u[0])
        }
        34 => {
            ap.u[0] = 10;
            ap.p[0] = u2p(a0);
            ap_q(11, &mut ap);
            Ok(ap.u[4])
        }
        _ => tfn(58, sift_agg_input_add_text as *mut c_void, &[a0, a1]),
    }
}
