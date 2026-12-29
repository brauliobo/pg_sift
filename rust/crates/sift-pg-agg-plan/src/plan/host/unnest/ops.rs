use crate::abi::consts::ARRAY_SUBLINK;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{fd_get, fd_set, fd_set_batch};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::new_node;
use crate::plan::host::pg;
use crate::plan::unnest::host::requests;
use core::ptr;
use sift_host::SiftError;
fn ast_make_or_set(op: u32, r: &mut requests::EditNode) -> Result<(), SiftError> {
    let k = r.i32s[0];
    if op == 35 {
        match k {
            1 => {
                let sl = pg::make_or_copy(19, ptr::null_mut())?;
                fd_set(sl, FD_SUBLINK_SUBLINKTYPE, u64::from(ARRAY_SUBLINK));
                fd_set_ptr(sl, FD_SUBLINK_SUBSELECT, r.arg1);
                fd_set(sl, FD_SUBLINK_LOCATION, i64::from(r.i32s[1]) as u64);
                let sa = pg::make_or_copy(18, ptr::null_mut())?;
                let oc = pg::operator_info(u64::from(r.u32s[0]))?;
                let opfunc = oc.function;
                let lhs = pg::ast_copy(r.arg0)?;
                let args = pg::list2(lhs, sl)?;
                fd_set(sa, FD_SCALARARRAYOPEXPR_OPNO, u64::from(r.u32s[0]));
                fd_set(sa, FD_SCALARARRAYOPEXPR_OPFUNCID, opfunc);
                fd_set(sa, FD_SCALARARRAYOPEXPR_USEOR, 1);
                fd_set(sa, FD_SCALARARRAYOPEXPR_INPUTCOLLID, u64::from(r.u32s[1]));
                fd_set_ptr(sa, FD_SCALARARRAYOPEXPR_ARGS, args);
                fd_set(
                    sa,
                    FD_SCALARARRAYOPEXPR_LOCATION,
                    i64::from(r.i32s[1]) as u64,
                );
                r.arg0 = sa;
            }
            2 => {
                let nt = new_node(
                    9,
                    [
                        (FD_NULLTEST_ARG, (r.arg0) as usize as u64),
                        (FD_NULLTEST_NULLTESTTYPE, i64::from(r.i32s[1]) as u64),
                        (FD_NULLTEST_LOCATION, (-1i64) as u64),
                    ],
                )?;
                r.arg0 = nt;
            }
            3 => {
                let w = new_node(
                    12,
                    [
                        (FD_CASEWHEN_EXPR, (r.arg0) as usize as u64),
                        (FD_CASEWHEN_RESULT, (r.arg1) as usize as u64),
                    ],
                )?;
                let c = pg::make_or_copy(11, ptr::null_mut())?;
                let wl = pg::list1(w)?;
                fd_set(c, FD_CASEEXPR_CASETYPE, u64::from(r.u32s[0]));
                fd_set_ptr(c, FD_CASEEXPR_ARGS, wl);
                fd_set_ptr(c, FD_CASEEXPR_DEFRESULT, r.arg2);
                r.arg0 = c;
            }
            4 => {
                let rtr = pg::make_or_copy(3, ptr::null_mut())?;
                fd_set(rtr, FD_RANGETBLREF_RTINDEX, u64::from(r.u32s[0]));
                r.arg0 = rtr;
            }
            5 => {
                let rte = pg::make_or_copy(2, ptr::null_mut())?;
                fd_set_batch(
                    rte,
                    [
                        (FD_RANGETBLENTRY_RTEKIND, 1), // RTE_SUBQUERY
                        (FD_RANGETBLENTRY_ALIAS, (r.arg0) as usize as u64),
                        (FD_RANGETBLENTRY_EREF, (r.arg1) as usize as u64),
                        (FD_RANGETBLENTRY_LATERAL, 1),
                    ],
                );
                fd_set(rte, FD_RANGETBLENTRY_INFROMCL, 1);
                fd_set_ptr(rte, FD_RANGETBLENTRY_SUBQUERY, r.arg2);
                r.arg0 = rte;
            }
            _ => {}
        }
        return Ok(());
    }
    match k {
        1 => {
            if (r.u32s[1] & 1) != 0 {
                fd_set(r.arg0, FD_VAR_VARNO, r.i32s[1] as u32 as u64);
            }
            if (r.u32s[1] & 2) != 0 {
                fd_set(r.arg0, FD_VAR_VARNOSYN, r.i32s[2] as u32 as u64);
            }
            if r.i32s[3] != 0 {
                let cur = fd_get(r.arg0, FD_VAR_VARLEVELSUP) as u32;
                fd_set(
                    r.arg0,
                    FD_VAR_VARLEVELSUP,
                    u64::from(cur.wrapping_add(r.i32s[3] as u32)),
                );
            }
            if r.i32s[4] == 1 {
                fd_set_ptr(
                    r.arg0,
                    FD_VAR_VARNULLINGRELS,
                    ptr::null_mut::<sift_abi::PgNode>(),
                );
            } else if r.i32s[4] == 2 {
                let cur = field_pointer(r.arg0, FD_VAR_VARNULLINGRELS);
                let nw = pg::bms_del_member(cur, i64::from(r.u32s[0] as i32))?;
                fd_set_ptr(r.arg0, FD_VAR_VARNULLINGRELS, nw);
            }
        }
        2 => {
            if r.u32s[0] > 0 {
                let cur = field_pointer(r.arg0, FD_PLACEHOLDERVAR_PHNULLINGRELS);
                let nw = pg::bms_del_member(cur, i64::from(r.u32s[0] as i32))?;
                fd_set_ptr(r.arg0, FD_PLACEHOLDERVAR_PHNULLINGRELS, nw);
            }
            if !r.arg1.is_null() {
                fd_set_ptr(r.arg0, FD_PLACEHOLDERVAR_PHEXPR, r.arg1);
            }
        }
        3 => {
            if r.u32s[0] != 0 {
                fd_set(r.arg0, FD_OPEXPR_OPNO, u64::from(r.u32s[0]));
            }
            if r.u32s[1] != 0 {
                fd_set(r.arg0, FD_OPEXPR_OPFUNCID, u64::from(r.u32s[1]));
            }
            if !r.arg1.is_null() {
                fd_set_ptr(r.arg0, FD_OPEXPR_ARGS, r.arg1);
            }
        }
        4 => {
            let args = field_pointer(r.arg0, FD_SCALARARRAYOPEXPR_ARGS);
            crate::plan::host::client::list_replace(args.cast(), 0, r.arg1);
        }
        5 => fd_set_ptr(r.arg0, FD_BOOLEXPR_ARGS, r.arg1),
        6 => fd_set_ptr(r.arg0, FD_NULLTEST_ARG, r.arg1),
        7 => {
            fd_set_ptr(r.arg0, FD_AGGREF_AGGFILTER, r.arg1);
            if !r.arg2.is_null() {
                let args = field_pointer(r.arg0, FD_AGGREF_ARGS);
                let tle = list_node(args.cast(), 0).cast();
                fd_set_ptr(tle, FD_TARGETENTRY_EXPR, r.arg2);
            }
        }
        8 => {
            for (flag, field, value) in [
                (1, FD_QUERY_JOINTREE, (r.arg1) as usize as u64),
                (2, FD_QUERY_HASSUBLINKS, u64::from(r.i32s[2] != 0)),
                (4, FD_QUERY_TARGETLIST, (r.arg2) as usize as u64),
                (8, FD_QUERY_LIMITCOUNT, (r.arg3) as usize as u64),
            ] {
                if r.i32s[1] & flag != 0 {
                    fd_set(r.arg0, field, value);
                }
            }
            if (r.i32s[1] & 16) != 0 {
                let jt = field_pointer(r.arg0, FD_QUERY_JOINTREE);
                fd_set_ptr(jt, FD_FROMEXPR_QUALS, r.arg4);
            }
        }
        9 => {
            if (r.i32s[1] & 1) != 0 {
                fd_set(r.arg0, FD_RANGETBLENTRY_INFROMCL, u64::from(r.i32s[2] != 0));
            }
            if (r.i32s[1] & 2) != 0 {
                fd_set(
                    r.arg0,
                    FD_RANGETBLENTRY_PERMINFOINDEX,
                    r.i32s[3] as u32 as u64,
                );
            }
            if (r.i32s[1] & 4) != 0 {
                fd_set(r.arg0, FD_RANGETBLENTRY_JOINTYPE, r.i32s[4] as u32 as u64);
            }
        }
        10 => fd_set_ptr(r.arg0, FD_JOINEXPR_QUALS, r.arg1),
        11 => {
            let args = field_pointer(r.arg0, FD_OPEXPR_ARGS);
            crate::plan::host::client::list_replace(args.cast(), 0, r.arg1);
        }
        _ => {}
    }
    Ok(())
}
impl requests::Mutate {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.arg0 = match r.i32s[0] {
            0 => pg::mutate_expr(r.arg0, r.arg1, r.arg2)?,
            1 => pg::mutate_query(r.arg0, r.arg1, r.arg2, r.i32s[1])?,
            _ => pg::short_mutate(r.arg0, r.arg1, r.arg2, r.arg3.cast(), r.arg4)?,
        };
        Ok(r)
    }
}
impl requests::Walk {
    pub(crate) fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        r.u64s[0] = if r.i32s[0] == 0 {
            pg::walk_expr(r.arg0, r.arg1, r.arg2)?
        } else {
            pg::walk_query(r.arg0, r.arg1, r.arg2, r.i32s[1])?
        };
        Ok(r)
    }
}
impl requests::EditNode {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        ast_make_or_set(op, &mut r)?;
        Ok(r)
    }
}
impl requests::CatalogCheck {
    pub(crate) fn execute(self, op: u32) -> Result<Self, SiftError> {
        let mut r = self;
        let mut a = crate::plan::host::operations::ApUnnestPlan::default();
        a.action = 12;
        a.expression = match op {
            34 => 58,
            35 => 59,
            _ => 60,
        };
        host_op!(
            a,
            unnest_plan,
            u[2] = [u64::from(r.u32s[0])],
            p = [r.arg0, r.arg1]
        )?;
        r.u64s[0] = a.action;
        Ok(r)
    }
}
