use super::api;
use crate::guard::call_host;
use crate::plan::abi::join::visit_spec_base_cols;
use core::ffi::{CStr, c_int};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_ht::fuse_safety::{
    FS_AGG_AVG, FS_AGG_AVG_DISTINCT, FS_AGG_STDDEV_POP, FS_AGG_SUM, FS_AGG_SUM_DISTINCT, FS_AGG_VAR_SAMP,
    FS_OID_FLOAT4, FS_OID_FLOAT8, FS_SDB_OK, FS_SVD_ARITH, FS_SVD_NUM_EXPR, FS_SVD_PG_EXPR, FuseAggIr, FuseColIr,
    FuseElemIr, FuseSafetyHost, FuseSourceBoundsOut, FuseSpecSummary,
};
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec, CSiftAggXElem};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_planner::fusion_safety::fuse_sort_op_safe;
#[inline]
fn col_from_c(c: &CSiftAggCol) -> FuseColIr {
    FuseColIr {
        jmember: c.jmember,
        jleaf: c.jleaf,
        typid: c.typid,
        jint: c.jint,
        jtype: c.jtype,
        jsonb_cast: c.jsonb_cast,
    }
}
#[inline]
fn elem_from_c(el: &CSiftAggXElem) -> FuseElemIr {
    let mut ir = FuseElemIr {
        fn_kind: el.r#fn,
        vread: el.vread,
        group_leaf: el.group_leaf,
        ncols: el.ncols,
        attno: el.attno as i16,
        left: el.left,
        semi: el.semi,
        col_kind: [0; 16],
        col_leaf: el.col_leaf,
        col_type: el.col_type,
        col_valid_type: el.col_valid_type,
    };
    for c in 0..el.ncols.clamp(0, 16) as usize {
        ir.col_kind[c] = u8::from(el.col_kind[c]);
    }
    ir
}
#[inline]
const fn agg_from_c(a: &CSiftAggCall) -> FuseAggIr {
    let base = match a.kind {
        FS_AGG_SUM_DISTINCT => FS_AGG_SUM,
        FS_AGG_AVG_DISTINCT => FS_AGG_AVG,
        k => k,
    };
    let folds_ovf =
        (base == FS_AGG_SUM || base == FS_AGG_AVG || (a.kind >= FS_AGG_STDDEV_POP && a.kind <= FS_AGG_VAR_SAMP))
            && (a.arg.typid == FS_OID_FLOAT4 || a.arg.typid == FS_OID_FLOAT8);
    FuseAggIr {
        folds_overflow: folds_ovf,
        arg_src: a.arg.src as u8,
        arg_slot: a.arg.slot as i16,
        arg_jleaf: a.arg.jleaf,
        arg_typid: a.arg.typid,
        arg2_typid: a.arg2.typid,
        nxcols: a.nxcols,
        base_kind: base,
        kind: a.kind,
    }
}
pub(super) struct PgFuseHost<'a> {
    pub(super) ctx: &'a api::CFuseCtx,
    pub(super) spec: Option<&'a CSiftAggSpec>,
    pub(super) fact_spec: Option<&'a CSiftAggSpec>,
}
impl PgFuseHost<'_> {
    fn spec(&self) -> Result<&CSiftAggSpec, SiftError> {
        self.spec.ok_or_else(|| SiftError::invariant("missing aggregate specification for fusion"))
    }
    fn raises(
        &self,
        kind: i64,
        root: crate::pg::NodeOpt<'_>,
        node: crate::pg::NodeOpt<'_>,
        written: bool,
    ) -> Result<[bool; 2], SiftError> {
        let mut flags = [written, false];
        unsafe {
            sift_pg_base::host_result!(api::sift_fuse_raises(
                [root.as_ptr(), node.as_ptr()].as_mut_ptr().cast(),
                &mut { kind },
                flags.as_mut_ptr(),
            ))?;
        }
        Ok(flags)
    }
    fn expr_bad(
        &self,
        kind: c_int,
        root: crate::pg::NodeOpt<'_>,
        node: crate::pg::NodeOpt<'_>,
    ) -> Result<bool, SiftError> {
        if node.is_none() {
            return Ok(false);
        }
        let [raises, _] = self.raises(i64::from(kind), root, node, false)?;
        Ok(raises)
    }
    pub(super) fn plan_ok(
        &self,
        root: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::PlannerInfo>>,
    ) -> Result<(bool, bool), SiftError> {
        let s = self.spec()?;
        let root = crate::pg::opt_abi(root);
        let mut date_raises = false;
        unsafe {
            let bad = |kind, field| self.expr_bad(kind, root, crate::pg::borrow_node(field));
            if s.affine || bad(1, s.vqual)? || bad(1, s.filter)? || bad(1, s.indexqual)? {
                return Ok((false, false));
            }
            for b in 0..s.nbins.max(0) as usize {
                if s.bin[b].status != FS_SDB_OK {
                    return Ok((false, date_raises));
                }
                date_raises = true;
            }
            for k in 0..s.nderive.max(0) as usize {
                let dk = s.derive[k].kind;
                if dk == FS_SVD_ARITH || dk == FS_SVD_NUM_EXPR {
                    return Ok((false, date_raises));
                }
            }
            if !s.pgexpr.is_null() {
                let [raises, date] = self.raises(6, root, crate::pg::borrow_node(s.pgexpr), false)?;
                if raises {
                    return Ok((false, date_raises));
                }
                date_raises |= date;
            }
            let use_written = root.is_some() && !s.gen_written.is_null();
            let gen_list = if use_written { s.gen_written } else { s.genref };
            if !gen_list.is_null() {
                let [raises, _] = self.raises(3, root, crate::pg::borrow_node(gen_list), use_written)?;
                if raises {
                    return Ok((false, date_raises));
                }
            }
            if s.ext.is_null() {
                return Ok((true, date_raises));
            }
            let x = &*s.ext;
            if (x.series.lo > 0 && x.series.step == 0) || bad(1, x.kexpr)? || bad(1, x.jexpr)? || bad(1, x.resid)? {
                return Ok((false, date_raises));
            }
            for d in 0..x.ndims.clamp(0, 16) as usize {
                if bad(1, x.on[d])? {
                    return Ok((false, date_raises));
                }
            }
            if !x.unnest {
                return Ok((true, date_raises));
            }
            if bad(5, x.elem_where)?
                || bad(1, x.r#where)?
                || bad(0, x.heap_where)?
                || bad(1, x.late_where)?
                || bad(4, x.test_quals)?
                || bad(0, x.elem_array)?
                || bad(0, x.stream_arrays)?
            {
                return Ok((false, date_raises));
            }
            Ok((true, date_raises))
        }
    }
    pub(super) fn group_order_raises(&self) -> Result<bool, SiftError> {
        let s = self.spec()?;
        if s.nord <= 0 {
            return Ok(false);
        }
        unsafe {
            if self.expr_bad(1, None, crate::pg::borrow_node(s.ord_expr))? {
                return Ok(true);
            }
            let keys = &*s.keys;
            for i in 0..s.nord.clamp(0, 12) as usize {
                let pos = s.ord[i].pos;
                let key_typid = if pos >= 0 && (pos as usize) < keys.len() { keys[pos as usize].typid } else { 0 };
                let mut operators = [s.ord[i].sortop, key_typid, 0];
                let mut user_compared = false;
                sift_pg_base::host_result!(api::sift_fuse_ordering(
                    &mut s.ord_expr.cast_const().cast(),
                    &mut (i as i64),
                    &mut user_compared,
                    operators.as_mut_ptr(),
                ))?;
                let [sortop, opcode, ty] = operators;
                if !fuse_sort_op_safe(sortop, opcode, ty, user_compared) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
impl FuseSafetyHost for PgFuseHost<'_> {
    fn spec_summary(&mut self, check_arm: bool) -> Result<FuseSpecSummary, SiftError> {
        let s = self.spec()?;
        let (plan_ok, plan_dr) = if check_arm { (true, false) } else { self.plan_ok(None)? };
        let group_order_bad = self.group_order_raises()?;
        let has_ext = !s.ext.is_null();
        let (unnest, ext_probe_bad, late_probe_raises, flags, cursor, arm_early_bad) = unsafe {
            let bad = |kind, field| self.expr_bad(kind, None, crate::pg::borrow_node(field));
            let (unnest, ext_probe_bad, late_probe_raises) = if has_ext {
                let x = &*s.ext;
                let lp = x.unnest && bad(1, x.late_probe)?;
                let pb = x.key_raises
                    || x.jexpr_row
                    || x.late_joined
                    || !x.test_inits.is_null()
                    || bad(0, x.first_quals)?
                    || bad(1, x.late_probe)?;
                (x.unnest, pb, lp)
            } else {
                (false, false, false)
            };
            let mut flags = [check_arm, has_ext, false, false];
            let mut cursor = 0;
            sift_pg_base::host_result!(api::sift_fuse_arm(self.ctx, flags.as_mut_ptr(), &mut cursor,))?;
            let arm_early_bad =
                check_arm && (s.may_raise || flags[1] || bad(0, s.vqual)? || bad(0, s.filter)? || bad(0, s.indexqual)?);
            (unnest, ext_probe_bad, late_probe_raises, flags, cursor, arm_early_bad)
        };
        let [has_ops, _session_dependent, custom_plans_raise, has_planned] = flags;
        let disqualified_spec = s.topk != 0
            || s.ntopk > 0
            || !s.topk_count.is_null()
            || !s.skip.is_null()
            || s.rows
            || !s.prune.is_null()
            || !s.prune_array.is_null()
            || !s.prune_opt.is_null()
            || s.text_indexoid != 0;
        Ok(FuseSpecSummary {
            may_raise: s.may_raise,
            date_range_raises: s.date_range_raises,
            disqualified_spec,
            plan_exprs_bad: !plan_ok,
            plan_date_raises: plan_dr,
            group_order_bad,
            has_ext,
            unnest,
            nparts: s.parts.count(),
            relid_valid: s.relid != 0,
            has_ops,
            fuse_paths_flags: s.fuse_paths_flags,
            ext_probe_bad,
            late_probe_raises,
            arm_early_bad,
            custom_plans_raise,
            has_planned,
            cursor_exec: cursor != 0,
        })
    }
    fn spec_cols(&mut self, rcol_only: bool) -> Result<Vec<FuseColIr>, SiftError> {
        let s = self.spec()?;
        let mut out = Vec::new();
        if rcol_only {
            if !s.ext.is_null() {
                let x = unsafe { &*s.ext };
                for c in 0..x.nrcol.clamp(0, 16) as usize {
                    out.push(col_from_c(&x.rcol[c]));
                }
            }
            return Ok(out);
        }
        visit_spec_base_cols(s, |c| out.push(col_from_c(c)));
        for k in 0..s.nderive.clamp(0, 64) as usize {
            let d = &s.derive[k];
            if d.kind == FS_SVD_PG_EXPR {
                let mut pg_cols = [CSiftAggCol {
                    attno: 0,
                    typid: 0,
                    scale: 0,
                    jleaf: 0,
                    jmember: 0,
                    jtype: false,
                    jsonb_cast: false,
                    jint: false,
                    src: 0,
                    dim: 0,
                    slot: 0,
                    derive: 0,
                    collid: 0,
                }; 32];
                let mut range = [k as i64, 32];
                unsafe {
                    sift_pg_base::host_result!(api::sift_fuse_derived(
                        self.ctx,
                        &mut pg_cols.as_mut_ptr().cast_const().cast(),
                        range.as_mut_ptr(),
                    ))?;
                }
                let [count, _] = range;
                for c in &pg_cols[..count.clamp(0, 32) as usize] {
                    out.push(col_from_c(c));
                }
            } else {
                out.push(col_from_c(&d.src));
                for c in 0..d.ncond.clamp(0, 4) as usize {
                    out.push(col_from_c(&d.cond[c]));
                }
            }
        }
        Ok(out)
    }
    fn spec_aggs(&mut self) -> Result<Vec<FuseAggIr>, SiftError> {
        let s = self.spec()?;
        let aggs = &*s.calls;
        Ok(aggs.iter().map(agg_from_c).collect())
    }
    fn spec_elems(&mut self) -> Result<Vec<FuseElemIr>, SiftError> {
        let s = self.spec()?;
        if s.ext.is_null() {
            return Ok(Vec::new());
        }
        let x = unsafe { &*s.ext };
        if !x.unnest {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(1 + x.nstreams.clamp(0, 3) as usize);
        out.push(elem_from_c(&x.elem));
        for i in 0..x.nstreams.clamp(0, 3) as usize {
            out.push(elem_from_c(&x.streams[i]));
        }
        Ok(out)
    }
    fn check_source_bounds(
        &mut self,
        src_idx: i32,
        f8_leaves: &[i32],
        exact_leaves: &[i32],
        has_unnest: bool,
    ) -> Result<FuseSourceBoundsOut, SiftError> {
        let mut flags = [has_unnest, false, false, false];
        unsafe {
            sift_pg_base::host_result!(api::sift_fuse_paths(
                self.ctx,
                [f8_leaves.as_ptr().cast(), exact_leaves.as_ptr().cast()].as_mut_ptr(),
                [i64::from(src_idx), f8_leaves.len() as i64, exact_leaves.len() as i64,].as_mut_ptr(),
                flags.as_mut_ptr(),
            ))?;
        }
        let [plan_not_cheap, has_f8_hook, f8_ok, exact_ok] = flags;
        Ok(FuseSourceBoundsOut { plan_not_cheap, has_f8_hook, f8_ok, exact_ok })
    }
    fn exec_unconditional(&mut self, raise_mask: u8, check_siblings: bool) -> Result<bool, SiftError> {
        let mut unconditional = check_siblings;
        unsafe {
            sift_pg_base::host_result!(api::sift_fuse_unconditional(
                self.ctx,
                &mut unconditional,
                &mut u32::from(raise_mask),
            ))?;
        }
        Ok(unconditional)
    }
    fn probe_recordset_pair(&mut self) -> Result<Option<(FuseElemIr, FuseElemIr)>, SiftError> {
        let (Some(s), Some(fs)) = (self.spec, self.fact_spec) else {
            return Ok(None);
        };
        if !s.parts.is_empty() || s.ext.is_null() || fs.ext.is_null() {
            return Ok(None);
        }
        unsafe {
            let (x, o) = (&*s.ext, &*fs.ext);
            if x.ntests != 0 || x.nstreams != 0 || x.elem.key.is_null() != o.elem.key.is_null() {
                return Ok(None);
            }
            if !x.elem.key.is_null()
                && !o.elem.key.is_null()
                && CStr::from_ptr(x.elem.key) != CStr::from_ptr(o.elem.key)
            {
                return Ok(None);
            }
            let mut compatible = false;
            sift_pg_base::host_result!(api::sift_fuse_compatible(self.ctx, &mut compatible))?;
            Ok(compatible.then(|| (elem_from_c(&x.elem), elem_from_c(&o.elem))))
        }
    }
    fn probe_recordset_exact(&mut self, leaves: &[i32]) -> Result<bool, SiftError> {
        let mut exact = false;
        unsafe {
            sift_pg_base::host_result!(api::sift_fuse_exact(
                self.ctx,
                &mut leaves.as_ptr().cast(),
                &mut (leaves.len() as i64),
                &mut exact,
            ))?;
        }
        Ok(exact)
    }
    fn const_param_sets(&mut self) -> Result<(Vec<u32>, Vec<Vec<u32>>, Vec<Vec<u32>>), SiftError> {
        let mut arm_ext = Vec::new();
        let mut init_ext = Vec::new();
        let mut init_set = Vec::new();
        unsafe {
            let mut roots = [core::ptr::null(); 2];
            call_host(|_| api::sift_fuse_root(self.ctx, roots.as_mut_ptr()))?;
            let [root_plan, ext] = roots;
            let mut buf = [0u32; 64];
            let mut read_bms = |bms_ptr: *const PgNode, is_list: bool| -> Result<Vec<u32>, SiftError> {
                if bms_ptr.is_null() {
                    return Ok(Vec::new());
                }
                let mut out = Vec::new();
                let mut off = 0i64;
                loop {
                    let mut range = [off, 64];
                    let mut more = is_list;
                    call_host(|_| {
                        api::sift_fuse_params(
                            [bms_ptr, buf.as_mut_ptr().cast()].as_mut_ptr().cast(),
                            range.as_mut_ptr(),
                            &mut more,
                        )
                    })?;
                    let [count, _] = range;
                    let got = count.clamp(0, 64) as usize;
                    out.extend_from_slice(&buf[..got]);
                    if !more {
                        break;
                    }
                    off += got as i64;
                }
                Ok(out)
            };
            arm_ext.extend(read_bms(ext.cast(), false)?);
            let mut stack = vec![root_plan];
            while let Some(p) = stack.pop() {
                if p.is_null() {
                    continue;
                }
                let mut children = [p, core::ptr::null(), core::ptr::null(), core::ptr::null()];
                let mut counts = [0; 2];
                call_host(|_| api::sift_fuse_children(children.as_mut_ptr(), counts.as_mut_ptr()))?;
                let [left, right, kids_list, inits_list] = children;
                let [inits, kids] = counts;
                let n_inits = inits.max(0) as usize;
                let n_kids = kids.max(0) as usize;
                if !right.is_null() {
                    stack.push(right);
                }
                if !left.is_null() {
                    stack.push(left);
                }
                for ki in 0..n_kids {
                    let mut child = kids_list;
                    call_host(|_| api::sift_fuse_item((&raw mut child).cast(), &mut (ki as i64)))?;
                    if !child.is_null() {
                        stack.push(child);
                    }
                }
                for ii in 0..n_inits {
                    let mut params = [inits_list, core::ptr::null()];
                    let mut found = true;
                    call_host(|_| {
                        api::sift_fuse_subplan(self.ctx, params.as_mut_ptr().cast(), &mut (ii as i64), &mut found)
                    })?;
                    let [external, set] = params;
                    if found {
                        init_ext.push(read_bms(external.cast(), false)?);
                        init_set.push(read_bms(set.cast(), true)?);
                    }
                }
            }
        }
        Ok((arm_ext, init_ext, init_set))
    }
}
