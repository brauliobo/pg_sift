use crate::pg::{NodeOpt, node_ptr, planner_node};
use crate::plan::fields::{field, set_fields};
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as pg_type;
#[cfg(feature = "host-pg")]
pub mod jsonb;
use super::{op_d, u2p};
use crate::plan::host::client::{list_node, list_ptr, node_tags, read, struct_size};
use crate::plan::host::exec::hybrid;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::pack;
use crate::plan::host::{inspect, pg};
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
use crate::hooks::{sift_store_ops_any, sift_vexpr_ctx_new};
use crate::ile::util::input_holds_impl;
use crate::plan::expr::lower::{sift_agg_input_add_text, sift_agg_input_add_var, sift_agg_input_init_info};
pub fn index_key_columns(a0: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    out[0] = {
        pack!(ap, p = [a0.as_ptr()], u[1] = [0], i = [-1]);
        let r = op_d(4, ap)?;
        if a0.is_none() {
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
pub fn store_ops_for_oid(a0: NodeOpt<'_>, a1: u64, a2: u64, i1: i64) -> Result<u64, SiftError> {
    let value: Result<u64, SiftError> = {
        let input = unsafe { &*a0.as_ptr().cast::<sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput>() };
        let is_tbl = u64::from(input.is_table);
        let idx_oid = input.indexoid;
        let ok_jb = if a1 != 3802 {
            true
        } else if is_tbl == 0 {
            false
        } else {
            let ops = crate::hooks::store_ops_for_oid(idx_oid as u32, true)?.cast_mut().cast::<PgNode>();
            let features = inspect::features(crate::plan::host::invoke::live!(
                ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()
            ));
            (features.json & 1) != 0
        };
        if !ok_jb || !sift_store_ops_any() {
            return Ok(0);
        }
        Ok(u64::from(unsafe { input_holds_impl(&*a0.as_ptr().cast(), i1 as i32, a2 as u32)? }))
    };
    Ok(value?)
}
pub fn type_scale(a0: u64, a1: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, u[1] = [a0, a1], i = [11]);
    Ok(op_d(10, ap)?.kind as u64)
}
pub fn machine_eligible(a0: NodeOpt<'_>, a1: u64, a2: u64, a3: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0.as_ptr() as usize as u64, a1, a2, a3, 0].map(u2p), u[1] = [0], i = [0]);
    let r = op_d(3, ap)?;

    Ok(r.action)
}
pub fn text_qual_of(
    input: &mut crate::plan::expr::lower::CSiftAggInput,
    clause: NodeOpt<'_>,
    out: NodeOpt<'_>,
) -> Result<i32, SiftError> {
    let mut qbuf = [0u64; 16];
    let dst = out.or_else(|| unsafe { PgRef::from_raw(qbuf.as_mut_ptr().cast()) });
    let (holds, col) = crate::plan::pb::misc::text_qual_of_rs(crate::plan::pb::expr_ref(clause), 1, dst)?;
    if !holds {
        return Ok(-1);
    }
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_agg_input_add_text(input, col.as_ptr().cast())) }
}
pub fn qual_text_qual_of(clause: NodeOpt<'_>) -> Result<i64, SiftError> {
    let mut qbuf = [0u64; 16];
    if crate::plan::pb::misc::text_qual_of_rs(crate::pg::tagged(clause), 1, unsafe {
        PgRef::from_raw(qbuf.as_mut_ptr().cast())
    })?
    .0
    {
        return Ok(0);
    }
    crate::plan::pb::qual_fuse::calendar_step_rs(crate::plan::pb::typed(clause), 1).map(|(step, _, _)| step)
}
crate::plan::host::pg::pg_direct!(pub input_init_info(a0: NodeOpt<'_>, a1: *mut PgNode) -> () => {(*a1.cast::<sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput>()).indexoid = field!(a0, IndexOptInfo, indexoid);
    sift_agg_input_init_info(a1.cast(), a0.as_ptr().cast())});
