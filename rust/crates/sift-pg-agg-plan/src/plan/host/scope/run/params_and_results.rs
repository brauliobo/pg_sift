use crate::pg::{planner_list, planner_node};
use crate::plan::fields::{child, field};
use crate::plan::host::invoke::caught;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};

use crate::plan::host::client::list_node;
use crate::plan::host::inlines::copy_string;
use crate::plan::host::scope::run::*;
use crate::plan::host::{inspect, invoke, operations, pg};
use crate::plan::order::osa::osa_shippable;
use sift_abi::PgNode;
use sift_pg_agg_exec::abi::win_topn::{CSiftStoreOps, CSiftStoreSchema};
use sift_pg_base::abi::shared_types::CSiftColSchema;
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
            if u64::from(caught!(
                sift_agg_param_value,
                a.expression.cast(),
                a.plan.cast(),
                (&raw mut ad).cast(),
                (&raw mut an).cast(),
            )?) == 0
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
                ((caught!(get_func_name, (agg_oid) as u32)?).cast::<PgNode>()).cast()
            } else {
                ptr::null_mut()
            };
            Ok(true)
        }
        8 => {
            let rel = a.plan;
            let r = invoke::need(
                invoke::live!(rel.cast::<crate::plan::abi::rewrite::CSiftAggRel>()),
                "missing aggregate relation",
            )?;
            let table = !r.table.is_null();
            let jb = invoke::live!(r.ops.cast::<CSiftStoreOps>()).and_then(|ops| invoke::live!(ops.jsonb));
            let leaf = match jb {
                None => -1,
                Some(j) if a.value != 0 => match j.member_leaf {
                    Some(ml) => invoke::caught!(ml, r.reloid, a.kind as i32, a.input.cast())?,
                    None => -1,
                },
                Some(j) => {
                    let kl = invoke::need(j.key_leaf, "jsonb ops have no key leaf")?;
                    let oid = if table { r.reloid } else { field!(&r.index.cast_mut().cast(), IndexOptInfo, indexoid) };
                    invoke::caught!(kl, oid, table, a.kind as i32, a.input.cast())?
                }
            };
            let (dpar, has_k, dpack) = if leaf >= 0 {
                let leaves = invoke::caught!(sift_agg_rel_leaves, rel.cast())?
                    .cast::<CSiftColSchema<sift_abi::ffi::CSiftColDef>>();
                let d =
                    invoke::need(invoke::live!(leaves).and_then(|s| s.col(leaf as usize)), "missing aggregate leaf")?;
                let key = d.store != 5
                    && invoke::live!(d.path).is_some_and(|p| *p != 0)
                    && d.lane == 0
                    && d.flags & 0x60 == 0;
                (
                    d.parent as u16,
                    key,
                    u64::from(d.kind)
                        | (u64::from(d.store) << 8)
                        | (u64::from(d.col_type) << 16)
                        | (u64::from(d.flags) << 32),
                )
            } else {
                (u16::MAX, false, 0)
            };
            let b = u64::from(table)
                | (u64::from(jb.is_some()) << 1)
                | (u64::from(jb.is_some_and(|j| j.exact_values)) << 2)
                | (u64::from(jb.is_some_and(|j| j.path_casts)) << 3)
                | (u64::from(jb.is_some_and(|j| j.key_exists)) << 4)
                | (u64::from(jb.is_some_and(|j| j.key_presence)) << 5)
                | (u64::from(r.numeric_paths) << 6)
                | (u64::from(r.int_casts) << 7)
                | (u64::from(has_k) << 8);
            *a = crate::plan::host::operations::ApStarPlan::default().with_u(&[
                (leaf as u32 as u64) | (u64::from(dpar) << 32),
                b,
                dpack,
            ]);
            Ok(true)
        }
        9 => {
            let q = a.plan;
            let kind = int_val(planner_list(&q.cast()), 0);
            let att = int_val(planner_list(&q.cast()), 1);
            let ops = pg::store_ops(a.value, a.flags != 0)?;
            let jb = invoke::live!(ops.cast::<CSiftStoreOps>()).and_then(|ops| invoke::live!(ops.jsonb));
            let key = if kind == 3 { ptr::null_mut() } else { child!(&list_node(q.cast(), 2), String, sval).as_ptr() };
            let leaf: i64 = if !key.is_null() {
                let dup = copy_string(key.cast())?;
                let snode = pg::make_string(dup, 0)?;
                let l1 = pg::list1(snode)?;
                let ops = jb;
                let leaf = invoke::need(ops.and_then(|j| j.key_leaf), "missing jsonb key leaf")?;
                i64::from(invoke::caught!(leaf, a.value as u32, a.flags != 0, att as i32, l1.cast())?)
            } else {
                int_val(planner_list(&q.cast()), 2)
            };
            let nk = crate::plan::host::invoke::need_mut!(a.expression.cast::<c_int>(), "missing nk")?;
            let idx = *nk as u64;
            *nk += 1;
            let sk = a.input.wrapping_byte_add((idx * struct_size(SZ_SCANKEYDATA)) as usize);
            invoke::raw!(
                sift_pg_base::guard::opt_slice_mut(sk.cast::<u8>(), struct_size(SZ_SCANKEYDATA) as usize).fill(0)
            );
            let (strat, arg) = if key.is_null() {
                let st = int_val(planner_list(&q.cast()), 3) as u64;
                let nn = u64::from(int_val(planner_list(&q.cast()), 4) as u32);
                (33u64, ((leaf as u64) << 36) | ((st & 0xF) << 32) | nn)
            } else if kind == 1 {
                let text = cstr_to_text(crate::plan::host::invoke::cstr_opt!(key))?;
                (30u64, text.as_ptr() as usize as u64)
            } else {
                let mask = int_val(planner_list(&q.cast()), 3) as u32 as u64;
                (32u64, ((leaf as u64) << 16) | mask)
            };
            let key = crate::plan::host::invoke::need_mut!(sk.cast::<pg_type::ScanKeyData>(), "missing ScanKeyData")?;
            key.sk_attno = att as _;
            key.sk_strategy = strat as _;
            key.sk_argument = arg as _;
            Ok(true)
        }
        10 if a.kind == 6 || a.kind == 7 => {
            let entry = invoke::raw!(&mut (*a.plan.cast::<CAggPlan>()).dim_pexpr[a.value as usize][a.flags as usize]);
            if a.kind == 6 {
                a.plan = (*entry).cast();
            } else {
                *entry = a.input.cast();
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
                let opc = (caught!(GetDefaultOpClass, (23) as u32, (403) as u32)?) as u64;
                let fam = pg::opclass_family(opc as u32)?;
                let oa = pg::operator_strategy(a.value, fam)?;
                a.action = oa;
                return Ok(true);
            }
            if cr.is_null() && a.attribute == 0 {
                let schema = invoke::need(invoke::live!(a.plan.cast::<CSiftStoreSchema>()), "missing store schema")?;
                let natts = i64::from(schema.natts);
                let att = a.flags as i64;
                let af = schema.att_first.cast_mut().cast();
                let in_st = att > 0 && att <= natts && (arr_rw(af, 4, att as u64, false, 1) as i64) >= 0;
                let ex = in_st && invoke::raw!(store_table_col_exact(a.plan.cast(), att as i16))?;
                a.action = u64::from(in_st) | (u64::from(ex) << 1);
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}
fn int_val(q: PgListRef<'_, sift_pg_sys::Node>, i: i64) -> i64 {
    inspect::integer_value(planner_node(&(list_node(q.as_ptr().cast(), i)).cast())) as i64
}
