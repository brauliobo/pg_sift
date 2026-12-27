//! `s1_ast` op 30 (`s1_qual_leaf_op`) and op 31 (`s1_jsonb_leaf_op`) over `ap_host`.

#[cfg(feature = "host-pg")]
pub mod jsonb;

use crate::plan::host::inlines::{host_op, pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{op_d, p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_batch, fd_get, fd_set, fd_set_batch, list_ptr, node_tags, read,
    struct_size,
};
use crate::plan::host::fields::*;
use crate::plan::s1::host::S1Io;

/// Mirrors `Lit` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ApLit {
    kind: u8,
    s: *const core::ffi::c_char,
    len: c_int,
    num: *mut c_void,
    b: bool,
}

use crate::hooks::sift_store_ops_any;
use crate::hooks::sift_store_ops_for_oid;
use crate::hooks::sift_vexpr_ctx_new;
use crate::ile::safety_pred::agg_node_has_param;
use crate::ile::util::sift_agg_input_holds;
use crate::plan::expr::lower::sift_agg_input_add_text;
use crate::plan::expr::lower::sift_agg_input_add_var;
use crate::plan::expr::lower::sift_agg_input_init_info;
use crate::plan::pb::exports::part3::sift_agg_calendar_step;
use crate::plan::pb::exports::part3::sift_agg_step_open;
use crate::plan::pb::exports::sift_text_qual_of;
use crate::plan::qual::exports::sift_agg_qual_private_strategy;

pub use crate::plan::s1::qual::jsonb::jsonb_leaf;

