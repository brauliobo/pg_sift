use super::conv::ConvCtx;
use super::{VxInspect, cstr_opt, vx_date_coerced, vx_text_const, vx_unwrap_const, vx_zone_resolve};
use crate::hooks::sift_vexpr_value_type;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_agg_vexpr::vexpr_plan::{
    BinaryPlan, FuncPlan, SVEC_BOOL, SVEC_DATUM, SVX_ABS, SVX_CAST, SVX_CMP, SVX_NEG, VEXPR_FLAG_EXPLICIT_TZ,
    plan_any_set, plan_binary, plan_calendar, plan_func, plan_unary_neg,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_vexpr::CSiftVexprNode;
use sift_pg_agg_exec::vexpr::types::{SVX_IN, VexprNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
impl ConvCtx<'_> {
    pub fn op_node(
        &mut self,
        _e: PgRef<'_, PgNode>,
        info: &VxInspect,
        distinct: bool,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        // SAFETY: `info.name` is null or NUL-terminated; nodes returned by `conv`/`node_args*` live in `self.cxt`.
        unsafe {
            let Some(name) = cstr_opt(info.name) else {
                return Ok(ptr::null_mut());
            };
            let args = PgListRef::<PgNode>::from_raw(info.args.cast());
            if name == "?" {
                return self.jsonb_exists_node(args, info.detail);
            }
            if info.detail == 2 {
                let ext_n = self.ext_op_node(args, info.detail, info.coll, name)?;
                if !ext_n.is_null() {
                    return Ok(ext_n);
                }
                let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
                    return Ok(ptr::null_mut());
                };
                let plan = plan_binary(name, info.typid, info.base, info.result, info.coll, distinct);
                if plan == BinaryPlan::Reject {
                    return Ok(ptr::null_mut());
                }
                let mut a = self.conv(Some(l))?;
                let mut b = self.conv(Some(r))?;
                if a.is_null() || b.is_null() {
                    return Ok(ptr::null_mut());
                }
                let is_num = match plan {
                    BinaryPlan::Cmp { is_num, .. } | BinaryPlan::Arith { is_num, .. } => is_num,
                    BinaryPlan::Reject => false,
                };
                if is_num && ((*a).r#type == SVEC_DATUM || (*b).r#type == SVEC_DATUM) {
                    if let Some((val, isnull)) = vx_unwrap_const(l)? {
                        a = self.numeric_datum(val, isnull)?;
                    }
                    if let Some((val, isnull)) = vx_unwrap_const(r)? {
                        b = self.numeric_datum(val, isnull)?;
                    }
                }
                match plan {
                    BinaryPlan::Cmp { cmp, collid, .. } => {
                        if Self::is_bool(a.as_ref()) != Self::is_bool(b.as_ref()) {
                            return Ok(ptr::null_mut());
                        }
                        let n = self.node_args2(SVX_CMP, SVEC_BOOL, a, b)?;
                        if let Some(nr) = n.as_mut() {
                            nr.aux = cmp;
                            nr.flag = distinct;
                            nr.collid = collid;
                        }
                        return Ok(n);
                    }
                    BinaryPlan::Arith { kind, flags, .. } => {
                        let aty = (*a).r#type;
                        let n = self.node_args2(kind, aty, a, b)?;
                        if let Some(nr) = n.as_mut() {
                            nr.flags |= flags;
                        }
                        return Ok(n);
                    }
                    BinaryPlan::Reject => return Ok(ptr::null_mut()),
                }
            }
            if info.detail != 1 {
                return Ok(ptr::null_mut());
            }
            let Some(flags) = plan_unary_neg(name, info.typid, info.result) else {
                return Ok(ptr::null_mut());
            };
            let a = self.conv(args.get(0))?;
            if a.is_null() {
                return Ok(ptr::null_mut());
            }
            let aty = (*a).r#type;
            let n = self.node_args(SVX_NEG, aty, &[a])?;
            if let Some(nr) = n.as_mut() {
                nr.flags |= flags;
            }
            Ok(n)
        }
    }
    fn calendar_node(
        &mut self,
        args: PgListRef<'_, PgNode>,
        nargs: c_int,
        trunc: bool,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if nargs != 2 && !(trunc && nargs == 3) {
            return Ok(ptr::null_mut());
        }
        let Some(a0) = args.get(0) else {
            return Ok(ptr::null_mut());
        };
        let Some(wk) = vx_text_const(a0)? else {
            return Ok(ptr::null_mut());
        };
        let mut exp_zone = ptr::null_mut();
        let mut utc = false;
        let has_tz = trunc && nargs == 3;
        if has_tz {
            let Some(a2) = args.get(2) else {
                return Ok(ptr::null_mut());
            };
            let Some(tk) = vx_text_const(a2)? else {
                return Ok(ptr::null_mut());
            };
            let (found, is_utc, zone) = vx_zone_resolve(self.keep, Some(tk), true)?;
            if !found {
                return Ok(ptr::null_mut());
            }
            utc = is_utc;
            exp_zone = zone;
        }
        let Some(arg1) = args.get(1) else {
            return Ok(ptr::null_mut());
        };
        let (dc_typid, dc_arg) = vx_date_coerced(arg1, trunc && !has_tz)?;
        let word = wk.to_str().unwrap_or("");
        let Some(plan) = plan_calendar(word, trunc, dc_typid, !exp_zone.is_null(), utc) else {
            return Ok(ptr::null_mut());
        };
        let src = dc_arg.unwrap_or(arg1);
        let a = self.conv(Some(src))?;
        if a.is_null() {
            return Ok(ptr::null_mut());
        }
        let n = self.node_args(plan.kind, plan.out_vtype, &[a])?;
        // SAFETY: `n` was freshly allocated by `node_args`.
        let Some(nr) = (unsafe { n.as_mut() }) else {
            return Ok(ptr::null_mut());
        };
        nr.aux = plan.which;
        if !exp_zone.is_null() {
            nr.zone = exp_zone.cast();
            nr.flags |= VEXPR_FLAG_EXPLICIT_TZ;
        } else if plan.use_session_zone {
            if self.zone.is_null() {
                let (_, _, zone) = vx_zone_resolve(self.keep, None, false)?;
                self.zone = zone.cast();
            }
            nr.zone = self.zone.cast();
        }
        Ok(n)
    }
    pub fn any_node(&mut self, e: PgRef<'_, PgNode>, info: &VxInspect) -> Result<*mut CSiftVexprNode, SiftError> {
        // SAFETY: `info.name` is null or NUL-terminated; nodes returned by `conv`/`node_args` live in `self.cxt`.
        unsafe {
            let Some(op_name) = cstr_opt(info.name) else {
                return Ok(ptr::null_mut());
            };
            if !info.catalog {
                return Ok(ptr::null_mut());
            }
            let x = self.conv(PgRef::from_raw(info.args))?;
            let Some((xt, xs)) = VexprNode::from_raw(x).and_then(sift_vexpr_value_type) else {
                return Ok(ptr::null_mut());
            };
            let Some(plan) = plan_any_set(op_name, info.typid, info.base, xt) else {
                return Ok(ptr::null_mut());
            };
            let set_ptr = self.build_in_set(e, plan.set_kind, xs, plan.is_num, plan.is_f64)?;
            if set_ptr.is_null() {
                return Ok(ptr::null_mut());
            }
            let out = self.node_args(SVX_IN, SVEC_BOOL, &[x])?;
            if let Some(nr) = out.as_mut() {
                nr.set = set_ptr.cast_const().cast();
                nr.flag = !info.flag;
            }
            Ok(out)
        }
    }
    pub fn func_node(&mut self, e: PgRef<'_, PgNode>, info: &VxInspect) -> Result<*mut CSiftVexprNode, SiftError> {
        // SAFETY: `info.name` is null or NUL-terminated; nodes returned by `conv`/`node_args` live in `self.cxt`.
        unsafe {
            let Some(name) = cstr_opt(info.name) else {
                return Ok(ptr::null_mut());
            };
            let args = PgListRef::<PgNode>::from_raw(info.args.cast());
            if name == "jsonb_exists" {
                return self.jsonb_exists_node(args, info.detail);
            }
            if name == "date_trunc" || name == "extract" {
                return self.calendar_node(args, info.detail, name.starts_with('d'));
            }
            let ext_n = self.ext_func_node(e, args, info.detail, name)?;
            if !ext_n.is_null() {
                return Ok(ext_n);
            }
            if info.detail != 1 {
                return Ok(ptr::null_mut());
            }
            let a = self.conv(args.get(0))?;
            if a.is_null() {
                return Ok(ptr::null_mut());
            }
            let aty = (*a).r#type;
            match plan_func(name, info.coll, info.typid, info.result, aty) {
                FuncPlan::Reject => Ok(ptr::null_mut()),
                FuncPlan::Abs { flags } => {
                    let n = self.node_args(SVX_ABS, aty, &[a])?;
                    if let Some(nr) = n.as_mut() {
                        nr.flags |= flags;
                    }
                    Ok(n)
                }
                FuncPlan::Identity => Ok(a),
                FuncPlan::Cast { to_vtype } => {
                    let n = self.node_args(SVX_CAST, to_vtype, &[a])?;
                    if let Some(nr) = n.as_mut() {
                        nr.scale = 0;
                        nr.aux = i32::from(to_vtype == sift_agg_vexpr::vexpr_plan::SVEC_F64);
                    }
                    Ok(n)
                }
            }
        }
    }
}
