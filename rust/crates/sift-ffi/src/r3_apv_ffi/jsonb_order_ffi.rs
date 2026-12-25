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

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggSpec};
use crate::r3_apv_ffi::ast_bridge::{PgAstBridge, impl_pg_ast_host_forward};
use crate::r3_apv_ffi::write_opt;
use crate::tgv_host::{sift_tgv_jorder_op, tgv_pg_rs_call};

const SIFT_AGG_JVIRT_VATT: i32 = 24576;
const SIFT_AGG_JVIRT_SPAN: i32 = 1024;
const SIFT_AGG_JPRES_VATT: i32 = SIFT_AGG_JVIRT_VATT + 4 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JMEMBER_VATT: i32 = SIFT_AGG_JVIRT_VATT + 7 * SIFT_AGG_JVIRT_SPAN;
const SAGG_SRC_ELEM: u32 = 2;

const JOP_PLAN_PTRS: u32 = 1;
const JOP_COL_CHECK_SAFE: u32 = 2;
const JOP_DERIVE_READS: u32 = 8;
const JOP_RCOL_GROUP_KIND: u32 = 9;
const JOP_VATT_READ: u32 = 12;
const JOP_MEMBER_CONV_ID: u32 = 15;
const JOP_CONST_TRUE_BOOL: u32 = 16;
const JOP_CASE_INFO: u32 = 20;
const JOP_CASEWHEN_INFO: u32 = 21;
const JOP_COALESCE_FIRST: u32 = 22;
const JOP_ROWCMP_FIRSTS: u32 = 23;
const JOP_JSONEXPR_FORMATTED: u32 = 24;
const JOP_DIRECT_CHILDREN: u32 = 25;
const JOP_CONTAIN_LEAKED: u32 = 26;
const JOP_CONTAIN_SUBPLANS: u32 = 27;
const JOP_CLAUSE_COST: u32 = 28;
const JOP_RI_INFO: u32 = 29;
const JOP_PLAN_JSON_VARS: u32 = 30;
const JOP_ROWS_EXTRA_SAFE: u32 = 31;
const JOP_EXPR_HAS_JSONB: u32 = 32;

struct OrderBridge(PgAstBridge);

impl OrderBridge {
    #[inline]
    fn jcall(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
        let mut out = [0u64; 8];
        host_try(|eb| {
            // SAFETY: `sift_tgv_jorder_op` wraps PG ops in `SIFT_HOST_TRY` and writes <= 8 words.
            unsafe { sift_tgv_jorder_op(op, a, b, c, out.as_mut_ptr(), eb) }
        })?;
        Ok(out)
    }

    fn plan_spec(&mut self, p: PgPtr) -> Result<*const CSiftAggSpec, SiftError> {
        Ok(self.jcall(JOP_PLAN_PTRS, p, 0, 0)?[0] as usize as *const CSiftAggSpec)
    }