pub fn qual_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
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
                let ops = invoke::call!(sift_store_ops_for_oid, ptr_u32_bool, idx_oid, 1)?;
                let features = inspect::features(u2p(ops));
                (features.json & 1) != 0
            };
            if !ok_jb || invoke::call!(sift_store_ops_any, bool)? == 0 {
                return Ok(0);
            }
            invoke::call!(sift_agg_input_holds, bool_ptr_int_int, a0, i1 as u64, a2)
        }
        2 => {
            pack!(ap, u[1] = [a0, a1], i = [11]);
            Ok(op_d(10, ap)?.i[0] as u64)
        }
        4 => {
            pack!(ap, p = [a0, a1, a2, a3, a5].map(u2p), u[1] = [a4], i = [i1]);
            let r = op_d(3, ap)?;
            Ok(if i1 == 1 { p2u(r.p[0]) } else { r.u[0] })
        }
        6 => {
            let mut qbuf = [0u64; 16];
            let mut col: *const c_void = ptr::null();
            if i1 != 0 {
                let is_tq = invoke::call!(
                    sift_text_qual_of,
                    bool_ptr_u32_ptr_ptr,
                    a0,
                    1,
                    p2u(qbuf.as_mut_ptr().cast()),
                    p2u((&mut col as *mut *const c_void).cast())
                )?;
                if is_tq != 0 {
                    return Ok(0);
                }
                let mut loc = false;
                return Ok(invoke::call!(
                    sift_agg_calendar_step,
                    i64_ptr_u32_ptr_ptr,
                    a0,
                    1,
                    p2u((&mut col as *mut *const c_void).cast()),
                    p2u((&raw mut loc).cast())
                )?);
            }
            let dst = if a2 != 0 {
                a2
            } else {
                p2u(qbuf.as_mut_ptr().cast())
            };
            let ok = invoke::call!(
                sift_text_qual_of,
                bool_ptr_u32_ptr_ptr,
                a1,
                1,
                dst,
                p2u((&mut col as *mut *const c_void).cast())
            )?;
            if ok == 0 {
                return Ok((-1i64) as u64);
            }
            invoke::call!(sift_agg_input_add_text, int_ptr_ptr, a0, p2u(col))
        }
        8 => Ok(p2u(pg_leaf::context_zero(u2p(a0), 128)?)),
        9 => {
            let st = pg_leaf::context_zero(u2p(a0), 128)?;
            let mut v: *const c_void = ptr::null();
            invoke::call!(
                sift_agg_step_open,
                bool_ptr_ptr_u32_ptr_ptr,
                a0,
                a1,
                1,
                p2u(st),
                p2u((&mut v as *mut *const c_void).cast())
            )?;
            io.out[1] = invoke::call!(sift_agg_input_add_var, int_ptr_ptr, a2, p2u(v.cast_mut()))?;
            Ok(p2u(st))
        }
        10 => {
            pack!(ap, p = [u2p(a0)], u[1] = [a1], i = [i1]);
            let r = op_d(4, ap)?;
            if a0 == 0 {
                return Ok(0);
            }
            if i1 < 0 {
                io.out[1..3].copy_from_slice(&[r.u[1], r.u[2]]);
                Ok(p2u(r.p[0]))
            } else {
                Ok(r.u[0])
            }
        }
        11 | 12 => {
            read_fields!(
                u2p(a2),
                vt = FD_VAR_VARTYPE,
                vm = FD_VAR_VARTYPMOD,
                vc = FD_VAR_VARCOLLID
            );
            let bt = pg_leaf::type_base(vt as u32)?;
            let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
            let nv = pg_leaf::make_var(idx_var, i1, bt, vm as i64, vc, 0)?;
            let cp_arg = pg_leaf::ast_copy(u2p(a3))?;
            let args = pg_leaf::list2(nv, cp_arg)?;
            let q = pg_leaf::ast_copy(u2p(a0))?;
            if sub == 11 {
                let oa = pg_leaf::operator_info(a1)?;
                fd_set(q, FD_OPEXPR_OPNO, a1);
                fd_set(q, FD_OPEXPR_OPFUNCID, oa.function);
                fd_set(q, FD_OPEXPR_ARGS, p2u(args));
            } else {
                fd_set(q, FD_SCALARARRAYOPEXPR_ARGS, p2u(args));
            }
            Ok(p2u(q))
        }
        16 => invoke::call!(agg_node_has_param, bool_ptr, a0),
        18 => {
            let _ = pg_leaf::ast_change_vars(u2p(a0), a1, a2, 0)?;
            Ok(0)
        }
        19 => {
            let cur = u2p(fd_get(u2p(a0), FD_SIFTAGGSPLITQUALS_TEXT));
            let nw = pg_leaf::append(cur, u2p(a1))?;
            fd_set(u2p(a0), FD_SIFTAGGSPLITQUALS_TEXT, p2u(nw));
            Ok(0)
        }
        20 => invoke::call!(sift_vexpr_ctx_new, ptr_ptr, a0),
        21 => {
            pack!(ap, p = [a0, a2, a3].map(u2p), u[1] = [a1], i = [12]);
            Ok(p2u(op_d(10, ap)?.p[0]))
        }
        23 => {
            pack!(ap, p = [a0, a1, a2, a3, a4].map(u2p), u[1] = [a5], i = [10]);
            Ok(op_d(10, ap)?.u[0])
        }
        24 => {
            fd_set(
                u2p(a1),
                FD_SIFTAGGINPUT_INDEXOID,
                fd_get(u2p(a0), FD_INDEXOPTINFO_INDEXOID),
            );
            invoke::call!(sift_agg_input_init_info, void_ptr_ptr, a1, a0)?;
            Ok(a1)
        }
        26 => {
            pack!(ap, p = [u2p(a0)], u[1] = [a1], i = [i1 - 1]);
            Ok(op_d(4, ap)?.u[0] & 0xFFFF)
        }
        27 => {
            let (sk, rt, nstd, nrt) =
                crate::plan::host::exec::hybrid::build_scan_keys(a0, a1, a2, false)?;
            let (sk_sz, rt_sz) = (
                struct_size(SZ_SCANKEYDATA) as usize,
                struct_size(SZ_INDEXRUNTIMEKEYINFO) as usize,
            );
            let dst = pg_leaf::alloc((((nstd as usize + a3 as usize).max(1)) * sk_sz) as u64)?;
            let drt = pg_leaf::alloc((((nrt as usize + a4 as usize).max(1)) * rt_sz) as u64)?;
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
            io.out[1..4].copy_from_slice(&[
                p2u(drt),
                (nstd as u32 as u64) | ((nrt as u32 as u64) << 32),
                p2u(sk),
            ]);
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
            pack!(ap, p = [a0, a1, a2].map(u2p));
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
                let args = u2p(read::op_args(a2));
                let v = u2p(list_ptr(args.cast(), 0));
                let arg = u2p(list_ptr(args.cast(), 1));
                let vatt = read::var_attno(v as u64) as i64;
                let [opno, coll] = fd_batch(u2p(a2), [FD_OPEXPR_OPNO, FD_OPEXPR_INPUTCOLLID]);
                let opf = arr_rw(
                    u2p(fd_get(u2p(a1), FD_RELATIONDATA_RD_OPFAMILY)),
                    4,
                    (vatt - 1) as u64,
                    false,
                    0,
                );
                let strat = invoke::call!(sift_agg_qual_private_strategy, int_u32_u32, opno, opf)?;
                let aty = pg_leaf::expression_info(arg)?;
                let k = u2p(a3 + (i1 as u64) * sk_sz);
                // SAFETY: `k` points to a writable `ScanKeyData` slot.
                unsafe { ptr::write_bytes(k.cast::<u8>(), 0, sk_sz as usize) };
                fd_set_batch(
                    k,
                    [
                        (FD_SCANKEYDATA_SK_ATTNO, vatt as u64),
                        (FD_SCANKEYDATA_SK_STRATEGY, strat),
                        (FD_SCANKEYDATA_SK_SUBTYPE, aty.ty),
                        (FD_SCANKEYDATA_SK_COLLATION, coll),
                    ],
                );
                if node_tags(arg, false).1 == 7 {
                    fd_set(k, FD_SCANKEYDATA_SK_ARGUMENT, read::const_value(arg as u64));
                    Ok(0)
                } else {
                    let ei = pg_leaf::init_expr(arg, u2p(a0))?;
                    let ti = pg_leaf::type_layout(aty.ty as u32)?;
                    let rk = u2p(a4 + a5 * rt_sz);
                    fd_set_batch(
                        rk,
                        [
                            (FD_INDEXRUNTIMEKEYINFO_SCAN_KEY, p2u(k)),
                            (FD_INDEXRUNTIMEKEYINFO_KEY_EXPR, p2u(ei)),
                            (
                                FD_INDEXRUNTIMEKEYINFO_KEY_TOASTABLE,
                                u64::from(ti.len == -1),
                            ),
                            (
                                FD_INDEXRUNTIMEKEYINFO_KEY_TOASTABLE,
                                u64::from(ti.len == -1),
                            ),
                        ],
                    );
                    Ok(1)
                }
            }
        }
        33 => {
            host_op!(ap, join_exec, u = [14], p = [u2p(a0), u2p(a1)])?;
            Ok(ap.u[0])
        }
        34 => {
            let relation_info = inspect::relation_info(u2p(a0));
            Ok(relation_info.oid)
        }
        _ => invoke::call!(sift_agg_input_add_text, int_ptr_ptr, a0, a1),
    }
}
