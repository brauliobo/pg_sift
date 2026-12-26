//! Live Rust raising-safety, cast-safety, overflow, path-flag, and constant-param
//! proofs (`r3_apc_ffi::fuse_safety`), backing `src/agg/fuse/pg_hooks.c` and `src/agg/jsonb_order.c`.

use core::ffi::{CStr, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_ht::fuse_safety::{
    FS_AGG_AVG, FS_AGG_AVG_DISTINCT, FS_AGG_STDDEV_POP, FS_AGG_SUM, FS_AGG_SUM_DISTINCT,
    FS_AGG_VAR_SAMP, FS_OID_FLOAT4, FS_OID_FLOAT8, FS_SDB_OK, FS_SVD_ARITH, FS_SVD_NUM_EXPR,
    FS_SVD_PG_EXPR, FuseAggIr, FuseColIr, FuseElemIr, FuseSafetyHost, FuseSourceBoundsOut,
    FuseSpecSummary, fuse_cursor_exec_check, fuse_run_arm_ok, fuse_run_const_params,
    fuse_run_plan_paths, fuse_run_probe_spec_may_raise, fuse_run_spec_may_raise,
};
use sift_planner::r3_fuse::{fuse_sort_op_safe, jsonb_col_raising_read};

use crate::agg_core::exec::expr_str::CSiftAggCol;
use crate::agg_core::plan::join_abi::visit_spec_base_cols;
use crate::ffi_guard;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggSpec, CSiftAggXElem};

/// Classifies a `SiftAggCol` raising read for `jsonb_order`.
#[allow(dead_code)]
pub(crate) fn sift_rs_jsonb_col_raising_read(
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

/// Generic stack payload between Rust `fuse_safety` and C's `fuse_host_cb`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFuseIo {
    pub p: [*const c_void; 4],
    pub i: [i64; 4],
    pub u: [u32; 4],
    pub b: [bool; 4],
}

impl Default for CFuseIo {
    fn default() -> Self {
        Self {
            p: [core::ptr::null(); 4],
            i: [0; 4],
            u: [0; 4],
            b: [false; 4],
        }
    }
}

pub type CFuseCb =
    unsafe extern "C" fn(c_int, *const c_void, *mut CFuseIo, *mut SiftErrBuf) -> SiftStatus;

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
    cb: CFuseCb,
    ctx: *const c_void,
    spec: *const CSiftAggSpec,
    root: *const c_void,
    fact_spec: *const CSiftAggSpec,
}

