use crate::pg::planner_node;
use crate::plan::fields::{child, field};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

use crate::plan::abi::star;
use crate::plan::host::client::{fd_batch, fd_get, fd_ptr, fd_set, field_pointer, list_node};
use crate::plan::host::inlines::copy_string;
use crate::plan::host::scope::run::*;
use crate::plan::host::{inspect, invoke, operations, pg};
use crate::plan::order::osa::osa_shippable;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as pg_type;
use sift_pg_sys::pg::{GetDefaultOpClass, func_parallel, func_volatile, get_func_name};
pub fn star_plan(a: &mut crate::plan::host::operations::ApStarPlan) -> Result<bool, SiftError> {
    match a.action {
        1 if planner_node::<pg_type::Param>(&a.plan.cast()).map_or(0, |v| v.paramkind().0 as u64) != 1 => {
            let pk = planner_node::<pg_type::Param>(&a.plan.cast()).map_or(0, |v| v.paramkind().0 as u64);
            if pk != 0 || a.expression.is_null() {
                a.action = if pk == 0 && a.kind != 0 { 2 } else { 0 };
                return Ok(true);
            }
            let (mut ad, mut an) = (0u64, false);
            if unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_param_value(
                        a.expression.cast(),
                        a.plan.cast(),
                        (&raw mut ad).cast(),
                        (&raw mut an).cast(),
                    ))
                })
            }? == 0
            {
                a.action = 0;
            } else {
                *a = crate::plan::host::operations::ApStarPlan::default().with_u(&[1, ad, u64::from(an)]);
            }
            Ok(true)
        }
        2 => {
            let mut ra = crate::plan::host::operations::ApStarPlan { action: 2, value: a.value, ..Default::default() };
            operations::pg_star_plan(&mut ra)?;
            let [tfn_id, ffn, cfn, sfn, dfn, tty] =
                [ra.action, ra.value, ra.flags, ra.serialize_fn, ra.deserialize_fn, ra.transition_type];
            let ti = pg::type_layout(tty as u32)?;
            let (tl, bv) = (ti.len, ti.byval != 0);
            let agg_oid = a.value;
            let (vol, par, pgcat, combine_volatile, osa_node) = unsafe {
                pg_try_call(|| {
                    let volatile = |oid: u64| oid != 0 && func_volatile(oid as u32) as u8 == b'v';
                    let safe = |oid: u64| oid == 0 || func_parallel(oid as u32) as u8 == b's';
                    (
                        volatile(tfn_id) || volatile(ffn),
                        [agg_oid, tfn_id, cfn, sfn, dfn].into_iter().all(safe),
                        get_func_namespace(agg_oid as u32) == 11,
                        volatile(cfn),
                        PgRef::from_raw(a.plan.cast()),
                    )
                })
            }?;
            let osa = osa_node.map_or(Ok(false), osa_shippable)?;
            a.action = u64::from(vol)
                | (u64::from(cfn != 0) << 1)
                | (u64::from(is_polymorphic(tty as u32)) << 2)
                | (u64::from(combine_volatile) << 3)
                | (u64::from(tty == 2281) << 4)
                | (u64::from(sfn != 0 && dfn != 0) << 5)
                | (u64::from(par) << 6)
                | (u64::from(pgcat) << 7)
                | (u64::from(!bv && tl <= 0) << 8)
                | (u64::from(osa) << 9);
            a.plan = if pgcat {
                (unsafe { pg_try_call(|| (get_func_name((agg_oid) as u32)).cast::<PgNode>()) }?).cast()
            } else {
                ptr::null_mut()
            };
            Ok(true)
        }
        8 => {
            let rel = a.plan;
            let tbl = fd_ptr(rel.cast_const().cast(), FD_SIFTAGGREL_TABLE);
            let rid = fd_get(rel.cast_const().cast(), FD_SIFTAGGREL_RELOID);
            let ix = fd_ptr(rel.cast_const().cast(), FD_SIFTAGGREL_INDEX);
            let ops = fd_ptr(rel.cast_const().cast(), FD_SIFTAGGREL_OPS);
            let np = fd_get(rel.cast_const().cast(), FD_SIFTAGGREL_NUMERIC_PATHS);
            let ic = fd_get(rel.cast_const().cast(), FD_SIFTAGGREL_INT_CASTS);
            let jb = fd_ptr(ops, FD_SIFTSTOREOPS_JSONB);
            let leaf: i64 = if jb.is_null() {
                -1
            } else if a.value != 0 {
                match invoke::live!(jb.cast::<sift_pg_agg_exec::abi::win_topn::CSiftJsonbOps>())
                    .and_then(|j| j.member_leaf)
                {
                    Some(ml) => i64::from(invoke::caught!(ml, rid as u32, a.kind as i32, a.input.cast())?),
                    None => -1,
                }
            } else {
                let kl = invoke::need(
                    invoke::live!(jb.cast::<sift_pg_agg_exec::abi::win_topn::CSiftJsonbOps>()).and_then(|j| j.key_leaf),
                    "jsonb ops have no key leaf",
                )?;
                let oid = if !tbl.is_null() { rid } else { field!(&ix, IndexOptInfo, indexoid) as u64 };
                i64::from(invoke::caught!(kl, oid as u32, !tbl.is_null(), a.kind as i32, a.input.cast())?)
            };
            let d = if leaf >= 0 {
                let lvs = unsafe { pg_try_call(|| (sift_agg_rel_leaves(rel.cast())).cast::<PgNode>()) }?;
                u2p(fd_get(lvs, FD_SIFTCOLSCHEMA_COLS) + (leaf as u64) * struct_size(SZ_SIFTCOLDEF))
            } else {
                ptr::null_mut()
            };
            let [ev, pc, ke, kp] = if !jb.is_null() {
                fd_batch(
                    jb,
                    [
                        FD_SIFTJSONBOPS_EXACT_VALUES,
                        FD_SIFTJSONBOPS_PATH_CASTS,
                        FD_SIFTJSONBOPS_KEY_EXISTS,
                        FD_SIFTJSONBOPS_KEY_PRESENCE,
                    ],
                )
            } else {
                [0; 4]
            };
            let (dpar, dkind, dstore, dtype, dflags, has_k) = if !d.is_null() {
                let pa = fd_get(d, FD_SIFTCOLDEF_PARENT);
                let k = fd_get(d, FD_SIFTCOLDEF_KIND);
                let st = fd_get(d, FD_SIFTCOLDEF_STORE);
                let ty = fd_get(d, FD_SIFTCOLDEF_TYPE);
                let fl = fd_get(d, FD_SIFTCOLDEF_FLAGS);
                let ln = fd_get(d, FD_SIFTCOLDEF_LANE);
                let pth = fd_ptr(d, FD_SIFTCOLDEF_PATH);
                let has_p = !pth.is_null() && unsafe { *pth.cast::<u8>() } != 0;
                let hk = st != 5 && has_p && ln == 0 && (fl & 0x60) == 0;
                (pa as i16 as u16, k, st, ty, fl, hk)
            } else {
                ((-1i16) as u16, 0, 0, 0, 0, false)
            };
            let b = u64::from(!tbl.is_null())
                | (u64::from(!jb.is_null()) << 1)
                | (u64::from(ev != 0) << 2)
                | (u64::from(pc != 0) << 3)
                | (u64::from(ke != 0) << 4)
                | (u64::from(kp != 0) << 5)
                | (u64::from(np != 0) << 6)
                | (u64::from(ic != 0) << 7)
                | (u64::from(has_k) << 8);
            let dpack = if !d.is_null() {
                (dkind & 0xFF) | ((dstore & 0xFF) << 8) | ((dtype & 0xFFFF) << 16) | ((dflags & 0xFFFF_FFFF) << 32)
            } else {
                0
            };
            *a = crate::plan::host::operations::ApStarPlan::default().with_u(&[
                (leaf as u32 as u64) | (u64::from(dpar) << 32),
                b,
                dpack,
            ]);
            Ok(true)
        }
        9 => {
            let q = a.plan;
            let kind = int_val(q.cast(), 0);
            let att = int_val(q.cast(), 1);
            let ops = pg::store_ops(a.value, a.flags != 0)?;
            let jb = field_pointer(ops, FD_SIFTSTOREOPS_JSONB);
            let key = if kind == 3 { ptr::null_mut() } else { child!(&list_node(q.cast(), 2), String, sval).as_ptr() };
            let leaf: i64 = if !key.is_null() {
                let dup = copy_string(key.cast())?;
                let snode = pg::make_string(dup, 0)?;
                let l1 = pg::list1(snode)?;
                let ops = invoke::live!(jb.cast::<sift_pg_agg_exec::abi::win_topn::CSiftJsonbOps>());
                let leaf = invoke::need(ops.and_then(|j| j.key_leaf), "missing jsonb key leaf")?;
                i64::from(invoke::caught!(leaf, a.value as u32, a.flags != 0, att as i32, l1.cast())?)
            } else {
                int_val(q.cast(), 2)
            };
            let nk_ptr = a.expression.cast::<c_int>();
            let idx = unsafe {
                let cur = *nk_ptr;
                *nk_ptr = cur + 1;
                cur as u64
            };
            let sk = a.input.wrapping_byte_add((idx * struct_size(SZ_SCANKEYDATA)) as usize);
            unsafe {
                sift_pg_base::guard::opt_slice_mut(sk.cast::<u8>(), struct_size(SZ_SCANKEYDATA) as usize).fill(0);
            }
            let (strat, arg) = if key.is_null() {
                let st = int_val(q.cast(), 3) as u64;
                let nn = u64::from(int_val(q.cast(), 4) as u32);
                (33u64, ((leaf as u64) << 36) | ((st & 0xF) << 32) | nn)
            } else if kind == 1 {
                (30u64, (cstr_to_text(unsafe { PgRef::from_raw(key.cast()) })?) as usize as u64)
            } else {
                let mask = int_val(q.cast(), 3) as u32 as u64;
                (32u64, ((leaf as u64) << 16) | mask)
            };
            fd_set(sk.cast(), FD_SCANKEYDATA_SK_ATTNO, att as u64);
            fd_set(sk.cast(), FD_SCANKEYDATA_SK_STRATEGY, strat);
            fd_set(sk.cast(), FD_SCANKEYDATA_SK_ARGUMENT, arg);
            Ok(true)
        }
        10 if a.kind == 6 || a.kind == 7 => {
            let idx = a.value * star::SIFT_STAR_MAX_PAY as u64 + a.flags;
            let base = fd_addr(a.plan.cast(), FD_AGGPLAN_DIM_PEXPR);
            if a.kind == 6 {
                a.plan = u2p(arr_rw(base, 8, idx, false, 0)).cast();
            } else {
                arr_rw(base, 8, idx, true, (a.input) as usize as u64);
            }
            Ok(true)
        }
        10 if a.kind == 11 => {
            let layout = sift_agg_vexpr::agg_root::agg_vec_type_decode(a.value as u32, a.flags as i32);
            a.kind = layout.map_or(0, |(_, _, scale)| i64::from(scale));
            Ok(true)
        }
        11 if a.kind == 3 => {
            let cr = a.input;
            if a.attribute == 3 {
                let opc = unsafe { pg_try_call(|| (GetDefaultOpClass((23) as u32, (403) as u32)) as u64) }?;
                let fam = pg::opclass_family(opc as u32)?;
                let oa = pg::operator_strategy(a.value, fam)?;
                a.action = oa;
                return Ok(true);
            }
            if cr.is_null() && a.attribute == 0 {
                let natts = fd_get(a.plan.cast_const().cast(), FD_SIFTSTORESCHEMA_NATTS) as i64;
                let att = a.flags as i64;
                let af = fd_ptr(a.plan.cast_const().cast(), FD_SIFTSTORESCHEMA_ATT_FIRST);
                let in_st = att > 0 && att <= natts && (arr_rw(af, 4, att as u64, false, 1) as i64) >= 0;
                let ex = in_st && unsafe { store_table_col_exact(a.plan.cast(), att as i16) }?;
                a.action = u64::from(in_st) | (u64::from(ex) << 1);
                return Ok(true);
            }
            let _ = (
                sift_col_rel as *const PgNode,
                sift_col_numeric_key_fits as *const PgNode,
                sift_store_ops_require as *const PgNode,
            );
            Ok(false)
        }
        _ => Ok(false),
    }
}
fn int_val(q: *mut PgNode, i: i64) -> i64 {
    inspect::integer_value(list_node(q.cast(), i).cast()) as i64
}
