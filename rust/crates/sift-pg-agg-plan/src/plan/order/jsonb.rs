use crate::abi::consts::{
    SAGG_SRC_ELEM, SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JPRES_VATT, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT,
};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast::{
    EK_BOOL_AND, EK_BOOL_NOT, EK_BOOL_OR, EK_CASE, EK_COALESCE, EK_JSONEXPR, EK_MINMAX, EK_ROWCMP, EK_VAR, PgAstHost,
    PgPtr,
};
use sift_agg_vexpr::jsonb_order::{AggSpecReads, JsonOrderHost, JsonOrderPlanMeta, json_cast_order_ok};
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::sys as pg;
use sift_pg_base::{guard, host_result};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_planner::fusion_safety;
unsafe extern "C" {
    fn sift_json_order_flags(p: *const c_void) -> u64;
    fn sift_json_order_reads(p: *const c_void, att: i32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_json_order_group(p: *const c_void, att: i32) -> bool;
    fn sift_json_order_vatt(p: *const c_void, att: i32, out: *mut i32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_json_order_member(p: *const c_void, att: i32) -> i32;
    fn sift_json_order_formatted(node: *const c_void) -> u64;
    fn sift_json_order_leaked(node: *mut c_void, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_json_order_cost(p: *const c_void, ri: *const c_void, out: *mut f64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_json_order_qual(
        p: *const c_void,
        ri: *const c_void,
        pseudo: *mut bool,
        clause: *mut u64,
        guarded: *mut u64,
        batch: *mut bool,
        unnest: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_json_order_rows(mp: *mut c_void, casts: bool, out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
}
struct OrderBridge<'a>(PgAstBridge, &'a CAggPlan);
fn has_jsonb(node: PgPtr) -> Result<bool, SiftError> {
    unsafe { pg_try_call(|| crate::plan::qual::exports::sift_agg_expr_has_jsonb(node as *mut _)) }
}
impl OrderBridge<'_> {
    fn plan_ptr(&self) -> *const CAggPlan {
        ptr::from_ref(self.1)
    }
    fn walk_short_circuits(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        if n == 0 {
            return Ok(false);
        }
        let kind = self.0.expr_kind(n)?;
        if matches!(
            kind,
            EK_CASE | EK_COALESCE | EK_BOOL_AND | EK_BOOL_OR | EK_BOOL_NOT | EK_MINMAX | EK_ROWCMP | EK_JSONEXPR
        ) {
            return Ok(true);
        }
        let kids = self.expr_direct_children(n)?;
        for ch in kids {
            if self.walk_short_circuits(ch)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn walk_all_vars(&mut self, n: PgPtr, out: &mut Vec<PgPtr>) -> Result<(), SiftError> {
        if n == 0 {
            return Ok(());
        }
        if self.0.expr_kind(n)? == EK_VAR {
            out.push(n);
            return Ok(());
        }
        let kids = self.expr_direct_children(n)?;
        for ch in kids {
            self.walk_all_vars(ch, out)?;
        }
        Ok(())
    }
    fn has_var_attno(&mut self, n: PgPtr, att: i32) -> Result<bool, SiftError> {
        if n == 0 {
            return Ok(false);
        }
        if self.0.expr_kind(n)? == EK_VAR {
            return Ok(i32::from(self.0.var_info(n)?.varattno) == att);
        }
        let kids = self.expr_direct_children(n)?;
        for ch in kids {
            if self.has_var_attno(ch, att)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn col_read(&mut self, c: &CSiftAggCol) -> Result<i32, SiftError> {
        let mr = if c.jmember > 0 { SIFT_AGG_JVIRT_SPAN + 2 * (c.jmember - 1) + i32::from(c.jsonb_cast) } else { -1 };
        let r = fusion_safety::jsonb_col_raising_read(c.jmember, c.jleaf, c.jtype, c.jint, c.jsonb_cast, c.typid, mr);
        if r < 0 {
            return Ok(r);
        }
        let safe = crate::ile::jsonb::json_check_safe_impl(self.plan_ptr().cast(), c)?;
        Ok(if safe { -1 } else { r })
    }
    fn plan_has_json_work(&mut self, p: PgPtr) -> Result<bool, SiftError> {
        let s = &self.1.spec;
        if !s.jmembers.is_null()
            || !s.jsonqual.is_null()
            || !s.ext.is_null()
            || !s.pgexpr.is_null()
            || s.nderive != 0
            || s.nfilters != 0
            || !s.filter.is_null()
            || s.rows
        {
            return Ok(true);
        }
        for key in &*s.keys {
            if key.jleaf > 0 {
                return Ok(true);
            }
        }
        for a in &*s.calls {
            if a.arg.jleaf > 0 || a.arg2.jleaf > 0 || a.nxcols > 0 {
                return Ok(true);
            }
        }
        if !s.vqual.is_null() && has_jsonb((s.vqual) as usize as u64)? {
            return Ok(true);
        }
        // SAFETY: `self.1.rel` is a live `RelOptInfo`.
        let rinfos = unsafe { pg::pg_relopt_baserestrictinfo(self.1.rel.cast()) };
        for ri in crate::pg::planner_list(&rinfos.cast()).iter().map(|node| node.as_ptr().cast::<sift_abi::PgNode>()) {
            let (_, clause, _, _, _) = self.ri_info(p, u64_p(ri))?;
            if has_jsonb(clause)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
impl_pg_ast_host_forward!(OrderBridge<'_>);
impl JsonOrderHost for OrderBridge<'_> {
    fn plan_meta(&mut self, _p: PgPtr) -> Result<JsonOrderPlanMeta, Self::Err> {
        let plan = self.1;
        let s = &plan.spec;
        // SAFETY: `plan`, `plan.rel`, `plan.xseed`, and `s.ext` are live planner state for the call.
        let (jf, xs, x, base_rinfos) = unsafe {
            (
                sift_json_order_flags(self.plan_ptr().cast()),
                plan.xseed.as_ref(),
                s.ext.as_ref(),
                u64_p(pg::pg_relopt_baserestrictinfo(plan.rel.cast())),
            )
        };
        Ok(JsonOrderPlanMeta {
            nkeys: s.keys.len(),
            naggs: s.calls.len(),
            nderive: s.nderive.max(0) as usize,
            nfilters: s.nfilters.max(0) as usize,
            ntop_sort: s.ntopk.max(0) as usize,
            rows_mode: s.rows,
            has_text: (jf & 1) != 0,
            has_ext: x.is_some() && (jf & 2) != 0,
            has_xseed: xs.is_some(),
            xseed_unnest: xs.is_some_and(|e| e.unnest),
            xseed_row_tests: xs.is_some_and(|e| e.row_tests),
            xseed_has_resid: xs.is_some_and(|e| !e.resid.is_null()),
            ext_unnest: x.is_some_and(|e| e.unnest),
            ext_row_tests: x.is_some_and(|e| e.row_tests),
            raise_after_quals: (jf & 4) != 0,
            raise_after_filter: (jf & 8) != 0,
            raise_in_groups: (jf & 16) != 0,
            tests_raise_in_groups: (jf & 32) != 0,
            unnest_raise_rows: (jf & 64) != 0,
            xseed_ndims: xs.map_or(0, |e| e.ndims.max(0) as usize),
            ext_nrcol: x.map_or(0, |e| e.nrcol.max(0) as usize),
            ext_ndims: x.map_or(0, |e| e.ndims.max(0) as usize),
            vqual_list: (s.vqual) as usize as u64,
            filter_list: (s.filter) as usize as u64,
            pgexpr_list: (s.pgexpr) as usize as u64,
            base_rinfos,
            ext_kexpr: (x.map_or(ptr::null_mut(), |e| e.kexpr)) as usize as u64,
            ext_resid: (x.map_or(ptr::null_mut(), |e| e.resid)) as usize as u64,
            ext_jexpr: (x.map_or(ptr::null_mut(), |e| e.jexpr)) as usize as u64,
        })
    }
    fn key_read_info(&mut self, _p: PgPtr, i: usize) -> Result<(i32, u32), Self::Err> {
        let c = self.1.spec.keys[i];
        Ok((self.col_read(&c)?, c.typid))
    }
    fn agg_read_info(&mut self, _p: PgPtr, a: usize) -> Result<AggSpecReads, Self::Err> {
        let g = self.1.spec.calls[a];
        let nx = (g.nxcols.max(0) as usize).min(8);
        let mut r = AggSpecReads {
            fclause: g.fclause,
            arg_read: self.col_read(&g.arg)?,
            arg_typid: g.arg.typid,
            arg_derive: g.arg.derive,
            arg2_read: self.col_read(&g.arg2)?,
            arg2_typid: g.arg2.typid,
            arg2_derive: g.arg2.derive,
            xcol_reads: [-1; 8],
            xcol_typids: [0; 8],
            xcol_derives: [0; 8],
            nxcols: nx,
        };
        for c in 0..nx {
            let xc = g.xcol[c];
            r.xcol_reads[c] = self.col_read(&xc)?;
            r.xcol_typids[c] = xc.typid;
            r.xcol_derives[c] = xc.derive;
        }
        Ok(r)
    }
    fn derive_src_read(&mut self, _p: PgPtr, d: usize) -> Result<(i32, u32), Self::Err> {
        let c = self.1.spec.derive[d].src;
        Ok((self.col_read(&c)?, c.typid))
    }
    fn derive_reads(&mut self, _p: PgPtr, derive_1based: i32) -> Result<Vec<i32>, Self::Err> {
        let list = guard::host_out(Default::default(), |out, err| unsafe {
            sift_json_order_reads(self.plan_ptr().cast(), derive_1based, out, err)
        })?;
        let v = crate::plan::scope::pg_leaf::list_ints(list).collect();
        self.0.list_free(list)?;
        Ok(v)
    }
    fn rcol_read_info(&mut self, _p: PgPtr, i: usize) -> Result<(i32, bool, bool), Self::Err> {
        let sp = &self.1.spec;
        // SAFETY: `sp.ext` and `self.1` are live whenever `plan_meta` reported `ext_nrcol > 0`.
        let (x, col, grp_kind) = unsafe {
            let x = &*sp.ext;
            let col = x.rcol[i];
            let grp_kind = if col.jmember > 0 && col.jleaf > 0 {
                sift_json_order_group(self.plan_ptr().cast(), col.jleaf)
            } else {
                false
            };
            (x, col, grp_kind)
        };
        let att = (i as i32) + 1;
        let mut in_join = self.has_var_attno((x.resid) as usize as u64, att)?
            || self.has_var_attno((x.jexpr) as usize as u64, att)?
            || self.has_var_attno((x.kexpr) as usize as u64, att)?;
        for d in 0..x.ndims.max(0) as usize {
            if in_join {
                break;
            }
            in_join = self.has_var_attno((x.on[d]) as usize as u64, att)?;
        }
        Ok((self.col_read(&col)?, in_join, grp_kind))
    }
    fn ext_on_list(&mut self, _p: PgPtr, d: usize) -> Result<PgPtr, Self::Err> {
        // SAFETY: `self.1.spec.ext` is live whenever `ext_ndims > 0`.
        let ext = unsafe { &*self.1.spec.ext };
        Ok(u64_p(ext.on[d]))
    }
    fn xseed_dim_mode(&mut self, _p: PgPtr, d: usize) -> Result<i32, Self::Err> {
        // SAFETY: `self.1.xseed` is live whenever `xseed_ndims > 0`.
        let seed = unsafe { &*self.1.xseed };
        Ok(seed.dim[d].mode as i32)
    }
    fn vatt_presence_leaf(&mut self, attno: i32) -> Result<i32, Self::Err> {
        if attno >= SIFT_AGG_JPRES_VATT && attno < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN {
            Ok((attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN)
        } else {
            Ok(-1)
        }
    }
    fn elem_col_read(&mut self, _p: PgPtr, typid: u32, slot: i32) -> Result<i32, Self::Err> {
        let c = CSiftAggCol { typid: typid, src: SAGG_SRC_ELEM, slot: slot, ..Default::default() };
        self.col_read(&c)
    }
    fn member_conv_id(&mut self, _p: PgPtr, read: i32) -> Result<i32, Self::Err> {
        let att = SIFT_AGG_JMEMBER_VATT + read - SIFT_AGG_JVIRT_SPAN;
        Ok(unsafe { sift_json_order_member(self.plan_ptr().cast(), att) })
    }
    fn expr_raising_vars(&mut self, p: PgPtr, n: PgPtr) -> Result<Vec<PgPtr>, Self::Err> {
        let mut all = Vec::new();
        self.walk_all_vars(n, &mut all)?;
        let mut out: Vec<PgPtr> = Vec::new();
        for v in all {
            let vi = self.0.var_info(v)?;
            if self.vatt_read(p, i32::from(vi.varattno))? >= 0 {
                let mut dup = false;
                for &prev in &out {
                    if self.0.equal_nodes(prev, v)? {
                        dup = true;
                        break;
                    }
                }
                if !dup {
                    out.push(v);
                }
            }
        }
        Ok(out)
    }
    fn expr_var_attnos_all(&mut self, n: PgPtr) -> Result<Vec<(i32, u32)>, Self::Err> {
        let mut vars = Vec::new();
        self.walk_all_vars(n, &mut vars)?;
        let mut out = Vec::with_capacity(vars.len());
        for v in vars {
            let vi = self.0.var_info(v)?;
            out.push((i32::from(vi.varattno), vi.vartype));
        }
        Ok(out)
    }
    fn coalesce_first(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(unsafe {
            let args = pg::pg_coalesce_args(n as *const _);
            pg::pg_list_nth_ptr::<PgNode>(args, 0).map_or(0, |p| u64_p(p))
        })
    }
    fn rowcompare_firsts(&mut self, n: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        Ok(unsafe {
            let l = pg::pg_list_nth_ptr::<PgNode>(pg::pg_rowcmp_largs(n as *const _), 0).map_or(0, |p| u64_p(p));
            let r = pg::pg_list_nth_ptr::<PgNode>(pg::pg_rowcmp_rargs(n as *const _), 0).map_or(0, |p| u64_p(p));
            (l, r)
        })
    }
    fn expr_direct_children(&mut self, n: PgPtr) -> Result<sift_host::StackVec<PgPtr, 16>, Self::Err> {
        if n == 0 {
            return Ok(sift_host::StackVec::new());
        }
        let mut out = sift_host::StackVec::new();
        if crate::plan::host::client::try_expr_children_fast(crate::pg::node_ptr(n), false, &mut out) {
            return Ok(out);
        }
        sift_pg_core::sys::crt::host_cb::with_pg_children(n, 0, 0, false, |items| {
            Ok(sift_host::StackVec::from_slice(items))
        })
    }
    fn ri_info(&mut self, _p: PgPtr, ri: PgPtr) -> Result<(bool, PgPtr, PgPtr, bool, bool), Self::Err> {
        let mut info = (false, 0, 0, false, false);
        unsafe {
            host_result!(sift_json_order_qual(
                self.plan_ptr().cast(),
                ri as *const _,
                &mut info.0,
                &mut info.1,
                &mut info.2,
                &mut info.3,
                &mut info.4
            ))
        }?;
        Ok(info)
    }
    fn vatt_read(&mut self, _p: PgPtr, attno: i32) -> Result<i32, Self::Err> {
        guard::host_out(Default::default(), |out, err| unsafe {
            sift_json_order_vatt(self.plan_ptr().cast(), attno, out, err)
        })
    }
    fn const_is_true_bool(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(n != 0
            && unsafe {
                pg::pg_node_tag(n as *const _) == pg::pg_layout().t_const && pg::pg_const_value(n as *const _) != 0
            })
    }
    fn expr_short_circuits(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        self.walk_short_circuits(n)
    }
    fn case_info(&mut self, n: PgPtr) -> Result<(PgPtr, PgPtr, PgPtr), Self::Err> {
        Ok((
            native_ast::case_arg(n as *const _),
            native_ast::case_arms(n as *const _),
            native_ast::case_default(n as *const _),
        ))
    }
    fn casewhen_info(&mut self, w: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        Ok((native_ast::when_expr(w as *const _), native_ast::when_result(w as *const _)))
    }
    fn jsonexpr_formatted(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(unsafe { sift_json_order_formatted(n as *const _) })
    }
    fn contain_leaked_vars(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        guard::host_out(Default::default(), |out, err| unsafe { sift_json_order_leaked(n as *mut _, out, err) })
    }
    fn contain_subplans(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        native_ast::subplans(n as *const _).map(|value| value != 0)
    }
    fn clause_cost(&mut self, _p: PgPtr, ri: PgPtr) -> Result<f64, Self::Err> {
        guard::host_out(Default::default(), |out, err| unsafe {
            sift_json_order_cost(self.plan_ptr().cast(), ri as *const _, out, err)
        })
    }
    fn plan_json_vars(&mut self, _p: PgPtr, clause: PgPtr) -> Result<PgPtr, Self::Err> {
        unsafe {
            pg_try_call(|| {
                u64_p(crate::plan::cte::exports::sift_agg_plan_json_vars(
                    self.plan_ptr().cast_mut().cast(),
                    clause as *mut _,
                    true,
                ))
            })
        }
    }
    fn rows_extra_safe(&mut self, _p: PgPtr, has_casts: bool) -> Result<bool, Self::Err> {
        guard::host_out(Default::default(), |out, err| unsafe {
            sift_json_order_rows(self.plan_ptr().cast_mut().cast(), has_casts, out, err)
        })
    }
}
pub(crate) unsafe fn json_cast_order_ok_impl(p: &CAggPlan) -> Result<bool, SiftError> {
    let raw = u64_p(ptr::from_ref(p));
    let mut h = OrderBridge(PgAstBridge, p);
    Ok(!h.plan_has_json_work(raw)? || json_cast_order_ok(&mut h, raw)?)
}
pub unsafe extern "C" fn sift_agg_json_cast_order_ok(p: *mut c_void) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            *ok = json_cast_order_ok_impl(&*p.cast::<CAggPlan>())?;
            Ok(())
        })
    }
}