    fn drain_ptr_list(&mut self, list: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let n = self.0.list_len(list)?;
        let mut v = Vec::with_capacity(n);
        for i in 0..n {
            v.push(self.0.list_nth(list, i)?);
        }
        self.0.list_free(list)?;
        Ok(v)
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
        let r = sift_planner::r3_fuse::jsonb_col_raising_read(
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
        let safe = self.jcall(
            JOP_COL_CHECK_SAFE,
            p,
            (c as *const CSiftAggCol) as usize as u64,
            0,
        )?[0]
            != 0;
        Ok(if safe { -1 } else { r })
    }

    fn plan_has_json_work(&mut self, p: PgPtr) -> Result<bool, SiftError> {
        let ptrs = self.jcall(JOP_PLAN_PTRS, p, 0, 0)?;
        // SAFETY: `ptrs[0]` points to `p->spec`.
        let s = unsafe { &*(ptrs[0] as usize as *const CSiftAggSpec) };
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
        for i in 0..s.naggs.max(0) as usize {
            // SAFETY: `s.agg` covers `s.naggs`.
            let a = unsafe { &*s.agg.add(i) };
            if a.arg.jleaf > 0 || a.arg2.jleaf > 0 || a.nxcols > 0 {
                return Ok(true);
            }
        }
        if !s.vqual.is_null()
            && self.jcall(JOP_EXPR_HAS_JSONB, s.vqual as usize as u64, 0, 0)?[0] != 0
        {
            return Ok(true);
        }
        let rinfos = ptrs[2];
        let nr = self.0.list_len(rinfos)?;
        for i in 0..nr {
            let ri = self.0.list_nth(rinfos, i)?;
            let (_, clause, _, _, _) = self.ri_info(p, ri)?;
            if self.jcall(JOP_EXPR_HAS_JSONB, clause, 0, 0)?[0] != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl_pg_ast_host_forward!(OrderBridge);

impl JsonOrderHost for OrderBridge {
    fn plan_meta(&mut self, p: PgPtr) -> Result<JsonOrderPlanMeta, Self::Err> {
        let ptrs = self.jcall(JOP_PLAN_PTRS, p, 0, 0)?;
        // SAFETY: `ptrs[0]` is `&p->spec`, `ptrs[1]` is `p->xseed` (nullable).
        let s = unsafe { &*(ptrs[0] as usize as *const CSiftAggSpec) };
        let xs = unsafe { (ptrs[1] as usize as *const CSiftAggExt).as_ref() };
        let x = unsafe { s.ext.as_ref() };
        let jf = ptrs[3];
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
            base_rinfos: ptrs[2],
            ext_kexpr: x.map_or(0, |e| e.kexpr as usize as u64),
            ext_resid: x.map_or(0, |e| e.resid as usize as u64),
            ext_jexpr: x.map_or(0, |e| e.jexpr as usize as u64),
        })
    }

    fn key_read_info(&mut self, p: PgPtr, i: usize) -> Result<(i32, u32), Self::Err> {
        let sp = self.plan_spec(p)?;
        // SAFETY: `i < sp.nkeys`.
        let c = unsafe { *(*sp).key.add(i) };
        Ok((self.col_read(p, &c)?, c.typid))
    }

    fn agg_read_info(&mut self, p: PgPtr, a: usize) -> Result<AggSpecReads, Self::Err> {
        let sp = self.plan_spec(p)?;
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
        let sp = self.plan_spec(p)?;
        // SAFETY: `d < sp.nderive`.
        let c = unsafe { (*sp).derive[d].src };
        Ok((self.col_read(p, &c)?, c.typid))
    }

    fn derive_reads(&mut self, p: PgPtr, derive_1based: i32) -> Result<Vec<i32>, Self::Err> {
        let list = self.jcall(JOP_DERIVE_READS, p, derive_1based as i64 as u64, 0)?[0];
        let n = self.0.list_len(list)?;
        let mut v = Vec::with_capacity(n);
        for i in 0..n {
            v.push(self.0.list_nth_int(list, i)?);
        }
        self.0.list_free(list)?;
        Ok(v)
    }

    fn rcol_read_info(&mut self, p: PgPtr, i: usize) -> Result<(i32, bool, bool), Self::Err> {
        let sp = self.plan_spec(p)?;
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
            self.jcall(JOP_RCOL_GROUP_KIND, p, col.jleaf as u64, 0)?[0] != 0
        } else {
            false
        };
        Ok((self.col_read(p, &col)?, in_join, grp_kind))
    }

    fn ext_on_list(&mut self, p: PgPtr, d: usize) -> Result<PgPtr, Self::Err> {
        let sp = self.plan_spec(p)?;
        // SAFETY: `sp.ext` is valid and `d < ndims`.
        Ok(unsafe { (*(*sp).ext).on[d] as usize as u64 })
    }

    fn xseed_dim_mode(&mut self, p: PgPtr, d: usize) -> Result<i32, Self::Err> {
        let xs = self.jcall(JOP_PLAN_PTRS, p, 0, 0)?[1] as usize as *const CSiftAggExt;
        // SAFETY: `xs` is valid and `d < ndims`.
        Ok(unsafe { (*xs).dim[d].mode as i32 })
    }

    fn vatt_read(&mut self, p: PgPtr, attno: i32) -> Result<i32, Self::Err> {
        Ok(self.jcall(JOP_VATT_READ, p, attno as i64 as u64, 0)?[0] as i32)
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
        Ok(self.jcall(
            JOP_MEMBER_CONV_ID,
            p,
            (SIFT_AGG_JMEMBER_VATT + read - SIFT_AGG_JVIRT_SPAN) as i64 as u64,
            0,
        )?[0] as i32)
    }

    fn const_is_true_bool(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.jcall(JOP_CONST_TRUE_BOOL, n, 0, 0)?[0] != 0)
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
        let o = self.jcall(JOP_CASE_INFO, n, 0, 0)?;
        Ok((o[0], o[1], o[2]))
    }

    fn casewhen_info(&mut self, w: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        let o = self.jcall(JOP_CASEWHEN_INFO, w, 0, 0)?;
        Ok((o[0], o[1]))
    }

    fn coalesce_first(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.jcall(JOP_COALESCE_FIRST, n, 0, 0)?[0])
    }

    fn rowcompare_firsts(&mut self, n: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        let o = self.jcall(JOP_ROWCMP_FIRSTS, n, 0, 0)?;
        Ok((o[0], o[1]))
    }

    fn jsonexpr_formatted(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.jcall(JOP_JSONEXPR_FORMATTED, n, 0, 0)?[0])
    }

    fn expr_direct_children(&mut self, n: PgPtr) -> Result<Vec<PgPtr>, Self::Err> {
        let list = self.jcall(JOP_DIRECT_CHILDREN, n, 0, 0)?[0];
        self.drain_ptr_list(list)
    }

    fn contain_leaked_vars(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.jcall(JOP_CONTAIN_LEAKED, n, 0, 0)?[0] != 0)
    }

    fn contain_subplans(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.jcall(JOP_CONTAIN_SUBPLANS, n, 0, 0)?[0] != 0)
    }

    fn clause_cost(&mut self, p: PgPtr, ri: PgPtr) -> Result<f64, Self::Err> {
        Ok(f64::from_bits(self.jcall(JOP_CLAUSE_COST, p, ri, 0)?[0]))
    }

    fn ri_info(
        &mut self,
        p: PgPtr,
        ri: PgPtr,
    ) -> Result<(bool, PgPtr, PgPtr, bool, bool), Self::Err> {
        let o = self.jcall(JOP_RI_INFO, p, ri, 0)?;
        Ok((o[0] != 0, o[1], o[2], o[3] != 0, o[4] != 0))
    }

    fn plan_json_vars(&mut self, p: PgPtr, clause: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.jcall(JOP_PLAN_JSON_VARS, p, clause, 0)?[0])
    }

    fn rows_extra_safe(&mut self, p: PgPtr, has_casts: bool) -> Result<bool, Self::Err> {
        Ok(self.jcall(JOP_ROWS_EXTRA_SAFE, p, u64::from(has_casts), 0)?[0] != 0)
    }
}

/// Drives `sift_agg_json_cast_order_ok`.
///
/// # Safety
/// `p`, `ok_out`, and `err` satisfy C-ABI contracts.
pub(crate) unsafe fn sift_rs_json_cast_order_ok(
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
