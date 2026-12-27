//! Thin C-ABI shim for `src/agg/jsonb_order.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_vexpr::jsonb_order_ops` and `PgAstBridge`.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast_host::{
    EK_BOOL_AND, EK_BOOL_NOT, EK_BOOL_OR, EK_CASE, EK_COALESCE, EK_JSONEXPR, EK_MINMAX, EK_ROWCMP,
    EK_VAR, PgAstHost, PgPtr,
};
use sift_agg_vexpr::jsonb_order_ops::{
    AggSpecReads, JsonOrderHost, JsonOrderPlanMeta, json_cast_order_ok,
};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::host_try;
use crate::hooks::{pg_bool, pg_children, pg_op};
use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::common::write_opt;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;

use crate::abi::consts::SAGG_SRC_ELEM;
use crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
use crate::abi::consts::SIFT_AGG_JPRES_VATT;
use crate::abi::consts::SIFT_AGG_JVIRT_SPAN;
use crate::abi::consts::SIFT_AGG_JVIRT_VATT;

unsafe extern "C" {
    fn sift_json_order_spec(p: *const c_void) -> u64;
    fn sift_json_order_seed(p: *const c_void) -> u64;
    fn sift_json_order_restrictions(p: *const c_void) -> u64;
    fn sift_json_order_flags(p: *const c_void) -> u64;
    fn sift_json_order_safe(
        p: *const c_void,
        col: *const CSiftAggCol,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_json_order_reads(
        p: *const c_void,
        att: i32,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_json_order_group(p: *const c_void, att: i32) -> bool;
    fn sift_json_order_vatt(
        p: *const c_void,
        att: i32,
        out: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_json_order_member(p: *const c_void, att: i32) -> i32;
    fn sift_json_order_true(node: *const c_void) -> bool;
    fn sift_json_order_coalesce(node: *const c_void) -> u64;
    fn sift_json_order_row(node: *const c_void, left: *mut u64, right: *mut u64) -> ();
    fn sift_json_order_formatted(node: *const c_void) -> u64;
    fn sift_json_order_leaked(
        node: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_json_order_has_jsonb(
        node: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_json_order_cost(
        p: *const c_void,
        ri: *const c_void,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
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
    fn sift_json_order_vars(
        mp: *mut c_void,
        node: *const c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_json_order_rows(
        mp: *mut c_void,
        casts: bool,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

struct OrderBridge(PgAstBridge);

fn read<T: Default>(f: impl FnOnce(*mut T, *mut SiftErrBuf) -> SiftStatus) -> Result<T, SiftError> {
    let value = sift_pg_base::guard::host_out(T::default(), |output, err| f(output, err))?;
    Ok(value)
}

fn has_jsonb(node: PgPtr) -> Result<bool, SiftError> {
    // SAFETY: the caller supplies a live expression.
    read(|out, err| unsafe { sift_json_order_has_jsonb(node as *mut _, out, err) })
}

impl OrderBridge {
    fn plan_spec(&self, p: PgPtr) -> *const CSiftAggSpec {
        // SAFETY: p is the current aggregate plan.
        unsafe { sift_json_order_spec(p as *const _) as *const CSiftAggSpec }
    }

    fn walk_short_circuits(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        if n == 0 {
            return Ok(false);
        }
        let kind = self.0.expr_kind(n)?;
        if matches!(
            kind,
            EK_CASE
                | EK_COALESCE
                | EK_BOOL_AND
                | EK_BOOL_OR
                | EK_BOOL_NOT
                | EK_MINMAX
                | EK_ROWCMP
                | EK_JSONEXPR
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

    fn col_read(&mut self, p: PgPtr, c: &CSiftAggCol) -> Result<i32, SiftError> {
        let mr = if c.jmember > 0 {
            SIFT_AGG_JVIRT_SPAN + 2 * (c.jmember - 1) + i32::from(c.jsonb_cast)
        } else {
            -1
        };
        let r = sift_planner::fusion_safety::jsonb_col_raising_read(
            c.jmember,
            c.jleaf,
            c.jtype,
            c.jint,
            c.jsonb_cast,
            c.typid,
            mr,
        );
        if r < 0 {
            return Ok(r);
        }
        // SAFETY: c belongs to this plan and is live throughout the call.
        let safe = read(|out, err| unsafe { sift_json_order_safe(p as *const _, c, out, err) })?;
        Ok(if safe { -1 } else { r })
    }

    fn plan_has_json_work(&mut self, p: PgPtr) -> Result<bool, SiftError> {
        // SAFETY: the plan owns the spec for this walk.
        let s = unsafe { &*self.plan_spec(p) };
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
        for i in 0..s.nkeys.max(0) as usize {
            // SAFETY: `s.key` covers `s.nkeys`.
            if unsafe { (*s.key.add(i)).jleaf } > 0 {
                return Ok(true);
            }
        }
        for a in unsafe { sift_pg_base::guard::opt_slice(s.agg, s.naggs.max(0) as usize) } {
            if a.arg.jleaf > 0 || a.arg2.jleaf > 0 || a.nxcols > 0 {
                return Ok(true);
            }
        }
        if !s.vqual.is_null() && has_jsonb(s.vqual as u64)? {
            return Ok(true);
        }
        let rinfos = unsafe { sift_json_order_restrictions(p as *const _) };
        let nr = self.0.list_len(rinfos)?;
        for i in 0..nr {
            let ri = self.0.list_nth(rinfos, i)?;
            let (_, clause, _, _, _) = self.ri_info(p, ri)?;
            if has_jsonb(clause)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl_pg_ast_host_forward!(OrderBridge);

impl JsonOrderHost for OrderBridge {
    fn plan_meta(&mut self, p: PgPtr) -> Result<JsonOrderPlanMeta, Self::Err> {
        // SAFETY: the plan owns the spec for this walk.
        let s = unsafe { &*self.plan_spec(p) };
        let xs = unsafe { (sift_json_order_seed(p as *const _) as *const CSiftAggExt).as_ref() };
        let x = unsafe { s.ext.as_ref() };
        let jf = unsafe { sift_json_order_flags(p as *const _) };
        Ok(JsonOrderPlanMeta {
            nkeys: s.nkeys.max(0) as usize,
            naggs: s.naggs.max(0) as usize,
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
            vqual_list: s.vqual as usize as u64,
            filter_list: s.filter as usize as u64,
            pgexpr_list: s.pgexpr as usize as u64,
            base_rinfos: unsafe { sift_json_order_restrictions(p as *const _) },
            ext_kexpr: x.map_or(0, |e| e.kexpr as usize as u64),
            ext_resid: x.map_or(0, |e| e.resid as usize as u64),
            ext_jexpr: x.map_or(0, |e| e.jexpr as usize as u64),
        })
    }

    fn key_read_info(&mut self, p: PgPtr, i: usize) -> Result<(i32, u32), Self::Err> {
        let sp = self.plan_spec(p);
        // SAFETY: `i < sp.nkeys`.
        let c = unsafe { *(*sp).key.add(i) };
        Ok((self.col_read(p, &c)?, c.typid))
    }

    fn agg_read_info(&mut self, p: PgPtr, a: usize) -> Result<AggSpecReads, Self::Err> {
        let sp = self.plan_spec(p);
        // SAFETY: `a < sp.naggs`.
        let g = unsafe { *(*sp).agg.add(a) };
        let nx = (g.nxcols.max(0) as usize).min(8);
        let mut r = AggSpecReads {
            fclause: g.fclause,
            arg_read: self.col_read(p, &g.arg)?,
            arg_typid: g.arg.typid,
            arg_derive: g.arg.derive,
            arg2_read: self.col_read(p, &g.arg2)?,
            arg2_typid: g.arg2.typid,
            arg2_derive: g.arg2.derive,
            xcol_reads: [-1; 8],
            xcol_typids: [0; 8],
            xcol_derives: [0; 8],
            nxcols: nx,
        };
        for c in 0..nx {
            let xc = g.xcol[c];
            r.xcol_reads[c] = self.col_read(p, &xc)?;
            r.xcol_typids[c] = xc.typid;
            r.xcol_derives[c] = xc.derive;
        }
        Ok(r)
    }

    fn derive_src_read(&mut self, p: PgPtr, d: usize) -> Result<(i32, u32), Self::Err> {
        let sp = self.plan_spec(p);
        // SAFETY: `d < sp.nderive`.
        let c = unsafe { (*sp).derive[d].src };
        Ok((self.col_read(p, &c)?, c.typid))
    }

    fn derive_reads(&mut self, p: PgPtr, derive_1based: i32) -> Result<Vec<i32>, Self::Err> {
        let list = read(|out, err| unsafe {
            sift_json_order_reads(p as *const _, derive_1based, out, err)
        })?;
        let n = self.0.list_len(list)?;
        let mut v = Vec::with_capacity(n);
        for i in 0..n {
            v.push(self.0.list_nth_int(list, i)?);
        }
        self.0.list_free(list)?;
        Ok(v)
    }

    fn rcol_read_info(&mut self, p: PgPtr, i: usize) -> Result<(i32, bool, bool), Self::Err> {
        let sp = self.plan_spec(p);
        // SAFETY: `sp.ext` is valid and `i < nrcol`.
        let x = unsafe { &*(*sp).ext };
        let col = x.rcol[i];
        let att = (i as i32) + 1;
        let mut in_join = self.has_var_attno(x.resid as usize as u64, att)?
            || self.has_var_attno(x.jexpr as usize as u64, att)?
            || self.has_var_attno(x.kexpr as usize as u64, att)?;
        for d in 0..x.ndims.max(0) as usize {
            if in_join {
                break;
            }
            in_join = self.has_var_attno(x.on[d] as usize as u64, att)?;
        }
        let grp_kind = if col.jmember > 0 && col.jleaf > 0 {
            unsafe { sift_json_order_group(p as *const _, col.jleaf) }
        } else {
            false
        };
        Ok((self.col_read(p, &col)?, in_join, grp_kind))
    }

    fn ext_on_list(&mut self, p: PgPtr, d: usize) -> Result<PgPtr, Self::Err> {
        let sp = self.plan_spec(p);
        // SAFETY: `sp.ext` is valid and `d < ndims`.
        Ok(unsafe { (*(*sp).ext).on[d] as usize as u64 })
    }

    fn xseed_dim_mode(&mut self, p: PgPtr, d: usize) -> Result<i32, Self::Err> {
        let xs = unsafe { sift_json_order_seed(p as *const _) } as *const CSiftAggExt;
        // SAFETY: `xs` is valid and `d < ndims`.
        Ok(unsafe { (*xs).dim[d].mode as i32 })
    }

    fn vatt_read(&mut self, p: PgPtr, attno: i32) -> Result<i32, Self::Err> {
        read(|out, err| unsafe { sift_json_order_vatt(p as *const _, attno, out, err) })
    }

    fn vatt_presence_leaf(&mut self, attno: i32) -> Result<i32, Self::Err> {
        if attno >= SIFT_AGG_JPRES_VATT && attno < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN {
            Ok((attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN)
        } else {
            Ok(-1)
        }
    }

    fn elem_col_read(&mut self, p: PgPtr, typid: u32, slot: i32) -> Result<i32, Self::Err> {
        let mut c: CSiftAggCol = unsafe { core::mem::zeroed() };
        c.typid = typid;
        c.src = SAGG_SRC_ELEM;
        c.slot = slot;
        self.col_read(p, &c)
    }

    fn member_conv_id(&mut self, p: PgPtr, read: i32) -> Result<i32, Self::Err> {
        let att = SIFT_AGG_JMEMBER_VATT + read - SIFT_AGG_JVIRT_SPAN;
        Ok(unsafe { sift_json_order_member(p as *const _, att) })
    }

    fn const_is_true_bool(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(unsafe { sift_json_order_true(n as *const _) })
    }

    fn expr_short_circuits(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        self.walk_short_circuits(n)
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

    fn case_info(&mut self, n: PgPtr) -> Result<(PgPtr, PgPtr, PgPtr), Self::Err> {
        Ok((
            pg_op(17, n, 0, 0)?,
            pg_op(17, n, 0, 1)?,
            pg_op(17, n, 0, 2)?,
        ))
    }

    fn casewhen_info(&mut self, w: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        Ok((pg_op(17, w, 0, 4)?, pg_op(17, w, 0, 5)?))
    }

    fn coalesce_first(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(unsafe { sift_json_order_coalesce(n as *const _) })
    }

    fn rowcompare_firsts(&mut self, n: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        let mut pair = (0, 0);
        unsafe { sift_json_order_row(n as *const _, &mut pair.0, &mut pair.1) };
        Ok(pair)
    }

    fn jsonexpr_formatted(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(unsafe { sift_json_order_formatted(n as *const _) })
    }

    fn expr_direct_children(&mut self, n: PgPtr) -> Result<Vec<PgPtr>, Self::Err> {
        pg_children(n, 0, 0, false)
    }

    fn contain_leaked_vars(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        read(|out, err| unsafe { sift_json_order_leaked(n as *mut _, out, err) })
    }

    fn contain_subplans(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        pg_bool(8, n, 0, 2)
    }

    fn clause_cost(&mut self, p: PgPtr, ri: PgPtr) -> Result<f64, Self::Err> {
        read(|out, err| unsafe { sift_json_order_cost(p as *const _, ri as *const _, out, err) })
    }

    fn ri_info(
        &mut self,
        p: PgPtr,
        ri: PgPtr,
    ) -> Result<(bool, PgPtr, PgPtr, bool, bool), Self::Err> {
        let mut info = (false, 0, 0, false, false);
        host_try(|err| unsafe {
            sift_json_order_qual(
                p as *const _,
                ri as *const _,
                &mut info.0,
                &mut info.1,
                &mut info.2,
                &mut info.3,
                &mut info.4,
                err,
            )
        })?;
        Ok(info)
    }

    fn plan_json_vars(&mut self, p: PgPtr, clause: PgPtr) -> Result<PgPtr, Self::Err> {
        read(|out, err| unsafe { sift_json_order_vars(p as *mut _, clause as *const _, out, err) })
    }

    fn rows_extra_safe(&mut self, p: PgPtr, has_casts: bool) -> Result<bool, Self::Err> {
        read(|out, err| unsafe { sift_json_order_rows(p as *mut _, has_casts, out, err) })
    }
}

/// Drives `sift_agg_json_cast_order_ok`.
///
/// # Safety
/// `p`, `ok_out`, and `err` satisfy C-ABI contracts.
pub unsafe fn sift_rs_json_cast_order_ok(
    p: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut h = OrderBridge(PgAstBridge);
        let ok = if !h.plan_has_json_work(p as u64)? {
            true
        } else {
            json_cast_order_ok(&mut h, p as u64)?
        };
        // SAFETY: `ok_out` is valid when non-null.
        unsafe { write_opt(ok_out, ok) };
        Ok(())
    })
}

/// Direct C-ABI export of `sift_agg_json_cast_order_ok` (`src/agg/jsonb_order.h`).
///
/// # Safety
/// `p` must be a valid `AggPlan *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_cast_order_ok(p: *mut c_void) -> bool {
    let mut ok = false;
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_json_cast_order_ok(p, &mut ok, eb)
        });
    }
    ok
}
