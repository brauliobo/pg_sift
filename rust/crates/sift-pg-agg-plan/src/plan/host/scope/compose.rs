#![cfg(feature = "host-pg")]
use crate::hooks::sift_api_check_desc;
use crate::ile::safety_pred::lut_subplan_ok;
use crate::pg::externs::hash_destroy;
use crate::plan::cte::cols_api;
use crate::plan::expr::lower::sift_agg_vexpr_quals;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, operations, pg};
use crate::plan::qual::exports::sift_agg_rel_leaves;
use crate::plan::s1::exports::sift_agg_strip_zero_interval;
use crate::plan::scope::col_keys::sift_keymap_type;
use crate::plan::scope::dim_compose::dimension_groups::sift_agg_scope_expr_hashable_det;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::InitMaterializedSRF;
use sift_pg_agg_abi::externs::{FunctionCall1Coll, FunctionCall2Coll};
use sift_pg_base::pg::pg_try_call;
unsafe extern "C" {}
use sift_pg_base::pg::externs::{hash_seq_init, hash_seq_search};
pub fn scope_catalog(
    a: &mut crate::plan::host::operations::ApScopeCatalog,
) -> Result<bool, SiftError> {
    let sub = a.action;
    let v0 = a.lookup;
    let v1 = a.flags;
    let [p0, p1] = [a.object, a.descriptor.cast()];
    let in_u = |i: usize| -> *mut sift_abi::PgNode {
        if a.context.is_null() {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        } else {
            unsafe { *a.context.cast::<*mut sift_abi::PgNode>().add(i) }
        }
    };
    if sub == 3 && (a.kind == 7 || a.kind == 8) {
        a.action = if a.kind == 7 {
            unsafe {
                pg_try_call(|| {
                    (FunctionCall1Coll(
                        (in_u(0)).cast(),
                        ((in_u(1)) as usize as u64) as u32,
                        (in_u(2)) as usize as u64,
                    )) as u64
                })
            }?
        } else {
            unsafe {
                pg_try_call(|| {
                    (FunctionCall2Coll(
                        (in_u(0)).cast(),
                        ((in_u(1)) as usize as u64) as u32,
                        (in_u(2)) as usize as u64,
                        (in_u(3)) as usize as u64,
                    )) as u64
                })
            }?
        };
        return Ok(true);
    }
    if sub == 4 {
        let in_u = |i: usize| -> u64 {
            unsafe { core::ptr::read_unaligned(a.context.cast::<u64>().add(i)) }
        };
        let ops = fd_ptr(a.object.cast_const().cast(), FD_SCOPEPLAN_OPS);
        let jb = fd_ptr(ops, FD_SIFTSTOREOPS_JSONB);
        if jb.is_null() || fd_get(jb, FD_SIFTJSONBOPS_EXACT_VALUES) == 0 {
            a.action = 0;
            return Ok(true);
        }
        let mut ex = a.descriptor;
        if in_u(0) == 2 {
            ex = pg::ast_copy(ex.cast())?.cast();
            fd_set(ex.cast(), FD_COERCEVIAIO_RESULTTYPE, in_u(1));
        } else if in_u(0) == 3 {
            ex = pg::ast_copy(ex.cast())?.cast();
            fd_set(ex.cast(), FD_FUNCEXPR_FUNCRESULTTYPE, in_u(1));
            fd_set(ex.cast(), FD_FUNCEXPR_FUNCID, in_u(2));
        }
        let mut ra = *a;
        ra.descriptor = ex;
        operations::pg_scope_catalog(&mut ra)?;
        *a = ra;
        return Ok(true);
    }
    if sub == 6 && a.kind == 6 && matches!(v1, 32 | 33 | 37 | 40 | 41 | 45 | 46 | 50) {
        a.action = match v1 {
            32 => u64::from(sift_keymap_type(v0 as u32)),
            33 => crate::plan::host::invoke::bool_ptr(
                sift_agg_scope_expr_hashable_det as *mut sift_abi::PgNode,
                p0.cast(),
            )?,
            37 => u64::from(crate::ile::safety::rel_security_ok_impl(
                p0.cast(),
                p1.cast(),
            )?),
            40 => u64::from(crate::ile::safety_pred::planned_dim_may_raise_impl(
                p0.cast(),
                p1.cast(),
            )?),
            41 => u64::from(crate::ile::safety_pred::planned_query_may_raise_impl(
                p0.cast(),
            )?),
            45 => u64::from(crate::ile::safety::rinfos_may_raise_impl(p0.cast())?),
            46 => unsafe { pg_try_call(|| u64::from(lut_subplan_ok(p0.cast(), p1.cast()))) }?,
            _ => {
                (unsafe {
                    pg_try_call(|| {
                        (sift_agg_strip_zero_interval(p0.cast())).cast::<sift_abi::PgNode>()
                    })
                }?) as usize as u64
            }
        };
        return Ok(true);
    }
    Ok(false)
}
use crate::plan::host::client::fd_addr as fd_addr_p;
pub fn star_plan(a: &mut crate::plan::host::operations::ApStarPlan) -> Result<bool, SiftError> {
    if a.action == 3 && a.kind == 3 {
        let cx = if a.plan.is_null() {
            let g0 = snapshot::planner_settings();
            g0.current_context
        } else {
            a.plan.cast()
        };
        let ok = a.input.is_null()
            || unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_vexpr_quals(
                        cx.cast(),
                        a.input.cast(),
                        (a.value) as u32,
                        a.target.cast(),
                        a.expression.cast(),
                        (fd_addr(a.relation.cast(), FD_SIFTAGGSPLITQUALS_MACHINE)).cast(),
                    ))
                })
            }? != 0;
        fd_set(
            a.relation.cast(),
            FD_SIFTAGGSPLITQUALS_HAS_MACHINE,
            u64::from(!a.input.is_null()),
        );
        a.action = u64::from(ok);
        return Ok(true);
    }
    if a.action == 4 && a.kind >= 0 && !a.plan.is_null() {
        let opf = arr_rw(
            field_pointer(a.plan.cast_const().cast(), FD_RELATIONDATA_RD_OPFAMILY),
            4,
            a.kind as u64,
            false,
            0,
        );
        let s = pg::operator_strategy(a.value, opf)?;
        let relation_attr = inspect::relation_attr(a.plan.cast_const().cast(), a.kind + 1);
        let bt = pg::type_base(relation_attr.ty as u32)?;
        a.action = (s & 0xFFFF) | ((bt & 0xFFFF_FFFF) << 32);
        return Ok(true);
    }
    Ok(false)
}
pub fn plan_hooks(a: &mut crate::plan::host::operations::ApPlanHooks) -> Result<bool, SiftError> {
    let (sub, k) = (a.action, a.hook);
    if sub == 0 && k == 1 {
        let fc = a.query;
        let mut ra = crate::plan::host::operations::ApPlanHooks {
            action: 0,
            hook: 1,
            query: fc,
            ..Default::default()
        };
        operations::pg_plan_hooks(&mut ra)?;
        let (raw, sql) = (ra.query, ra.sql);
        let stmt = field_pointer(raw, FD_RAWSTMT_STMT);
        let rsi = field_pointer(fc, FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO);
        unsafe {
            pg_try_call(|| {
                InitMaterializedSRF(fc.cast(), (0) as u32);
            })
        }?;
        let sr = fd_ptr(rsi.cast_const().cast(), FD_RETURNSETINFO_SETRESULT);
        let sd = fd_ptr(rsi.cast_const().cast(), FD_RETURNSETINFO_SETDESC);
        let na = fd_get(sd, FD_TUPLEDESCDATA_NATTS);
        let tys: &[u32] = match na {
            6 => &[25, 16, 25, 25, 701, 701],
            7 => &[25, 16, 25, 25, 25, 701, 701],
            _ => &[25, 16, 25, 25, 25, 701, 701, 25],
        };
        unsafe {
            pg_try_call(|| {
                sift_api_check_desc(
                    sd.cast(),
                    tys.as_ptr().cast_mut().cast(),
                    (tys.len() as u64) as i32,
                    (tys.len() as u64) as i32,
                );
            })
        }?;
        let g0 = snapshot::planner_settings();
        *a = crate::plan::host::operations::ApPlanHooks::default().ptrs((
            raw,
            sql,
            stmt,
            sr,
            sd,
            g0.current_context,
        ));
        return Ok(true);
    }
    if sub == 3 && k == 5 {
        let m = field_pointer(a.query, FD_CTEWALK_MEMO);
        let ctes = fd_ptr(m.cast_const().cast(), FD_SCANMEMO_CTES);
        let names = fd_ptr(m.cast_const().cast(), FD_SCANMEMO_NAMES);
        if !ctes.is_null() {
            let mut sq = [0u64; 8];
            unsafe {
                pg_try_call(|| {
                    hash_seq_init(sq.as_mut_ptr().cast(), ctes.cast());
                })
            }?;
            loop {
                let rd = unsafe {
                    pg_try_call(|| {
                        (hash_seq_search(sq.as_mut_ptr().cast())).cast::<sift_abi::PgNode>()
                    })
                }?;
                if rd.is_null() {
                    break;
                }
                let bci = fd_ptr(rd, FD_CTEREAD_BODY_COPY_INDEX);
                let bc = fd_ptr(rd, FD_CTEREAD_BODY_COPIES);
                if !bci.is_null() {
                    pg::free_list(bc)?;
                    unsafe {
                        pg_try_call(|| {
                            hash_destroy(bci.cast());
                        })
                    }?;
                }
            }
            unsafe {
                pg_try_call(|| {
                    hash_destroy(ctes.cast());
                })
            }?;
            unsafe {
                pg_try_call(|| {
                    hash_destroy(names.cast());
                })
            }?;
            fd_set_ptr(
                m.cast(),
                FD_SCANMEMO_CTES,
                ptr::null_mut::<sift_abi::PgNode>(),
            );
            fd_set_ptr(
                m.cast(),
                FD_SCANMEMO_NAMES,
                ptr::null_mut::<sift_abi::PgNode>(),
            );
        }
        return Ok(true);
    }
    if sub == 4 && k == 0 && a.flags != 2 {
        let [p, has_var, add_var] = unsafe {
            let q = a.query.cast::<*mut sift_abi::PgNode>();
            [*q, *q.add(1), *q.add(2)]
        };
        if a.flags == 3 {
            a.query = p.cast();
        } else if a.flags == 1 {
            if (a.count & 1) != 0 {
                invoke::void_ptr_ptr(add_var, p, a.sql.cast())?;
            }
            if (a.count & 2) != 0 {
                invoke::void_ptr_ptr(add_var, p, a.statement.cast())?;
            }
        } else {
            let bc = pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTAGGCOL))?;
            let sc = if !a.statement.is_null() {
                pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTAGGCOL))?
            } else {
                ptr::null_mut()
            };
            let ok = cols_api::read_of_rs(p, a.sql.cast(), false, bc)?
                && fd_get(bc, FD_SIFTAGGCOL_DERIVE) == 0
                && fd_get(bc, FD_SIFTAGGCOL_TYPID) == 1082
                && (sc.is_null() || cols_api::read_of_rs(p, a.statement.cast(), false, sc)?);
            if ok {
                let h1 = invoke::bool_ptr_ptr(has_var, p, a.sql.cast())?;
                let h2 = if !a.statement.is_null() {
                    invoke::bool_ptr_ptr(has_var, p, a.statement.cast())?
                } else {
                    0
                };
                *a = crate::plan::host::operations::ApPlanHooks::default()
                    .ptrs((fd_addr_p(p, FD_AGGPLAN_SPEC), bc, sc))
                    .with_u(&[1, h1 | (h2 << 1)]);
            } else {
                *a = crate::plan::host::operations::ApPlanHooks::default();
            }
        }
        return Ok(true);
    }
    let _ = sift_agg_rel_leaves as *const sift_abi::PgNode;
    Ok(false)
}
