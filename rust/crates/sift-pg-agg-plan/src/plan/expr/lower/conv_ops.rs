//! Operator, function, calendar, and ScalarArrayOpExpr lowering methods on `ConvCtx`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::vexpr_plan::{
    BinaryPlan, FuncPlan, SVEC_BOOL, SVEC_DATUM, SVX_ABS, SVX_CAST, SVX_CMP, SVX_NEG,
    VEXPR_FLAG_EXPLICIT_TZ, plan_any_set, plan_binary, plan_calendar, plan_func, plan_unary_neg,
};
use sift_host::SiftError;

use sift_pg_agg_abi::core_vexpr::CSiftVexprNode;

use super::conv::ConvCtx;
use super::string_lowering::value_type_of;
use super::{
    CVxArgs, VXO_DATE_COERCED, VXO_TEXT_CONST, VXO_UNWRAP_CONST, VXO_ZONE_RESOLVE, cstr_opt, vx_op,
};

use sift_pg_agg_exec::vexpr::types::SVX_IN;

impl ConvCtx {
    pub fn op_node(
        &mut self,
        _e: *const c_void,
        info: &CVxArgs,
        distinct: bool,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let Some(name) = cstr_opt(info.str_a) else {
                return Ok(ptr::null_mut());
            };
            if name == "?" {
                return self.jsonb_exists_node(info.ptr_b, info.i32_b);
            }
            if info.i32_b == 2 {
                let ext_n = self.ext_op_node(info.ptr_b, info.i32_b, info.u32_d, info.str_a)?;
                if !ext_n.is_null() {
                    return Ok(ext_n);
                }
                let l = self.list_nth(info.ptr_b, 0)?;
                let r = self.list_nth(info.ptr_b, 1)?;
                let plan = plan_binary(
                    name, info.u32_a, info.u32_b, info.u32_c, info.u32_d, distinct,
                );
                if plan == BinaryPlan::Reject {
                    return Ok(ptr::null_mut());
                }
                let mut a = self.conv(l)?;
                let mut b = self.conv(r)?;
                if a.is_null() || b.is_null() {
                    return Ok(ptr::null_mut());
                }
                let is_num = match plan {
                    BinaryPlan::Cmp { is_num, .. } | BinaryPlan::Arith { is_num, .. } => is_num,
                    BinaryPlan::Reject => false,
                };
                if is_num && { (*a).r#type == SVEC_DATUM || (*b).r#type == SVEC_DATUM } {
                    let mut ul = CVxArgs {
                        ptr_a: l.cast_mut(),
                        ..CVxArgs::default()
                    };
                    vx_op(VXO_UNWRAP_CONST, &mut ul)?;
                    if ul.flag_a {
                        a = self.numeric_datum(ul.u64_a, ul.flag_b)?;
                    }
                    let mut ur = CVxArgs {
                        ptr_a: r.cast_mut(),
                        ..CVxArgs::default()
                    };
                    vx_op(VXO_UNWRAP_CONST, &mut ur)?;
                    if ur.flag_a {
                        b = self.numeric_datum(ur.u64_a, ur.flag_b)?;
                    }
                }
                match plan {
                    BinaryPlan::Cmp { cmp, collid, .. } => {
                        if Self::is_bool(a) != Self::is_bool(b) {
                            return Ok(ptr::null_mut());
                        }
                        let n = self.node_args2(SVX_CMP, SVEC_BOOL, a, b)?;
                        if !n.is_null() {
                            let nr = &mut *n;
                            nr.aux = cmp;
                            nr.flag = distinct;
                            nr.collid = collid;
                        }
                        return Ok(n);
                    }
                    BinaryPlan::Arith { kind, flags, .. } => {
                        let aty = { (*a).r#type };
                        let n = self.node_args2(kind, aty, a, b)?;
                        if !n.is_null() {
                            (*n).flags |= flags;
                        }
                        return Ok(n);
                    }
                    BinaryPlan::Reject => return Ok(ptr::null_mut()),
                }
            }
            if info.i32_b != 1 {
                return Ok(ptr::null_mut());
            }
            let Some(flags) = plan_unary_neg(name, info.u32_a, info.u32_c) else {
                return Ok(ptr::null_mut());
            };
            let arg = self.list_nth(info.ptr_b, 0)?;
            let a = self.conv(arg)?;
            if a.is_null() {
                return Ok(ptr::null_mut());
            }
            let aty = { (*a).r#type };
            let n = self.node_args(SVX_NEG, aty, &[a])?;
            if !n.is_null() {
                (*n).flags |= flags;
            }
            Ok(n)
        }
    }

    fn calendar_node(
        &mut self,
        args: *const c_void,
        nargs: c_int,
        trunc: bool,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        if nargs != 2 && !(trunc && nargs == 3) {
            return Ok(ptr::null_mut());
        }
        let wnode = self.list_nth(args, 0)?;
        let mut wk = CVxArgs {
            ptr_a: wnode.cast_mut(),
            ..CVxArgs::default()
        };
        vx_op(VXO_TEXT_CONST, &mut wk)?;
        if !wk.flag_a {
            return Ok(ptr::null_mut());
        }
        let mut exp_zone = ptr::null_mut();
        let mut utc = false;
        let has_tz = trunc && nargs == 3;
        if has_tz {
            let tznode = self.list_nth(args, 2)?;
            let mut tk = CVxArgs {
                ptr_a: tznode.cast_mut(),
                ..CVxArgs::default()
            };
            vx_op(VXO_TEXT_CONST, &mut tk)?;
            if !tk.flag_a {
                return Ok(ptr::null_mut());
            }
            let mut za = CVxArgs {
                ptr_a: self.keep.cast(),
                str_a: tk.str_a,
                flag_a: true,
                ..CVxArgs::default()
            };
            vx_op(VXO_ZONE_RESOLVE, &mut za)?;
            if !za.flag_b {
                return Ok(ptr::null_mut());
            }
            utc = za.flag_c;
            exp_zone = za.ptr_b;
        }
        let arg1 = self.list_nth(args, 1)?;
        let mut dc = CVxArgs {
            ptr_a: arg1.cast_mut(),
            flag_a: trunc && !has_tz,
            ..CVxArgs::default()
        };
        vx_op(VXO_DATE_COERCED, &mut dc)?;
        // SAFETY: `wk.str_a` is a valid C string from `VXO_TEXT_CONST`.
        let word = unsafe { cstr_opt(wk.str_a) }.unwrap_or("");
        let Some(plan) = plan_calendar(word, trunc, dc.u32_a, !exp_zone.is_null(), utc) else {
            return Ok(ptr::null_mut());
        };
        let src = if !dc.ptr_b.is_null() {
            dc.ptr_b.cast_const()
        } else {
            arg1
        };
        let a = self.conv(src)?;
        if a.is_null() {
            return Ok(ptr::null_mut());
        }
        let n = self.node_args(plan.kind, plan.out_vtype, &[a])?;
        if n.is_null() {
            return Ok(ptr::null_mut());
        }
        // SAFETY: `n` is freshly allocated.
        let nr = unsafe { &mut *n };
        nr.aux = plan.which;
        if !exp_zone.is_null() {
            nr.zone = exp_zone;
            nr.flags |= VEXPR_FLAG_EXPLICIT_TZ;
        } else if plan.use_session_zone {
            if self.zone.is_null() {
                let mut za = CVxArgs {
                    ptr_a: self.keep.cast(),
                    flag_a: false,
                    ..CVxArgs::default()
                };
                vx_op(VXO_ZONE_RESOLVE, &mut za)?;
                self.zone = za.ptr_b;
            }
            nr.zone = self.zone;
        }
        Ok(n)
    }

    pub fn any_node(
        &mut self,
        e: *const c_void,
        info: &CVxArgs,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        // SAFETY: `info.str_a` is null or a valid C string from `get_opname`.
        let Some(op_name) = (unsafe { cstr_opt(info.str_a) }) else {
            return Ok(ptr::null_mut());
        };
        if !info.flag_b {
            return Ok(ptr::null_mut());
        }
        let x = self.conv(info.ptr_b)?;
        if x.is_null() {
            return Ok(ptr::null_mut());
        }
        let Some((xt, xs)) = value_type_of(x.cast_const()) else {
            return Ok(ptr::null_mut());
        };
        let Some(plan) = plan_any_set(op_name, info.u32_a, info.u32_b, xt) else {
            return Ok(ptr::null_mut());
        };
        let set_ptr = self.build_in_set(e, plan.set_kind, xs, plan.is_num, plan.is_f64)?;
        if set_ptr.is_null() {
            return Ok(ptr::null_mut());
        }
        let out = self.node_args(SVX_IN, SVEC_BOOL, &[x])?;
        if !out.is_null() {
            // SAFETY: `out` is freshly allocated.
            let nr = unsafe { &mut *out };
            nr.set = set_ptr.cast_const();
            nr.flag = !info.flag_a;
        }
        Ok(out)
    }

    pub fn func_node(
        &mut self,
        e: *const c_void,
        info: &CVxArgs,
    ) -> Result<*mut CSiftVexprNode, SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let Some(name) = cstr_opt(info.str_a) else {
                return Ok(ptr::null_mut());
            };
            if name == "jsonb_exists" {
                return self.jsonb_exists_node(info.ptr_b, info.i32_b);
            }
            if name == "date_trunc" || name == "extract" {
                return self.calendar_node(info.ptr_b, info.i32_b, name.starts_with('d'));
            }
            let ext_n = self.ext_func_node(e, info.ptr_b, info.i32_b, info.str_a)?;
            if !ext_n.is_null() {
                return Ok(ext_n);
            }
            if info.i32_b != 1 {
                return Ok(ptr::null_mut());
            }
            let arg0 = self.list_nth(info.ptr_b, 0)?;
            let a = self.conv(arg0)?;
            if a.is_null() {
                return Ok(ptr::null_mut());
            }
            let aty = { (*a).r#type };
            match plan_func(name, info.u32_d, info.u32_a, info.u32_c, aty) {
                FuncPlan::Reject => Ok(ptr::null_mut()),
                FuncPlan::Abs { flags } => {
                    let n = self.node_args(SVX_ABS, aty, &[a])?;
                    if !n.is_null() {
                        (*n).flags |= flags;
                    }
                    Ok(n)
                }
                FuncPlan::Identity => Ok(a),
                FuncPlan::Cast { to_vtype } => {
                    let n = self.node_args(SVX_CAST, to_vtype, &[a])?;
                    if !n.is_null() {
                        (*n).scale = 0;
                        (*n).aux = i32::from(to_vtype == sift_agg_vexpr::vexpr_plan::SVEC_F64);
                    }
                    Ok(n)
                }
            }
        }
    }
}
