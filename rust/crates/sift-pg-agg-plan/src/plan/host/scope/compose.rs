#![cfg(feature = "host-pg")]
use crate::hooks::sift_api_check_desc;
use crate::ile::safety::agg_rinfos_may_raise;
use crate::ile::safety_pred::lut_subplan_ok;
use crate::pg::externs::hash_destroy;
use crate::plan::cte::cols_api;
use crate::plan::expr::lower::sift_agg_vexpr_quals;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::{SiftApArgs, arr_rw, fd_addr, fd_get, fd_set};
use crate::plan::host::fields::*;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, operations, pg};
use crate::plan::qual::exports::sift_agg_rel_leaves;
use crate::plan::s1::exports::sift_agg_strip_zero_interval;
use crate::plan::scope::col_keys::sift_keymap_type;
use crate::plan::scope::dim_compose::dimension_groups::sift_agg_scope_expr_hashable_det;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::InitMaterializedSRF;
use sift_pg_agg_abi::externs::{FunctionCall1Coll, FunctionCall2Coll};
unsafe extern "C" {}
use sift_pg_base::pg::externs::{hash_seq_init, hash_seq_search};
pub fn scope_catalog(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let v0 = a.u[1];
    let v1 = a.u[2];
    let [p0, p1] = [a.p[0], a.p[1]];
    let in_u = |i: usize| -> *mut c_void {
        if a.p[2].is_null() {
            ptr::null_mut::<c_void>()
        } else {
            unsafe { *a.p[2].cast::<*mut c_void>().add(i) }
        }
    };
    if sub == 3 && (a.i[0] == 7 || a.i[0] == 8) {
        a.u[0] = if a.i[0] == 7 {
            invoke::u64_ptr_u32_u64(
                FunctionCall1Coll as *mut c_void,
                in_u(0),
                (in_u(1)) as usize as u64,
                (in_u(2)) as usize as u64,
            )?
        } else {
            invoke::u64_ptr_u32_u64_u64(
                FunctionCall2Coll as *mut c_void,
                in_u(0),
                (in_u(1)) as usize as u64,
                (in_u(2)) as usize as u64,
                (in_u(3)) as usize as u64,
            )?
        };
        return Ok(true);
    }
    if sub == 4 {
        let in_u = |i: usize| -> u64 { unsafe { *a.p[2].cast::<u64>().add(i) } };
        let ops = fd_ptr(a.p[0], FD_SCOPEPLAN_OPS);
        let jb = fd_ptr(ops, FD_SIFTSTOREOPS_JSONB);
        if jb.is_null() || fd_get(jb, FD_SIFTJSONBOPS_EXACT_VALUES) == 0 {
            a.u[0] = 0;
            return Ok(true);
        }
        let mut ex = a.p[1];
        if in_u(0) == 2 {
            ex = pg::ast_copy(ex)?;
            fd_set(ex, FD_COERCEVIAIO_RESULTTYPE, in_u(1));
        } else if in_u(0) == 3 {
            ex = pg::ast_copy(ex)?;
            fd_set(ex, FD_FUNCEXPR_FUNCRESULTTYPE, in_u(1));
            fd_set(ex, FD_FUNCEXPR_FUNCID, in_u(2));
        }
        let mut ra = *a;
        ra.p[1] = ex;
        operations::pg_scope_catalog(&mut ra)?;
        *a = ra;
        return Ok(true);
    }
    if sub == 6 && a.i[0] == 6 && matches!(v1, 32 | 33 | 37 | 40 | 41 | 45 | 46 | 50) {
        a.u[0] = match v1 {
            32 => u64::from(sift_keymap_type(v0 as u32)),
            33 => invoke::bool_ptr(sift_agg_scope_expr_hashable_det as *mut c_void, p0)?,
            37 => u64::from(crate::ile::safety::rel_security_ok_impl(
                p0.cast(),
                p1.cast(),
            )?),
            40 => u64::from(crate::ile::safety_pred::planned_dim_may_raise_impl(
                p0.cast(),
                p1,
            )?),
            41 => u64::from(crate::ile::safety_pred::planned_query_may_raise_impl(
                p0.cast(),
            )?),
            45 => invoke::bool_ptr(agg_rinfos_may_raise as *mut c_void, p0)?,
            46 => invoke::bool_ptr_ptr(lut_subplan_ok as *mut c_void, p0, p1)?,
            _ => {
                (invoke::ptr_ptr(sift_agg_strip_zero_interval as *mut c_void, p0)?) as usize as u64
            }
        };
        return Ok(true);
    }
    Ok(false)
}
use crate::plan::host::client::fd_addr as fd_addr_p;
pub fn star_plan(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if a.u[0] == 3 && a.i[0] == 3 {
        let cx = if a.p[0].is_null() {
            let g0 = snapshot::planner_settings();
            g0.current_context
        } else {
            a.p[0]
        };
        let ok = a.p[1].is_null()
            || invoke::bool_ptr_ptr_u32_ptr_ptr_ptr(
                sift_agg_vexpr_quals as *mut c_void,
                cx,
                a.p[1],
                a.u[1],
                a.p[3],
                a.p[2],
                fd_addr(a.p[4], FD_SIFTAGGSPLITQUALS_MACHINE),
            )? != 0;
        fd_set(
            a.p[4],
            FD_SIFTAGGSPLITQUALS_HAS_MACHINE,
            u64::from(!a.p[1].is_null()),
        );
        a.u[0] = u64::from(ok);
        return Ok(true);
    }
    if a.u[0] == 4 && a.i[0] >= 0 && !a.p[0].is_null() {
        let opf = arr_rw(
            field_pointer(a.p[0], FD_RELATIONDATA_RD_OPFAMILY),
            4,
            a.i[0] as u64,
            false,
            0,
        );
        let s = pg::operator_strategy(a.u[1], opf)?;
        let relation_attr = inspect::relation_attr(a.p[0], a.i[0] + 1);
        let bt = pg::type_base(relation_attr.ty as u32)?;
        a.u[0] = (s & 0xFFFF) | ((bt & 0xFFFF_FFFF) << 32);
        return Ok(true);
    }
    Ok(false)
}
pub fn plan_hooks(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let (sub, k) = (a.u[0], a.u[1]);
    if sub == 0 && k == 1 {
        let fc = a.p[0];
        let mut ra = SiftApArgs::default();
        ra.u[0] = 0;
        ra.u[1] = 1;
        ra.p[0] = fc;
        operations::pg_plan_hooks(&mut ra)?;
        let (raw, sql) = (ra.p[0], ra.p[1]);
        let stmt = field_pointer(raw, FD_RAWSTMT_STMT);
        let rsi = field_pointer(fc, FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO);
        invoke::void_ptr_u32(InitMaterializedSRF as *mut c_void, fc, 0)?;
        let sr = fd_ptr(rsi, FD_RETURNSETINFO_SETRESULT);
        let sd = fd_ptr(rsi, FD_RETURNSETINFO_SETDESC);
        let na = fd_get(sd, FD_TUPLEDESCDATA_NATTS);
        let tys: &[u32] = match na {
            6 => &[25, 16, 25, 25, 701, 701],
            7 => &[25, 16, 25, 25, 25, 701, 701],
            _ => &[25, 16, 25, 25, 25, 701, 701, 25],
        };
        invoke::void_ptr_ptr_int_int(
            sift_api_check_desc as *mut c_void,
            sd,
            tys.as_ptr().cast_mut().cast(),
            tys.len() as u64,
            tys.len() as u64,
        )?;
        let g0 = snapshot::planner_settings();
        *a = SiftApArgs::default().ptrs((raw, sql, stmt, sr, sd, g0.current_context));
        return Ok(true);
    }
    if sub == 3 && k == 5 {
        let m = field_pointer(a.p[0], FD_CTEWALK_MEMO);
        let ctes = fd_ptr(m, FD_SCANMEMO_CTES);
        let names = fd_ptr(m, FD_SCANMEMO_NAMES);
        if !ctes.is_null() {
            let mut sq = [0u64; 8];
            invoke::void_ptr_ptr(hash_seq_init as *mut c_void, sq.as_mut_ptr().cast(), ctes)?;
            loop {
                let rd = invoke::ptr_ptr(hash_seq_search as *mut c_void, sq.as_mut_ptr().cast())?;
                if rd.is_null() {
                    break;
                }
                let bci = fd_ptr(rd, FD_CTEREAD_BODY_COPY_INDEX);
                let bc = fd_ptr(rd, FD_CTEREAD_BODY_COPIES);
                if !bci.is_null() {
                    pg::free_list(bc)?;
                    invoke::void_ptr(hash_destroy as *mut c_void, bci)?;
                }
            }
            invoke::void_ptr(hash_destroy as *mut c_void, ctes)?;
            invoke::void_ptr(hash_destroy as *mut c_void, names)?;
            fd_set_ptr(m, FD_SCANMEMO_CTES, ptr::null_mut::<c_void>());
            fd_set_ptr(m, FD_SCANMEMO_NAMES, ptr::null_mut::<c_void>());
        }
        return Ok(true);
    }
    if sub == 4 && k == 0 && a.u[2] != 2 {
        let [p, has_var, add_var] = unsafe {
            let q = a.p[0].cast::<*mut c_void>();
            [*q, *q.add(1), *q.add(2)]
        };
        if a.u[2] == 3 {
            a.p[0] = p;
        } else if a.u[2] == 1 {
            if (a.u[3] & 1) != 0 {
                invoke::void_ptr_ptr(add_var, p, a.p[1])?;
            }
            if (a.u[3] & 2) != 0 {
                invoke::void_ptr_ptr(add_var, p, a.p[2])?;
            }
        } else {
            let bc = pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTAGGCOL))?;
            let sc = if !a.p[2].is_null() {
                pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTAGGCOL))?
            } else {
                ptr::null_mut()
            };
            let ok = cols_api::read_of_rs(p, a.p[1], false, bc)?
                && fd_get(bc, FD_SIFTAGGCOL_DERIVE) == 0
                && fd_get(bc, FD_SIFTAGGCOL_TYPID) == 1082
                && (sc.is_null() || cols_api::read_of_rs(p, a.p[2], false, sc)?);
            if ok {
                let h1 = invoke::bool_ptr_ptr(has_var, p, a.p[1])?;
                let h2 = if !a.p[2].is_null() {
                    invoke::bool_ptr_ptr(has_var, p, a.p[2])?
                } else {
                    0
                };
                *a = SiftApArgs::default()
                    .ptrs((fd_addr_p(p, FD_AGGPLAN_SPEC), bc, sc))
                    .with_u(&[1, h1 | (h2 << 1)]);
            } else {
                *a = SiftApArgs::default();
            }
        }
        return Ok(true);
    }
    let _ = sift_agg_rel_leaves as *const c_void;
    Ok(false)
}
