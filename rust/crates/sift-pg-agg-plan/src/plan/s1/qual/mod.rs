use sift_abi::PgNode;
#[cfg(feature = "host-pg")]
pub mod jsonb;
use super::{op_d, u2p};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{arr_rw, fd_get, fd_set, list_ptr, node_tags, read, struct_size};
use crate::plan::host::exec::hybrid;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, pack};
use crate::plan::host::{inspect, invoke, pg};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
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
use crate::hooks::{sift_store_ops_any, sift_store_ops_for_oid, sift_vexpr_ctx_new};
use crate::ile::safety_pred::agg_node_has_param;
use crate::ile::util::sift_agg_input_holds;
use crate::plan::expr::lower::{
    sift_agg_input_add_text, sift_agg_input_add_var, sift_agg_input_init_info,
};
use crate::plan::pb::exports::join::{sift_agg_calendar_step, sift_agg_step_open};
use crate::plan::pb::exports::sift_text_qual_of;
use crate::plan::qual::exports::sift_agg_qual_private_strategy;
pub fn index_key_columns(a0: *mut PgNode) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    out[0] = {
        pack!(ap, p = [a0], u[1] = [0], i = [-1]);
        let r = op_d(4, ap)?;
        if a0.is_null() {
            return {
                out[0] = 0;
                Ok((out[0], out[1], out[2]))
            };
        }
        out[1..3].copy_from_slice(&[r.value, r.flags]);
        (r.plan) as usize as u64
    };
    Ok((out[0], out[1], out[2]))
}
pub fn store_ops_for_oid(a0: *mut PgNode, a1: u64, a2: u64, i1: i64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let is_tbl = fd_get(a0, FD_SIFTAGGINPUT_IS_TABLE);
        let idx_oid = fd_get(a0, FD_SIFTAGGINPUT_INDEXOID);
        let ok_jb = if a1 != 3802 {
            true
        } else if is_tbl == 0 {
            false
        } else {
            let ops = invoke::ptr_u32_bool(sift_store_ops_for_oid as *mut PgNode, idx_oid, 1)?;
            let features = inspect::features(ops);
            (features.json & 1) != 0
        };
        if !ok_jb || invoke::bool(sift_store_ops_any as *mut PgNode)? == 0 {
            return {
                out[0] = 0;
                Ok(out[0])
            };
        }
        invoke::bool_ptr_int_int(sift_agg_input_holds as *mut PgNode, a0, i1 as u64, a2)
    };
    out[0] = value?;
    Ok(out[0])
}
pub fn type_scale(a0: u64, a1: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, u[1] = [a0, a1], i = [11]);
    Ok(op_d(10, ap)?.kind as u64)
}
pub fn machine_eligible(a0: *mut PgNode, a1: u64, a2: u64, a3: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0 as usize as u64, a1, a2, a3, 0].map(u2p),
        u[1] = [0],
        i = [0]
    );
    let r = op_d(3, ap)?;

    Ok(r.action)
}
pub fn text_qual_of(a0: *mut PgNode, a1: *mut PgNode, a2: *mut PgNode) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let mut qbuf = [0u64; 16];
        let mut col: *const PgNode = ptr::null();

        let dst = if !a2.is_null() {
            a2
        } else {
            qbuf.as_mut_ptr().cast::<c_void>().cast()
        };
        let ok = invoke::bool_ptr_u32_ptr_ptr(
            sift_text_qual_of as *mut PgNode,
            a1,
            1,
            dst,
            (&raw mut col).cast(),
        )?;
        if ok == 0 {
            return {
                out[0] = (-1i64) as u64;
                Ok(out[0])
            };
        }
        invoke::int_ptr_ptr(sift_agg_input_add_text as *mut PgNode, a0, col.cast_mut())
    };
    out[0] = value?;
    Ok(out[0])
}
pub fn qual_text_qual_of(a0: *mut PgNode) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    let mut qbuf = [0u64; 16];
    let mut col: *const PgNode = ptr::null();
    let is_tq = invoke::bool_ptr_u32_ptr_ptr(
        sift_text_qual_of as *mut PgNode,
        a0,
        1,
        qbuf.as_mut_ptr().cast(),
        (&raw mut col).cast(),
    )?;
    if is_tq != 0 {
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    let mut loc = false;
    out[0] = invoke::i64_ptr_u32_ptr_ptr(
        sift_agg_calendar_step as *mut PgNode,
        a0,
        1,
        (&raw mut col).cast(),
        (&raw mut loc).cast(),
    )?;
    Ok(out[0])
}
pub fn node_has_param(a0: *mut PgNode) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(agg_node_has_param as *mut PgNode, a0)?)
}
pub fn input_init_info(a0: *mut PgNode, a1: *mut PgNode) -> Result<(), SiftError> {
    fd_set(
        a1,
        FD_SIFTAGGINPUT_INDEXOID,
        fd_get(a0, FD_INDEXOPTINFO_INDEXOID),
    );
    invoke::void_ptr_ptr(sift_agg_input_init_info as *mut PgNode, a1, a0)?;

    Ok(())
}
pub fn operator_strategy(a0: *mut PgNode, a1: u64, i1: i64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0], u[1] = [a1], i = [i1 - 1]);
    Ok(op_d(4, ap)?.action & 0xFFFF)
}
pub fn build_scan_keys(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: *mut PgNode,
    a3: u64,
    a4: u64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let (sk, rt, nstd, nrt) = hybrid::build_scan_keys(a0, a1, a2, false)?;
        let (sk_sz, rt_sz) = (
            struct_size(SZ_SCANKEYDATA) as usize,
            struct_size(SZ_INDEXRUNTIMEKEYINFO) as usize,
        );
        let dst = pg::alloc((((nstd as usize + a3 as usize).max(1)) * sk_sz) as u64)?;
        let drt = pg::alloc((((nrt as usize + a4 as usize).max(1)) * rt_sz) as u64)?;
        unsafe {
            if nstd > 0 {
                ptr::copy_nonoverlapping(
                    sk.cast::<u8>(),
                    dst.cast::<u8>(),
                    (nstd as usize) * sk_sz,
                );
            }
            if nrt > 0 {
                ptr::copy_nonoverlapping(rt.cast::<u8>(), drt.cast::<u8>(), (nrt as usize) * rt_sz);
            }
        }
        out[1..4].copy_from_slice(&[
            (drt) as usize as u64,
            (nstd as u32 as u64) | ((nrt as u32 as u64) << 32),
            (sk) as usize as u64,
        ]);
        (dst) as usize as u64
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn set_indexruntimekeyinfo_scan_key(
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
) -> Result<(), SiftError> {
    let rt_sz = struct_size(SZ_INDEXRUNTIMEKEYINFO);
    let rk = u2p(a0 + a1 * rt_sz);
    let old_sk = fd_get(rk, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY);
    fd_set(rk, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY, a2 + (old_sk - a3));
    Ok(())
}
pub fn op_args(
    a0: u64,
    a1: *mut PgNode,
    a2: *mut PgNode,
    a3: u64,
    a4: u64,
    a5: u64,
    i1: i64,
) -> Result<u64, SiftError> {
    let (sk_sz, rt_sz) = (
        struct_size(SZ_SCANKEYDATA),
        struct_size(SZ_INDEXRUNTIMEKEYINFO),
    );
    if i1 < 0 {
        let rk = u2p(a0 + (a1 as usize as u64) * rt_sz);
        let old_sk = fd_get(rk, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY);
        fd_set(
            rk,
            FD_INDEXRUNTIMEKEYINFO_SCAN_KEY,
            (a2 as usize as u64) + (old_sk - a3),
        );
        Ok(0)
    } else {
        let args = read::op_args(a2).cast::<c_void>();
        let v = list_node(args.cast(), 0);
        let arg = list_node(args.cast(), 1);
        let vatt = read::var_attno(v) as i64;
        let opno = fd_get(a2, FD_OPEXPR_OPNO);
        let coll = fd_get(a2, FD_OPEXPR_INPUTCOLLID);
        let opf = arr_rw(
            field_pointer(a1, FD_RELATIONDATA_RD_OPFAMILY),
            4,
            (vatt - 1) as u64,
            false,
            0,
        );
        let strat = invoke::int_u32_u32(sift_agg_qual_private_strategy as *mut PgNode, opno, opf)?;
        let aty = pg::expression_info(arg.cast())?;
        let k = u2p(a3 + (i1 as u64) * sk_sz);
        unsafe { ptr::write_bytes(k.cast::<u8>(), 0, sk_sz as usize) };
        fd_set(k, FD_SCANKEYDATA_SK_ATTNO, vatt as u64);
        fd_set(k, FD_SCANKEYDATA_SK_STRATEGY, strat);
        fd_set(k, FD_SCANKEYDATA_SK_SUBTYPE, aty.ty);
        fd_set(k, FD_SCANKEYDATA_SK_COLLATION, coll);
        if node_tags(arg.cast(), false).1 == 7 {
            fd_set(k, FD_SCANKEYDATA_SK_ARGUMENT, read::const_value(arg));
            Ok(0)
        } else {
            let ei = pg::init_expr(arg.cast(), u2p(a0))?;
            let ti = pg::type_layout(aty.ty as u32)?;
            let rk = u2p(a4 + a5 * rt_sz);
            fd_set_ptr(rk, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY, k);
            fd_set_ptr(rk, FD_INDEXRUNTIMEKEYINFO_KEY_EXPR, ei);
            fd_set(
                rk,
                FD_INDEXRUNTIMEKEYINFO_KEY_TOASTABLE,
                u64::from(ti.len == -1),
            );
            Ok(1)
        }
    }
}
pub fn relation_info(a0: *mut PgNode) -> Result<u64, SiftError> {
    let relation_info = inspect::relation_info(a0);
    Ok(relation_info.oid)
}
pub fn set_aggsplitquals_text_fields(a0: *mut PgNode) -> Result<(), SiftError> {
    fd_set_ptr(a0, FD_SIFTAGGSPLITQUALS_TEXT, ptr::null_mut::<PgNode>());
    fd_set(a0, FD_SIFTAGGSPLITQUALS_HAS_MACHINE, 0);
    Ok(())
}
pub fn aggsplitquals_text(a0: u64) -> Result<*mut PgNode, SiftError> {
    Ok(fd_ptr(u2p(a0), FD_SIFTAGGSPLITQUALS_TEXT))
}
pub fn input_add_text(a0: *mut PgNode, a1: *mut PgNode) -> Result<u64, SiftError> {
    Ok(invoke::int_ptr_ptr(
        sift_agg_input_add_text as *mut PgNode,
        a0,
        a1,
    )?)
}
pub fn wrap_filtered_source(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: *mut PgNode,
) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let mut out = [ptr::null_mut::<PgNode>(); 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    out[0] = {
        pack!(ap, p = [a0, a1, a2].map(|p| p.cast::<c_void>()));
        let r = op_d(6, ap)?;
        out[1] = r.input.cast();
        r.plan.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn join_exec(a0: *mut PgNode, a1: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [14], p = [a0, a1])?;
    Ok(ap.action)
}
pub fn context_zero(a0: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(pg::context_zero(a0, 128)?)
}
pub fn qual_context_zero(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: *mut PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let st = pg::context_zero(a0, 128)?;
        let mut v: *const PgNode = ptr::null();
        invoke::bool_ptr_ptr_u32_ptr_ptr(
            sift_agg_step_open as *mut PgNode,
            a0,
            a1,
            1,
            st,
            (&raw mut v).cast(),
        )?;
        out[1] = invoke::int_ptr_ptr(sift_agg_input_add_var as *mut PgNode, a2, v.cast_mut())?;
        (st) as usize as u64
    };
    Ok((out[0], out[1]))
}
pub fn compile_machine(a0: *mut PgNode, a1: u64, a2: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [
            a0,
            a1 as usize as *mut PgNode,
            a2 as usize as *mut PgNode,
            ptr::null_mut::<PgNode>().cast(),
            ptr::null_mut::<PgNode>().cast()
        ]
        .map(|p| p.cast::<c_void>()),
        u[1] = [0],
        i = [1]
    );
    let r = op_d(3, ap)?;

    Ok((r.plan) as usize as u64)
}
pub fn index_expression_operator(a0: *mut PgNode, a1: u64, i1: i64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    let value: Result<u64, SiftError> = {
        pack!(ap, p = [a0], u[1] = [a1], i = [i1]);
        let r = op_d(4, ap)?;
        if a0.is_null() {
            return {
                out[0] = 0;
                Ok(out[0])
            };
        }
        if i1 < 0 {
            out[1..3].copy_from_slice(&[r.value, r.flags]);
            Ok((r.plan) as usize as u64)
        } else {
            Ok(r.action)
        }
    };
    out[0] = value?;
    Ok(out[0])
}
pub fn type_base(
    a0: *mut PgNode,
    a1: u64,
    a2: *mut PgNode,
    a3: *mut PgNode,
    i1: i64,
) -> Result<*mut PgNode, SiftError> {
    let vt = fd_get(a2, FD_VAR_VARTYPE);
    let vm = fd_get(a2, FD_VAR_VARTYPMOD);
    let vc = fd_get(a2, FD_VAR_VARCOLLID);
    let bt = pg::type_base(vt as u32)?;
    let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
    let nv = pg::make_var(idx_var, i1, bt, vm as i64, vc, 0)?;
    let cp_arg = pg::ast_copy(a3)?;
    let args = pg::list2(nv, cp_arg)?;
    let q = pg::ast_copy(a0)?;
    let oa = pg::operator_info(a1)?;
    fd_set(q, FD_OPEXPR_OPNO, a1);
    fd_set(q, FD_OPEXPR_OPFUNCID, oa.function);
    fd_set_ptr(q, FD_OPEXPR_ARGS, args);
    Ok(q)
}
pub fn qual_type_base(
    a0: *mut PgNode,
    a2: *mut PgNode,
    a3: *mut PgNode,
    i1: i64,
) -> Result<*mut PgNode, SiftError> {
    let vt = fd_get(a2, FD_VAR_VARTYPE);
    let vm = fd_get(a2, FD_VAR_VARTYPMOD);
    let vc = fd_get(a2, FD_VAR_VARCOLLID);
    let bt = pg::type_base(vt as u32)?;
    let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
    let nv = pg::make_var(idx_var, i1, bt, vm as i64, vc, 0)?;
    let cp_arg = pg::ast_copy(a3)?;
    let args = pg::list2(nv, cp_arg)?;
    let q = pg::ast_copy(a0)?;
    fd_set_ptr(q, FD_SCALARARRAYOPEXPR_ARGS, args);
    Ok(q)
}
pub fn split_machine_clause(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: *mut PgNode,
    a3: *mut PgNode,
    a4: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0, a1, a2, a3, ptr::null_mut::<PgNode>().cast()].map(|p| p.cast::<c_void>()),
        u[1] = [a4],
        i = [2]
    );
    let r = op_d(3, ap)?;

    Ok(r.action)
}
pub fn change_vars(a0: *mut PgNode, a1: u64, a2: u64) -> Result<(), SiftError> {
    let _ = pg::ast_change_vars(a0, a1, a2, 0)?;
    Ok(())
}
pub fn append(a0: *mut PgNode, a1: *mut PgNode) -> Result<(), SiftError> {
    let cur = field_pointer(a0, FD_SIFTAGGSPLITQUALS_TEXT);
    let nw = pg::append(cur, a1)?;
    fd_set_ptr(a0, FD_SIFTAGGSPLITQUALS_TEXT, nw);
    Ok(())
}
pub fn compile_split_quals(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: *mut PgNode,
    a3: u64,
    a4: u64,
    a5: *mut PgNode,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0, a1, a2, a3 as usize as *mut PgNode, a5].map(|p| p.cast::<c_void>()),
        u[1] = [a4],
        i = [3]
    );
    let r = op_d(3, ap)?;

    Ok(r.action)
}
pub fn filter_batch(
    a0: *mut PgNode,
    a1: *mut PgNode,
    a2: *mut PgNode,
    a3: *mut PgNode,
    a4: *mut PgNode,
    a5: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0, a1, a2, a3, a4].map(|p| p.cast::<c_void>()),
        u[1] = [a5],
        i = [10]
    );
    Ok(op_d(10, ap)?.action)
}
pub fn vexpr_ctx_new(a0: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(invoke::ptr_ptr(sift_vexpr_ctx_new as *mut PgNode, a0)?)
}
pub fn pipe_column(
    a0: *mut PgNode,
    a1: u64,
    a2: *mut PgNode,
    a3: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0, a2, a3].map(|p| p.cast::<c_void>()),
        u[1] = [a1],
        i = [12]
    );
    Ok(op_d(10, ap)?.plan.cast())
}
