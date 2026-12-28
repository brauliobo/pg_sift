use crate::guard::opt_slice;
use crate::plan::abi::join::visit_spec_base_cols;
use core::ffi::{CStr, c_int};
use sift_abi::HostPlannerInfo;
use sift_host::SiftError;
use sift_ht::fuse_safety::{
    FS_AGG_AVG, FS_AGG_AVG_DISTINCT, FS_AGG_STDDEV_POP, FS_AGG_SUM, FS_AGG_SUM_DISTINCT,
    FS_AGG_VAR_SAMP, FS_OID_FLOAT4, FS_OID_FLOAT8, FS_SDB_OK, FS_SVD_ARITH, FS_SVD_NUM_EXPR,
    FS_SVD_PG_EXPR, FuseAggIr, FuseColIr, FuseElemIr, FuseSafetyHost, FuseSourceBoundsOut,
    FuseSpecSummary, fuse_cursor_exec_check, fuse_run_arm_ok, fuse_run_const_params,
    fuse_run_plan_paths, fuse_run_probe_spec_may_raise, fuse_run_spec_may_raise,
};
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec, CSiftAggXElem};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_planner::fusion_safety::{fuse_sort_op_safe, jsonb_col_raising_read};
#[allow(dead_code)]
pub fn sift_rs_jsonb_col_raising_read(
    jmember: c_int,
    jleaf: c_int,
    jtype: bool,
    jint: bool,
    jsonb_cast: bool,
    typid: u32,
    member_read_id: c_int,
) -> c_int {
    jsonb_col_raising_read(
        jmember,
        jleaf,
        jtype,
        jint,
        jsonb_cast,
        typid,
        member_read_id,
    )
}
use super::api;
use crate::guard::call_host;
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
    let folds_ovf = (base == FS_AGG_SUM
        || base == FS_AGG_AVG
        || (a.kind >= FS_AGG_STDDEV_POP && a.kind <= FS_AGG_VAR_SAMP))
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
struct PgFuseHost {
    ctx: *const api::CFuseCtx,
    spec: *const CSiftAggSpec,
    root: *const HostPlannerInfo,
    fact_spec: *const CSiftAggSpec,
}
impl PgFuseHost {
    fn raises(
        &self,
        kind: i64,
        root: *const sift_abi::HostPlannerInfo,
        node: *const sift_abi::PgNode,
        written: bool,
    ) -> Result<[bool; 2], SiftError> {
        let mut flags = [written, false];
        call_host(|err| unsafe {
            api::sift_fuse_raises(
                [root, node.cast()].as_mut_ptr().cast(),
                &mut { kind },
                flags.as_mut_ptr(),
                err,
            )
        })?;
        Ok(flags)
    }
    fn expr_bad(
        &self,
        kind: c_int,
        root: *const HostPlannerInfo,
        node: *const sift_abi::PgNode,
    ) -> Result<bool, SiftError> {
        if node.is_null() {
            return Ok(false);
        }
        let [raises, _] = self.raises(i64::from(kind), root.cast(), node, false)?;
        Ok(raises)
    }
    fn plan_ok(&self, root: *const HostPlannerInfo) -> Result<(bool, bool), SiftError> {
        let s = unsafe { &*self.spec };
        let mut date_raises = false;
        if s.affine
            || self.expr_bad(1, root, s.vqual.cast())?
            || self.expr_bad(1, root, s.filter.cast())?
            || self.expr_bad(1, root, s.indexqual.cast())?
        {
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
            let [raises, date] = self.raises(6, root.cast(), s.pgexpr.cast(), false)?;
            if raises {
                return Ok((false, date_raises));
            }
            date_raises |= date;
        }
        let use_written = !root.is_null() && !s.gen_written.is_null();
        let gen_list = if use_written { s.gen_written } else { s.genref };
        if !gen_list.is_null() {
            let [raises, _] = self.raises(3, root.cast(), gen_list.cast(), use_written)?;
            if raises {
                return Ok((false, date_raises));
            }
        }
        if s.ext.is_null() {
            return Ok((true, date_raises));
        }
        let x = unsafe { &*s.ext };
        if (x.series.lo > 0 && x.series.step == 0)
            || self.expr_bad(1, root, x.kexpr.cast())?
            || self.expr_bad(1, root, x.jexpr.cast())?
            || self.expr_bad(1, root, x.resid.cast())?
        {
            return Ok((false, date_raises));
        }
        for d in 0..x.ndims.clamp(0, 16) as usize {
            if self.expr_bad(1, root, x.on[d].cast())? {
                return Ok((false, date_raises));
            }
        }
        if !x.unnest {
            return Ok((true, date_raises));
        }
        if self.expr_bad(5, root, x.elem_where.cast())?
            || self.expr_bad(1, root, x.r#where.cast())?
            || self.expr_bad(0, root, x.heap_where.cast())?
            || self.expr_bad(1, root, x.late_where.cast())?
            || self.expr_bad(4, root, x.test_quals.cast())?
            || self.expr_bad(0, root, x.elem_array.cast())?
            || self.expr_bad(0, root, x.stream_arrays.cast())?
        {
            return Ok((false, date_raises));
        }
        Ok((true, date_raises))
    }
    fn group_order_raises(&self) -> Result<bool, SiftError> {
        let s = unsafe { &*self.spec };
        if s.nord <= 0 {
            return Ok(false);
        }
        if self.expr_bad(1, core::ptr::null(), s.ord_expr.cast())? {
            return Ok(true);
        }
        let keys = unsafe { opt_slice(s.key, s.nkeys.max(0) as usize) };
        for i in 0..s.nord.clamp(0, 12) as usize {
            let pos = s.ord[i].pos;
            let key_typid = if pos >= 0 && (pos as usize) < keys.len() {
                keys[pos as usize].typid
            } else {
                0
            };
            let mut operators = [s.ord[i].sortop, key_typid, 0];
            let mut user_compared = false;
            call_host(|err| unsafe {
                api::sift_fuse_ordering(
                    (&raw const s.ord_expr).cast_mut().cast(),
                    &mut (i as i64),
                    &mut user_compared,
                    operators.as_mut_ptr(),
                    err,
                )
            })?;
            let [sortop, opcode, ty] = operators;
            if !fuse_sort_op_safe(sortop, opcode, ty, user_compared) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
impl FuseSafetyHost for PgFuseHost {
    fn spec_summary(&mut self, check_arm: bool) -> Result<FuseSpecSummary, SiftError> {
        let s = unsafe { &*self.spec };
        let (plan_ok, plan_dr) = if check_arm {
            (true, false)
        } else {
            self.plan_ok(core::ptr::null())?
        };
        let group_order_bad = self.group_order_raises()?;
        let has_ext = !s.ext.is_null();
        let (unnest, ext_probe_bad, late_probe_raises) = if has_ext {
            let x = unsafe { &*s.ext };
            let lp = x.unnest && self.expr_bad(1, core::ptr::null(), x.late_probe.cast())?;
            let pb = x.key_raises
                || x.jexpr_row
                || x.late_joined
                || !x.test_inits.is_null()
                || self.expr_bad(0, core::ptr::null(), x.first_quals.cast())?
                || self.expr_bad(1, core::ptr::null(), x.late_probe.cast())?;
            (x.unnest, pb, lp)
        } else {
            (false, false, false)
        };
        let mut flags = [check_arm, has_ext, false, false];
        let mut cursor = 0;
        call_host(|err| unsafe {
            api::sift_fuse_arm(self.ctx, flags.as_mut_ptr(), &mut cursor, err)
        })?;
        let [has_ops, session_dependent, custom_plans_raise, has_planned] = flags;
        let arm_early_bad = check_arm
            && (s.may_raise
                || session_dependent
                || self.expr_bad(0, core::ptr::null(), s.vqual.cast())?
                || self.expr_bad(0, core::ptr::null(), s.filter.cast())?
                || self.expr_bad(0, core::ptr::null(), s.indexqual.cast())?);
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
            nparts: s.nparts,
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
        let s = unsafe { &*self.spec };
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
        unsafe { visit_spec_base_cols(s, |c| out.push(col_from_c(c))) };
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
                call_host(|err| unsafe {
                    api::sift_fuse_derived(
                        self.ctx,
                        &mut pg_cols.as_mut_ptr().cast_const().cast(),
                        range.as_mut_ptr(),
                        err,
                    )
                })?;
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
        let s = unsafe { &*self.spec };
        let aggs = unsafe { opt_slice(s.agg, s.naggs.max(0) as usize) };
        Ok(aggs.iter().map(agg_from_c).collect())
    }
    fn spec_elems(&mut self) -> Result<Vec<FuseElemIr>, SiftError> {
        let s = unsafe { &*self.spec };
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
        call_host(|err| unsafe {
            api::sift_fuse_paths(
                self.ctx,
                [f8_leaves.as_ptr().cast(), exact_leaves.as_ptr().cast()].as_mut_ptr(),
                [
                    i64::from(src_idx),
                    f8_leaves.len() as i64,
                    exact_leaves.len() as i64,
                ]
                .as_mut_ptr(),
                flags.as_mut_ptr(),
                err,
            )
        })?;
        let [plan_not_cheap, has_f8_hook, f8_ok, exact_ok] = flags;
        Ok(FuseSourceBoundsOut {
            plan_not_cheap,
            has_f8_hook,
            f8_ok,
            exact_ok,
        })
    }
    fn exec_unconditional(
        &mut self,
        raise_mask: u8,
        check_siblings: bool,
    ) -> Result<bool, SiftError> {
        let mut unconditional = check_siblings;
        call_host(|err| unsafe {
            api::sift_fuse_unconditional(
                self.ctx,
                &mut unconditional,
                &mut u32::from(raise_mask),
                err,
            )
        })?;
        Ok(unconditional)
    }
    fn probe_recordset_pair(&mut self) -> Result<Option<(FuseElemIr, FuseElemIr)>, SiftError> {
        if self.spec.is_null() || self.fact_spec.is_null() {
            return Ok(None);
        }
        let (s, fs) = unsafe { (&*self.spec, &*self.fact_spec) };
        if s.nparts != 0 || s.ext.is_null() || fs.ext.is_null() {
            return Ok(None);
        }
        let (x, o) = unsafe { (&*s.ext, &*fs.ext) };
        if x.ntests != 0 || x.nstreams != 0 || x.elem.key.is_null() != o.elem.key.is_null() {
            return Ok(None);
        }
        if !x.elem.key.is_null() {
            let (k1, k2) = unsafe { (CStr::from_ptr(x.elem.key), CStr::from_ptr(o.elem.key)) };
            if k1 != k2 {
                return Ok(None);
            }
        }
        let mut compatible = false;
        call_host(|err| unsafe { api::sift_fuse_compatible(self.ctx, &mut compatible, err) })?;
        Ok(compatible.then(|| (elem_from_c(&x.elem), elem_from_c(&o.elem))))
    }
    fn probe_recordset_exact(&mut self, leaves: &[i32]) -> Result<bool, SiftError> {
        let mut exact = false;
        call_host(|err| unsafe {
            api::sift_fuse_exact(
                self.ctx,
                &mut leaves.as_ptr().cast(),
                &mut (leaves.len() as i64),
                &mut exact,
                err,
            )
        })?;
        Ok(exact)
    }
    fn const_param_sets(&mut self) -> Result<(Vec<u32>, Vec<Vec<u32>>, Vec<Vec<u32>>), SiftError> {
        let mut arm_ext = Vec::new();
        let mut init_ext = Vec::new();
        let mut init_set = Vec::new();
        let mut roots = [core::ptr::null(); 2];
        call_host(|_| unsafe { api::sift_fuse_root(self.ctx, roots.as_mut_ptr()) })?;
        let [root_plan, ext] = roots;
        let mut buf = [0u32; 64];
        let mut read_bms =
            |bms_ptr: *const sift_abi::PgNode, is_list: bool| -> Result<Vec<u32>, SiftError> {
                if bms_ptr.is_null() {
                    return Ok(Vec::new());
                }
                let mut out = Vec::new();
                let mut off = 0i64;
                loop {
                    let mut range = [off, 64];
                    let mut more = is_list;
                    call_host(|_| unsafe {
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
            call_host(|_| unsafe {
                api::sift_fuse_children(children.as_mut_ptr(), counts.as_mut_ptr())
            })?;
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
                call_host(|_| unsafe {
                    api::sift_fuse_item((&raw mut child).cast(), &mut (ki as i64))
                })?;
                if !child.is_null() {
                    stack.push(child);
                }
            }
            for ii in 0..n_inits {
                let mut params = [inits_list, core::ptr::null()];
                let mut found = true;
                call_host(|_| unsafe {
                    api::sift_fuse_subplan(
                        self.ctx,
                        params.as_mut_ptr().cast(),
                        &mut (ii as i64),
                        &mut found,
                    )
                })?;
                let [external, set] = params;
                if found {
                    init_ext.push(read_bms(external.cast(), false)?);
                    init_set.push(read_bms(set.cast(), true)?);
                }
            }
        }
        Ok((arm_ext, init_ext, init_set))
    }
}
pub(super) unsafe fn fuse_run_op(
    mode: u8,
    arg0: u32,
    arg1: c_int,
    b0: bool,
    b1: bool,
    spec: *const CSiftAggSpec,
    root: *const HostPlannerInfo,
    fact_spec: *const CSiftAggSpec,
    ctx: *const api::CFuseCtx,
    bool_out: *mut bool,
    bool2_out: *mut bool,
    u8_out: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if mode == 5 {
            let ans = fuse_cursor_exec_check(
                (arg0 & 1) != 0,
                (arg0 & 2) != 0,
                (arg0 & 4) != 0,
                (arg0 & 8) != 0,
                (arg0 & 16) != 0,
                (arg0 & 32) != 0,
                (arg0 & 64) != 0,
            );
            if let Some(o) = { bool_out.as_mut() } {
                *o = ans;
            }
            return Ok(());
        }
        let mut host = PgFuseHost {
            ctx,
            spec,
            root,
            fact_spec,
        };
        match mode {
            0 => {
                let (raises, skip_kids) = fuse_run_spec_may_raise(&mut host, arg0 as u8, b0)?;
                if let Some(o) = { bool_out.as_mut() } {
                    *o = raises;
                }
                if let Some(o) = { bool2_out.as_mut() } {
                    *o = skip_kids;
                }
            }
            1 => {
                let raises = fuse_run_probe_spec_may_raise(&mut host, b0)?;
                if let Some(o) = { bool_out.as_mut() } {
                    *o = raises;
                }
            }
            2 => {
                let flags = fuse_run_plan_paths(&mut host)?;
                if let Some(o) = { u8_out.as_mut() } {
                    *o = flags;
                }
            }
            3 => {
                let (ok, mask) = fuse_run_arm_ok(&mut host, arg1)?;
                if let Some(o) = { bool_out.as_mut() } {
                    *o = ok;
                }
                if let Some(o) = { u8_out.as_mut() } {
                    *o = mask;
                }
            }
            4 => {
                let ok = fuse_run_const_params(&mut host, b0, b1)?;
                if let Some(o) = { bool_out.as_mut() } {
                    *o = ok;
                }
            }
            6 => {
                let (ok, dr) = host.plan_ok(host.root)?;
                if let Some(o) = { bool_out.as_mut() } {
                    *o = ok;
                }
                if let Some(o) = { bool2_out.as_mut() } {
                    *o = dr;
                }
            }
            7 => {
                let raises = host.group_order_raises()?;
                if let Some(o) = { bool_out.as_mut() } {
                    *o = raises;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