impl PgFuseHost {
    fn call(&self, op: c_int, io: &mut CFuseIo) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: invokes C `SIFT_HOST_TRY` callback with valid `ctx`, `io`, and `eb`.
        let st = unsafe { (self.cb)(op, self.ctx, io, &mut eb) };
        if st == SiftStatus::Ok {
            Ok(())
        } else {
            Err(SiftError::from_err_buf(st, &eb))
        }
    }

    /// Evaluates expression raising hook (`kind`: 0=expr, 1=vexpr, 2=vexpr_opt_true,
    /// 3=gen_agg_list, 4=test_quals, 5=elem_where, 6=pgexpr_list).
    fn expr_bad(
        &self,
        kind: c_int,
        root: *const c_void,
        node: *const c_void,
    ) -> Result<bool, SiftError> {
        if node.is_null() {
            return Ok(false);
        }
        let mut io = CFuseIo::default();
        io.i[0] = i64::from(kind);
        io.p[0] = root;
        io.p[1] = node;
        self.call(0, &mut io)?;
        Ok(io.b[0])
    }

    fn plan_ok(&self, root: *const c_void) -> Result<(bool, bool), SiftError> {
        // SAFETY: caller guarantees `self.spec` is a valid `CSiftAggSpec`.
        let s = unsafe { &*self.spec };
        let mut date_raises = false;
        if s.affine
            || self.expr_bad(1, root, s.vqual)?
            || self.expr_bad(1, root, s.filter)?
            || self.expr_bad(1, root, s.indexqual)?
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
            let mut io = CFuseIo::default();
            io.i[0] = 6;
            io.p[0] = root;
            io.p[1] = s.pgexpr;
            self.call(0, &mut io)?;
            if io.b[0] {
                return Ok((false, date_raises));
            }
            date_raises |= io.b[1];
        }
        let use_written = !root.is_null() && !s.gen_written.is_null();
        let gen_list = if use_written { s.gen_written } else { s.genref };
        if !gen_list.is_null() {
            let mut io = CFuseIo::default();
            io.i[0] = 3;
            io.p[0] = root;
            io.p[1] = gen_list;
            io.b[0] = use_written;
            self.call(0, &mut io)?;
            if io.b[0] {
                return Ok((false, date_raises));
            }
        }
        if s.ext.is_null() {
            return Ok((true, date_raises));
        }
        // SAFETY: non-null `s.ext` points to a valid `CSiftAggExt`.
        let x = unsafe { &*s.ext };
        if (x.series.lo > 0 && x.series.step == 0)
            || self.expr_bad(1, root, x.kexpr)?
            || self.expr_bad(1, root, x.jexpr)?
            || self.expr_bad(1, root, x.resid)?
        {
            return Ok((false, date_raises));
        }
        for d in 0..x.ndims.clamp(0, 16) as usize {
            if self.expr_bad(1, root, x.on[d])? {
                return Ok((false, date_raises));
            }
        }
        if !x.unnest {
            return Ok((true, date_raises));
        }
        if self.expr_bad(5, root, x.elem_where)?
            || self.expr_bad(1, root, x.r#where)?
            || self.expr_bad(0, root, x.heap_where)?
            || self.expr_bad(1, root, x.late_where)?
            || self.expr_bad(4, root, x.test_quals)?
            || self.expr_bad(0, root, x.elem_array)?
            || self.expr_bad(0, root, x.stream_arrays)?
        {
            return Ok((false, date_raises));
        }
        Ok((true, date_raises))
    }

    fn group_order_raises(&self) -> Result<bool, SiftError> {
        // SAFETY: caller guarantees `self.spec` is a valid `CSiftAggSpec`.
        let s = unsafe { &*self.spec };
        if s.nord <= 0 {
            return Ok(false);
        }
        if self.expr_bad(1, core::ptr::null(), s.ord_expr)? {
            return Ok(true);
        }
        // SAFETY: `s.key` holds `s.nkeys` elements when `s.nkeys > 0`.
        let keys = unsafe { opt_slice(s.key, s.nkeys.max(0) as usize) };
        for i in 0..s.nord.clamp(0, 12) as usize {
            let pos = s.ord[i].pos;
            let key_typid = if pos >= 0 && (pos as usize) < keys.len() {
                keys[pos as usize].typid
            } else {
                0
            };
            let mut io = CFuseIo::default();
            io.i[0] = i as i64;
            io.p[0] = s.ord_expr;
            io.u[0] = s.ord[i].sortop;
            io.u[1] = key_typid;
            self.call(1, &mut io)?;
            if !fuse_sort_op_safe(io.u[0], io.u[1], io.u[2], io.b[0]) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl FuseSafetyHost for PgFuseHost {
    fn spec_summary(&mut self, check_arm: bool) -> Result<FuseSpecSummary, SiftError> {
        // SAFETY: caller guarantees `self.spec` is a valid `CSiftAggSpec`.
        let s = unsafe { &*self.spec };
        let (plan_ok, plan_dr) = if check_arm {
            (true, false)
        } else {
            self.plan_ok(core::ptr::null())?
        };
        let group_order_bad = self.group_order_raises()?;
        let has_ext = !s.ext.is_null();
        let (unnest, ext_probe_bad, late_probe_raises) = if has_ext {
            // SAFETY: non-null `s.ext` is valid.
            let x = unsafe { &*s.ext };
            let lp = x.unnest && self.expr_bad(1, core::ptr::null(), x.late_probe)?;
            let pb = x.key_raises
                || x.jexpr_row
                || x.late_joined
                || !x.test_inits.is_null()
                || self.expr_bad(0, core::ptr::null(), x.first_quals)?
                || self.expr_bad(1, core::ptr::null(), x.late_probe)?;
            (x.unnest, pb, lp)
        } else {
            (false, false, false)
        };
        let mut io = CFuseIo::default();
        io.b[0] = check_arm;
        io.b[1] = has_ext;
        self.call(2, &mut io)?;
        let arm_early_bad = check_arm
            && (s.may_raise
                || io.b[1]
                || self.expr_bad(0, core::ptr::null(), s.vqual)?
                || self.expr_bad(0, core::ptr::null(), s.filter)?
                || self.expr_bad(0, core::ptr::null(), s.indexqual)?);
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
            has_ops: io.b[0],
            fuse_paths_flags: s.fuse_paths_flags,
            ext_probe_bad,
            late_probe_raises,
            arm_early_bad,
            custom_plans_raise: io.b[2],
            has_planned: io.b[3],
            cursor_exec: io.u[0] != 0,
        })
    }

    fn spec_cols(&mut self, rcol_only: bool) -> Result<Vec<FuseColIr>, SiftError> {
        // SAFETY: caller guarantees `self.spec` is a valid `CSiftAggSpec`.
        let s = unsafe { &*self.spec };
        let mut out = Vec::new();
        if rcol_only {
            if !s.ext.is_null() {
                // SAFETY: non-null `s.ext` is valid.
                let x = unsafe { &*s.ext };
                for c in 0..x.nrcol.clamp(0, 16) as usize {
                    out.push(col_from_c(&x.rcol[c]));
                }
            }
            return Ok(out);
        }
        // SAFETY: `s` is a valid `CSiftAggSpec` whose key/agg slices match counts.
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
                let mut io = CFuseIo::default();
                io.i[0] = k as i64;
                io.p[0] = pg_cols.as_mut_ptr().cast::<c_void>();
                io.i[1] = 32;
                self.call(3, &mut io)?;
                for c in &pg_cols[..io.i[0].clamp(0, 32) as usize] {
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
        // SAFETY: caller guarantees `self.spec` is a valid `CSiftAggSpec`.
        let s = unsafe { &*self.spec };
        // SAFETY: `s.agg` holds `s.naggs` elements when `s.naggs > 0`.
        let aggs = unsafe { opt_slice(s.agg, s.naggs.max(0) as usize) };
        Ok(aggs.iter().map(agg_from_c).collect())
    }

    fn spec_elems(&mut self) -> Result<Vec<FuseElemIr>, SiftError> {
        // SAFETY: caller guarantees `self.spec` is a valid `CSiftAggSpec`.
        let s = unsafe { &*self.spec };
        if s.ext.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: non-null `s.ext` is valid.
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
        let mut io = CFuseIo {
            p: [
                f8_leaves.as_ptr().cast::<c_void>(),
                exact_leaves.as_ptr().cast::<c_void>(),
                core::ptr::null(),
                core::ptr::null(),
            ],
            i: [
                i64::from(src_idx),
                f8_leaves.len() as i64,
                exact_leaves.len() as i64,
                0,
            ],
            b: [has_unnest, false, false, false],
            ..CFuseIo::default()
        };
        self.call(4, &mut io)?;
        Ok(FuseSourceBoundsOut {
            plan_not_cheap: io.b[0],
            has_f8_hook: io.b[1],
            f8_ok: io.b[2],
            exact_ok: io.b[3],
        })
    }

    fn exec_unconditional(
        &mut self,
        raise_mask: u8,
        check_siblings: bool,
    ) -> Result<bool, SiftError> {
        let mut io = CFuseIo::default();
        io.u[0] = u32::from(raise_mask);
        io.b[0] = check_siblings;
        self.call(5, &mut io)?;
        Ok(io.b[0])
    }

    fn probe_recordset_pair(&mut self) -> Result<Option<(FuseElemIr, FuseElemIr)>, SiftError> {
        if self.spec.is_null() || self.fact_spec.is_null() {
            return Ok(None);
        }
        // SAFETY: both spec pointers are non-null and valid.
        let (s, fs) = unsafe { (&*self.spec, &*self.fact_spec) };
        if s.nparts != 0 || s.ext.is_null() || fs.ext.is_null() {
            return Ok(None);
        }
        // SAFETY: both `ext` pointers are non-null and valid.
        let (x, o) = unsafe { (&*s.ext, &*fs.ext) };
        if x.ntests != 0 || x.nstreams != 0 || x.elem.key.is_null() != o.elem.key.is_null() {
            return Ok(None);
        }
        if !x.elem.key.is_null() {
            // SAFETY: both keys are non-null NUL-terminated C strings.
            let (k1, k2) = unsafe { (CStr::from_ptr(x.elem.key), CStr::from_ptr(o.elem.key)) };
            if k1 != k2 {
                return Ok(None);
            }
        }
        let mut io = CFuseIo::default();
        self.call(6, &mut io)?;
        Ok(io.b[0].then(|| (elem_from_c(&x.elem), elem_from_c(&o.elem))))
    }

    fn probe_recordset_exact(&mut self, leaves: &[i32]) -> Result<bool, SiftError> {
        let mut io = CFuseIo::default();
        io.p[0] = leaves.as_ptr().cast::<c_void>();
        io.i[0] = leaves.len() as i64;
        self.call(7, &mut io)?;
        Ok(io.b[0])
    }

    fn const_param_sets(&mut self) -> Result<(Vec<u32>, Vec<Vec<u32>>, Vec<Vec<u32>>), SiftError> {
        let mut arm_ext = Vec::new();
        let mut init_ext = Vec::new();
        let mut init_set = Vec::new();
        let mut io = CFuseIo::default();
        self.call(8, &mut io)?;
        let root_plan = io.p[0];
        let mut buf = [0u32; 64];
        let mut read_bms = |bms_ptr: *const c_void, is_list: bool| -> Result<Vec<u32>, SiftError> {
            if bms_ptr.is_null() {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            let mut off = 0i64;
            loop {
                let mut bio = CFuseIo::default();
                bio.p[0] = bms_ptr;
                bio.p[1] = buf.as_mut_ptr().cast::<c_void>();
                bio.i[0] = off;
                bio.i[1] = 64;
                bio.b[0] = is_list;
                self.call(10, &mut bio)?;
                let got = bio.i[0].clamp(0, 64) as usize;
                out.extend_from_slice(&buf[..got]);
                if !bio.b[0] {
                    break;
                }
                off += got as i64;
            }
            Ok(out)
        };
        arm_ext.extend(read_bms(io.p[1], false)?);
        let mut stack = vec![root_plan];
        while let Some(p) = stack.pop() {
            if p.is_null() {
                continue;
            }
            let mut pio = CFuseIo::default();
            pio.p[0] = p;
            self.call(9, &mut pio)?;
            let n_inits = pio.i[0].max(0) as usize;
            let n_kids = pio.i[1].max(0) as usize;
            let inits_list = pio.p[3];
            let kids_list = pio.p[2];
            if !pio.p[1].is_null() {
                stack.push(pio.p[1]);
            }
            if !pio.p[0].is_null() {
                stack.push(pio.p[0]);
            }
            for ki in 0..n_kids {
                let mut kio = CFuseIo::default();
                kio.p[0] = kids_list;
                kio.i[0] = ki as i64;
                kio.b[0] = false;
                self.call(11, &mut kio)?;
                if !kio.p[0].is_null() {
                    stack.push(kio.p[0]);
                }
            }
            for ii in 0..n_inits {
                let mut iio = CFuseIo::default();
                iio.p[0] = inits_list;
                iio.i[0] = ii as i64;
                iio.b[0] = true;
                self.call(11, &mut iio)?;
                if iio.b[0] {
                    init_ext.push(read_bms(iio.p[0], false)?);
                    init_set.push(read_bms(iio.p[1], true)?);
                }
            }
        }
        Ok((arm_ext, init_ext, init_set))
    }
}

/// Unified fuse safety runner (`src/agg/fuse/pg_hooks.c`):
/// `mode=0`: spec_may_raise, `mode=1`: probe_spec_may_raise, `mode=2`: plan_paths,
/// `mode=3`: arm_ok, `mode=4`: const_params, `mode=5`: cursor_exec,
/// `mode=6`: plan_ok, `mode=7`: group_order_may_raise.
///
/// # Safety
/// `spec` / `fact_spec` / `cb` must be valid for the selected mode; outputs null or writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_fuse_run(
    mode: u8,
    arg0: u32,
    arg1: c_int,
    b0: bool,
    b1: bool,
    spec: *const CSiftAggSpec,
    root: *const c_void,
    fact_spec: *const CSiftAggSpec,
    cb: Option<CFuseCb>,
    ctx: *const c_void,
    bool_out: *mut bool,
    bool2_out: *mut bool,
    u8_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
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
            // SAFETY: `bool_out` is null or writable.
            if let Some(o) = unsafe { bool_out.as_mut() } {
                *o = ans;
            }
            return Ok(());
        }
        let Some(cb_fn) = cb else {
            return Err(SiftError::prereq("null fuse host cb", ""));
        };
        let mut host = PgFuseHost {
            cb: cb_fn,
            ctx,
            spec,
            root,
            fact_spec,
        };
        match mode {
            0 => {
                let (raises, skip_kids) = fuse_run_spec_may_raise(&mut host, arg0 as u8, b0)?;
                // SAFETY: output pointers are null or writable.
                if let Some(o) = unsafe { bool_out.as_mut() } {
                    *o = raises;
                }
                // SAFETY: output pointer is null or writable.
                if let Some(o) = unsafe { bool2_out.as_mut() } {
                    *o = skip_kids;
                }
            }
            1 => {
                let raises = fuse_run_probe_spec_may_raise(&mut host, b0)?;
                // SAFETY: `bool_out` is null or writable.
                if let Some(o) = unsafe { bool_out.as_mut() } {
                    *o = raises;
                }
            }
            2 => {
                let flags = fuse_run_plan_paths(&mut host)?;
                // SAFETY: `u8_out` is null or writable.
                if let Some(o) = unsafe { u8_out.as_mut() } {
                    *o = flags;
                }
            }
            3 => {
                let (ok, mask) = fuse_run_arm_ok(&mut host, arg1)?;
                // SAFETY: output pointers are null or writable.
                if let Some(o) = unsafe { bool_out.as_mut() } {
                    *o = ok;
                }
                // SAFETY: output pointer is null or writable.
                if let Some(o) = unsafe { u8_out.as_mut() } {
                    *o = mask;
                }
            }
            4 => {
                let ok = fuse_run_const_params(&mut host, b0, b1)?;
                // SAFETY: `bool_out` is null or writable.
                if let Some(o) = unsafe { bool_out.as_mut() } {
                    *o = ok;
                }
            }
            6 => {
                let (ok, dr) = host.plan_ok(host.root)?;
                // SAFETY: output pointers are null or writable.
                if let Some(o) = unsafe { bool_out.as_mut() } {
                    *o = ok;
                }
                // SAFETY: output pointer is null or writable.
                if let Some(o) = unsafe { bool2_out.as_mut() } {
                    *o = dr;
                }
            }
            7 => {
                let raises = host.group_order_raises()?;
                // SAFETY: `bool_out` is null or writable.
                if let Some(o) = unsafe { bool_out.as_mut() } {
                    *o = raises;
                }
            }
            _ => {}
        }
        Ok(())
    })
}