pub fn operator_strategy(a0: NodeOpt<'_>, a1: u64, i1: i64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0.as_ptr()], u[1] = [a1], i = [i1 - 1]);
    Ok(op_d(4, ap)?.action & 0xFFFF)
}
pub fn build_scan_keys(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: u64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let (sk, rt, nstd, nrt) = hybrid::build_scan_keys(a0.as_ptr(), a1.as_ptr(), a2.as_ptr(), false)?;
    let (sk_sz, rt_sz) = (struct_size(SZ_SCANKEYDATA) as usize, struct_size(SZ_INDEXRUNTIMEKEYINFO) as usize);
    let dst = pg::alloc((((nstd as usize + a3 as usize).max(1)) * sk_sz) as u64)?;
    let drt = pg::alloc((((nrt as usize + a4 as usize).max(1)) * rt_sz) as u64)?;
    unsafe {
        if nstd > 0 {
            sift_pg_base::guard::copy_opt(sk.cast::<u8>(), dst.cast::<u8>(), (nstd.max(0) as usize) * sk_sz);
        }
        if nrt > 0 {
            sift_pg_base::guard::copy_opt(rt.cast::<u8>(), drt.cast::<u8>(), (nrt.max(0) as usize) * rt_sz);
        }
    }
    Ok((
        (dst) as usize as u64,
        (drt) as usize as u64,
        (nstd as u32 as u64) | ((nrt as u32 as u64) << 32),
        (sk) as usize as u64,
    ))
}
pub fn set_indexruntimekeyinfo_scan_key(a0: u64, a1: u64, a2: u64, a3: u64) -> Result<(), SiftError> {
    unsafe {
        let rk = &mut *u2p(a0).cast::<pg_type::IndexRuntimeKeyInfo>().add(a1 as usize);
        let offset = rk.scan_key.offset_from(u2p(a3).cast());
        rk.scan_key = u2p(a2).cast::<pg_type::ScanKeyData>().offset(offset);
    }
    Ok(())
}
pub fn op_args(
    a0: u64,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: u64,
    a5: u64,
    i1: i64,
) -> Result<u64, SiftError> {
    if i1 < 0 {
        set_indexruntimekeyinfo_scan_key(a0, a1.as_ptr() as u64, a2.as_ptr() as u64, a3)?;
        Ok(0)
    } else {
        let args = read::op_args(a2.as_ptr()).cast::<c_void>();
        let v = list_node(args.cast(), 0);
        let arg = list_node(args.cast(), 1);
        let vatt = read::var_attno(v) as i64;
        let op = crate::pg::tagged(a2).and_then(|n| n.operator()).map(|(_, op)| op);
        let opno = op.map_or(0, |v| v.opno() as u64);
        let coll = op.map_or(0, |v| v.inputcollid() as u64);
        let opf = unsafe { *(*a1.as_ptr().cast::<pg_type::RelationData>()).rd_opfamily.add((vatt - 1) as usize) };
        let strat = crate::plan::qual::batch::qual_private_strategy_rs(opno as u32, opf as u32)? as i64 as u64;
        let aty = pg::expression_info(arg.cast())?;
        let key = pg_type::ScanKeyData {
            sk_attno: vatt as _,
            sk_strategy: strat as _,
            sk_subtype: aty.ty as _,
            sk_collation: coll as _,
            ..pg_type::ScanKeyData::new_zeroed()
        };
        let k = unsafe {
            let k = u2p(a3).cast::<pg_type::ScanKeyData>().add(i1 as usize);
            k.write(key);
            k
        };
        if node_tags(arg.cast(), false).1 == 7 {
            unsafe { (*k).sk_argument = read::const_value(planner_node(&arg)) as _ };
            Ok(0)
        } else {
            let ei = pg::init_expr(arg.cast(), u2p(a0))?;
            let ti = pg::type_layout(aty.ty as u32)?;
            let runtime =
                pg_type::IndexRuntimeKeyInfo { scan_key: k, key_expr: ei.cast(), key_toastable: ti.len == -1 };
            unsafe { u2p(a4).cast::<pg_type::IndexRuntimeKeyInfo>().add(a5 as usize).write(runtime) };
            Ok(1)
        }
    }
}
pub fn relation_info(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let relation_info = inspect::relation_info(unsafe { sift_pg_base::pg::planner::live(a0.as_ptr())? });
    Ok(relation_info.oid)
}
fn split_quals<'a>(node: NodeOpt<'a>) -> Result<&'a mut sift_pg_agg_exec::abi::win_topn::CSiftAggSplitQuals, SiftError> {
    let ptr = node.ok_or_else(|| SiftError::invariant("missing split quals"))?.as_ptr();
    Ok(unsafe { &mut *ptr.cast() })
}
pub fn set_aggsplitquals_text_fields(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    let split = split_quals(a0)?;
    split.text = ptr::null_mut();
    split.has_machine = false;
    Ok(())
}
pub fn wrap_filtered_source<'pg>(
    cx: NodeOpt<'pg>,
    inner: NodeOpt<'pg>,
    source: NodeOpt<'pg>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [cx.as_ptr(), inner.as_ptr(), source.as_ptr()].map(|p| p.cast::<c_void>()));
    Ok(unsafe { PgRef::from_raw(op_d(6, ap)?.plan.cast()) })
}
pub fn qual_context_zero(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let st = pg::context_zero(a0.as_ptr(), 128)?;
        let v = unsafe {
            crate::plan::pb::qual_fuse::open_step(
                PgRef::from_raw(a0.as_ptr().cast()),
                crate::plan::pb::expr_ref(a1),
                PgRef::from_raw(st.cast()),
            )
        }?;
        out[1] = unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                sift_agg_input_add_var(a2.as_ptr().cast(), v.map_or(ptr::null_mut(), |v| v.as_ptr().cast()))
            })
        }? as u64;
        (st) as usize as u64
    };
    Ok((out[0], out[1]))
}
pub fn compile_machine(a0: NodeOpt<'_>, a1: u64, a2: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0.as_ptr(), node_ptr(a1), node_ptr(a2), ptr::null_mut(), ptr::null_mut()].map(|p| p.cast::<c_void>()),
        u[1] = [0],
        i = [1]
    );
    let r = op_d(3, ap)?;

    Ok((r.plan) as usize as u64)
}
pub fn index_expression_operator(a0: NodeOpt<'_>, a1: u64, i1: i64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    let value: Result<u64, SiftError> = {
        pack!(ap, p = [a0.as_ptr()], u[1] = [a1], i = [i1]);
        let r = op_d(4, ap)?;
        if a0.is_none() {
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
pub fn type_base<'pg>(
    memory: McxtRef<'pg>,
    a0: NodeOpt<'_>,
    op: Option<u32>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    i1: i64,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let vt = field!(a2, Var, vartype) as u64;
        let vm = field!(a2, Var, vartypmod) as u64;
        let vc = field!(a2, Var, varcollid) as u64;
        let bt = pg::type_base(vt as u32)?;
        let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
        let nv = pg::make_var(idx_var, i1, bt, vm as i64, vc, 0)?;
        let cp_arg = pg::ast_copy(a3.as_ptr())?;
        let args = pg::list2(nv, cp_arg)?;
        let q = pg::ast_copy(a0.as_ptr())?;
        if let Some(oid) = op {
            let a1 = u64::from(oid);
            let oa = pg::operator_info(a1)?;
            set_fields!(q, OpExpr, opno = (a1) as _, opfuncid = (oa.function) as _, args = args.cast());
        } else {
            set_fields!(q, ScalarArrayOpExpr, args = args.cast());
        }
        unsafe { sift_pg_base::pg::planner::live(q) }
    })
}
pub fn split_machine_clause(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0.as_ptr(), a1.as_ptr(), a2.as_ptr(), a3.as_ptr(), ptr::null_mut()].map(|p| p.cast::<c_void>()),
        u[1] = [a4],
        i = [2]
    );
    let r = op_d(3, ap)?;

    Ok(r.action)
}
pub fn change_vars(a0: NodeOpt<'_>, a1: u64, a2: u64) -> Result<(), SiftError> {
    let _ = pg::ast_change_vars(a0.as_ptr(), a1, a2, 0)?;
    Ok(())
}
pub fn append(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<(), SiftError> {
    let split = split_quals(a0)?;
    let list = pg::append(split.text.cast(), a1.as_ptr())?;
    split.text = list.cast();
    Ok(())
}
pub fn compile_split_quals(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: u64,
    a5: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0.as_ptr(), a1.as_ptr(), a2.as_ptr(), node_ptr(a3), a5.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [a4],
        i = [3]
    );
    let r = op_d(3, ap)?;

    Ok(r.action)
}
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_pg_agg_abi::vector::CSiftVec;
pub fn filter_batch(
    ctx: NodeOpt<'_>,
    vx_ptr: NodeOpt<'_>,
    cols: &[CSiftVec],
    in_mask: &[u64; SIFT_VEC_WORDS],
    out_mask: &mut [u64; SIFT_VEC_WORDS],
    n_raw: u16,
) -> Result<u16, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [
            ctx.as_ptr(),
            vx_ptr.as_ptr(),
            cols.as_ptr().cast_mut().cast(),
            in_mask.as_ptr().cast_mut().cast(),
            out_mask.as_mut_ptr().cast()
        ],
        u[1] = [u64::from(n_raw)],
        i = [10]
    );
    Ok(op_d(10, ap)?.action as u16)
}
pub fn node_has_param(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::has_any_param_impl(planner_node(&a0.as_ptr().cast()))?))
}
pub fn aggsplitquals_text(sq: NodeOpt<'_>) -> PgListRef<'_, PgNode> {
    unsafe {
        PgListRef::from_raw(
            (*sq.as_ptr().cast::<sift_pg_agg_exec::abi::win_topn::CSiftAggSplitQuals>()).text.cast(),
        )
    }
}
crate::plan::host::pg::pg_direct!(pub input_add_text(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> u64 => sift_agg_input_add_text(a0.as_ptr().cast(), a1.as_ptr().cast()) as u64);
pub fn context_zero(cx: PgRef<'_, PgNode>) -> Result<PgRef<'_, PgNode>, SiftError> {
    let q = pg::context_zero(cx.as_ptr(), 128)?;
    unsafe { sift_pg_base::pg::planner::live(q) }
}
crate::plan::host::pg::pg_direct!(pub vexpr_ctx_new(a0: *mut PgNode) -> *mut PgNode => sift_vexpr_ctx_new(a0.cast()).cast::<PgNode>());
