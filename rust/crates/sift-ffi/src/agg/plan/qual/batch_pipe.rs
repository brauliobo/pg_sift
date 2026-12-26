//! Batch-qual (`RustBq`) and `QualPipeHost` implementation for `s1_qual`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_host::SiftError;

use crate::agg::plan::expr::compile::pgexpr_exec;
use crate::agg::plan::expr::lower::CSiftAggInput;
use crate::agg::plan::s1::host::{S1Io, pg_list_op, s1_ast_6, s1_ast_q, s1_exec_6, s1_exec_q};
use crate::agg_core::exec::{CSiftBatchSel, CSiftVec, SVEC_DICT32, SVEC_I32};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_core_ffi::expr_eval_ffi::CSiftAggPgExpr;
use crate::r3_core_ffi::host_cb::{pg_bool, pg_op};
use crate::r3_core_ffi::qual_pipeline_ffi::{QualPipeHost, pg_list, run_bq_open};

use crate::agg::plan::qual::batch::{
    RustPgQual, SIFT_AGG_BQ_RELID, bq_machine_eligible, bq_machine_runs, bq_plan_ok, bq_step,
    bq_text_slot, eval_null_test, pgqual_filter, pgqual_open, sq_text_clause,
};
use crate::agg::plan::qual::batch_keys::{
    apply_bq_text_qual, bq_propagate_step_mask, finish_batch_sel, qual_narrow_i64_to_i32,
    sift_rs_qual_promote_op_ok, sift_rs_qual_promote_saop_ok,
};

use crate::agg::plan::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};

pub(crate) struct RustBqText {
    pub(crate) slot: c_int,
    pub(crate) clause_index: c_int,
    pub(crate) q_ptr: u64,
}

pub(crate) struct RustBqStep {
    pub(crate) vx_ptr: u64,
    pub(crate) pg: *mut RustPgQual,
    pub(crate) slot: c_int,
    pub(crate) step_ptr: u64,
}

pub(crate) struct RustBq {
    pub(crate) vx_ptr: u64,
    pub(crate) has_vx: bool,
    pub(crate) steps: Vec<RustBqStep>,
    pub(crate) pg: *mut RustPgQual,
    pub(crate) pgx: *mut RustPgQual,
    pub(crate) texts: Vec<RustBqText>,
    pub(crate) first_unsafe: c_int,
    pub(crate) end_unsafe: c_int,
    pub(crate) vexpr_ctx: u64,
    pub(crate) in_ptr: u64,
    pub(crate) src: Vec<*const CSiftVec>,
    pub(crate) col: Vec<CSiftVec>,
    pub(crate) narrow: Vec<*mut i32>,
}

/// # Safety
/// `p` must be null or from `Box::into_raw(Box::new(RustBq))`.
unsafe extern "C" fn drop_bq(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: created by `Box::into_raw` in `bq_open`.
        let _ = unsafe { Box::from_raw(p.cast::<RustBq>()) };
    }
}

pub(crate) struct S1QualPipeHost {
    pub(crate) cx: u64,
    pub(crate) bq: *mut RustBq,
    pub(crate) prepared: *mut CSiftAggPgExpr,
    pub(crate) index: u64,
    pub(crate) spec: *mut CSiftAggSpec,
    pub(crate) allow_ext_where: bool,
    pub(crate) root: u64,
    pub(crate) relid: u64,
    pub(crate) params: u64,
    pub(crate) split_in: u64,
    pub(crate) split_out: u64,
}

impl QualPipeHost for S1QualPipeHost {
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(pg_op(1, l, 0, 0)? as usize)
    }
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError> {
        pg_op(2, l, 0, i as i64)
    }
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        pg_op(9, n, 0, 0)
    }
    fn peel(&self, n: u64) -> Result<u64, SiftError> {
        pg_op(5, n, 0, 0)
    }
    fn expr_type(&self, e: u64) -> Result<u32, SiftError> {
        Ok(pg_op(6, e, 0, 0)? as u32)
    }
    fn base_type(&self, t: u32) -> Result<u32, SiftError> {
        Ok(pg_op(6, u64::from(t), 0, 3)? as u32)
    }
    fn elem_type(&self, t: u32) -> Result<u32, SiftError> {
        Ok(pg_op(25, u64::from(t), 0, 11)? as u32)
    }
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError> {
        Ok((pg_op(14, b, 0, 0)?, pg_op(14, b, 0, 1)?))
    }
    fn nulltest_info(&self, nt: u64) -> Result<(u8, bool, u64), SiftError> {
        let f = pg_op(15, nt, 0, 0)?;
        Ok(((f & 0xff) as u8, ((f >> 8) & 1) != 0, pg_op(15, nt, 0, 1)?))
    }
    fn param_kind(&self, p: u64) -> Result<u8, SiftError> {
        Ok((pg_op(19, p, 0, 0)? & 0xff) as u8)
    }
    fn op_info(&self, op: u64) -> Result<(u32, u64, u32), SiftError> {
        Ok((
            (pg_op(12, op, 0, 0)? & 0xffff_ffff) as u32,
            pg_op(12, op, 0, 1)?,
            pg_op(12, op, 0, 2)? as u32,
        ))
    }
    fn saop_info(&self, sa: u64) -> Result<(u32, bool, u64, u32), SiftError> {
        let p = pg_op(27, sa, 0, 0)?;
        Ok((
            (p & 0xffff_ffff) as u32,
            (p >> 32) != 0,
            pg_op(27, sa, 0, 1)?,
            pg_op(27, sa, 0, 2)? as u32,
        ))
    }
    fn var_info(&self, v: u64) -> Result<(u16, i16, u32), SiftError> {
        let p = pg_op(10, v, 0, 0)?;
        Ok((
            (p & 0xffff) as u16,
            ((p >> 16) & 0xffff) as i16,
            pg_op(10, v, 0, 1)? as u32,
        ))
    }
    fn commutator(&self, opno: u32) -> Result<u32, SiftError> {
        Ok(pg_op(25, u64::from(opno), 0, 12)? as u32)
    }
    fn text_bytes_eq(&self, coll: u32) -> Result<bool, SiftError> {
        pg_bool(25, u64::from(coll), 0, 8)
    }
    fn agg_class(&self, t: u32) -> Result<i32, SiftError> {
        Ok(pg_op(25, u64::from(t), 0, 10)? as i32)
    }
    fn bq_has_exec(&self, clause: u64) -> Result<bool, SiftError> {
        pgexpr_exec(clause)
    }
    fn bq_add_text(&self, clause: u64, clause_idx: i32) -> Result<bool, SiftError> {
        // SAFETY: `self.bq` is valid during `bq_open`.
        let bq = unsafe { &mut *self.bq };
        let tq_ptr = s1_ast_q(30, self.cx, 0, 0, 0, 8)?[0];
        let sl = bq_text_slot(bq.in_ptr, clause, tq_ptr)?;
        if sl < 0 {
            let _ = s1_exec_q(1, tq_ptr, 0, 0, 0, 9)?;
            return Ok(false);
        }
        bq.texts.push(RustBqText {
            slot: sl,
            clause_index: clause_idx,
            q_ptr: tq_ptr,
        });
        Ok(true)
    }
    fn bq_is_step(&self, clause: u64) -> Result<bool, SiftError> {
        Ok(bq_step(clause)? > 0)
    }
    fn bq_add_step(&self, clause: u64) -> Result<(), SiftError> {
        // SAFETY: `self.bq` is valid during `bq_open`.
        let bq = unsafe { &mut *self.bq };
        let ql = pg_list_op(5, [clause, 0, 0, 0, 0, 0])?;
        let out = s1_ast_q(30, self.cx, clause, bq.in_ptr, 0, 9)?;
        let step_ptr = out[0];
        let slot = out[1] as i64 as c_int;
        let vx_ptr = if bq_machine_eligible(clause)? {
            s1_ast_6(30, [self.cx, ql, bq.in_ptr, 0, 0, 0], 4, 1)?[0]
        } else {
            0
        };
        let pg = if vx_ptr == 0 {
            pgqual_open(self.cx, ql, bq.in_ptr, ptr::null_mut())?
        } else {
            ptr::null_mut()
        };
        let _ = pg_list_op(9, [ql, 0, 0, 0, 0, 0])?;
        if slot < 0 {
            return Err(SiftError::InvalidParam {
                msg: "the scan decodes the column of a calendar step".into(),
            });
        }
        bq.steps.push(RustBqStep {
            vx_ptr,
            pg,
            slot,
            step_ptr,
        });
        Ok(())
    }
    fn bq_machine_eligible(&self, clause: u64) -> Result<bool, SiftError> {
        bq_machine_eligible(clause)
    }
    fn bq_machine_runs_one(&self, clause: u64) -> Result<bool, SiftError> {
        // SAFETY: `self.bq` is valid during `bq_open`.
        bq_machine_runs(unsafe { (*self.bq).in_ptr }, clause)
    }
    fn bq_machine_open_slice(&self, clauses: &[u64]) -> Result<bool, SiftError> {
        // SAFETY: `self.bq` is valid during `bq_open`.
        let bq = unsafe { &mut *self.bq };
        let trial = s1_exec_q(
            1,
            self.cx,
            c"sift batch qual program".as_ptr() as usize as u64,
            0,
            0,
            6,
        )?[0];
        let ql = pg_list(clauses)?;
        let vx = s1_ast_6(30, [trial, ql, bq.in_ptr, 0, 0, 0], 4, 1)?[0];
        if vx != 0 {
            bq.vx_ptr = vx;
            bq.has_vx = true;
            Ok(true)
        } else {
            let _ = s1_exec_q(1, trial, 0, 0, 0, 3)?;
            Ok(false)
        }
    }
    fn bq_machine_probe_slice(&self, clauses: &[u64]) -> Result<bool, SiftError> {
        // SAFETY: `self.bq` is valid during `bq_open`.
        let in_ptr = unsafe { (*self.bq).in_ptr };
        let tr = s1_exec_q(
            1,
            self.cx,
            c"sift batch qual probe".as_ptr() as usize as u64,
            0,
            0,
            6,
        )?[0];
        let ok = s1_ast_q(30, tr, pg_list(clauses)?, in_ptr, 0, 4)?[0] != 0;
        let _ = s1_exec_q(1, tr, 0, 0, 0, 3)?;
        Ok(ok)
    }
    fn bq_finish_open(&self, pg: &[u64], needs_exec: &[u64]) -> Result<(), SiftError> {
        // SAFETY: `self.bq` is valid during `bq_open`.
        let bq = unsafe { &mut *self.bq };
        if !pg.is_empty() {
            bq.pg = pgqual_open(self.cx, pg_list(pg)?, bq.in_ptr, ptr::null_mut())?;
        }
        if !needs_exec.is_empty() {
            if self.prepared.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "missing prepared batch quals needing executor".into(),
                });
            }
            bq.pgx = pgqual_open(self.cx, pg_list(needs_exec)?, bq.in_ptr, self.prepared)?;
        }
        Ok(())
    }
    fn eval_const_nulltest(&self, nt: u64) -> Result<Option<bool>, SiftError> {
        eval_null_test(nt, 0)
    }
    fn bq_index_lookup(
        &self,
        varattno: i16,
        opno: u32,
    ) -> Result<Option<(i16, u32, i32, bool)>, SiftError> {
        let hdr = s1_ast_6(30, [self.index, 0, 0, 0, 0, 0], 10, -1)?;
        if hdr[0] == 0 {
            return Ok(None);
        }
        let nkeys = hdr[1] as usize;
        let amsa = hdr[2] != 0;
        // SAFETY: `indkey.values` has `nkeys` `AttrNumber` entries.
        let keys = unsafe { crate::guard::opt_slice(hdr[0] as usize as *const i16, nkeys) };
        for (i, &katt) in keys.iter().enumerate() {
            if katt == varattno {
                let p = s1_ast_6(30, [self.index, u64::from(opno), 0, 0, 0, 0], 10, i as i64)?[0];
                return Ok(Some((
                    (i + 1) as i16,
                    (p >> 32) as u32,
                    (p & 0xffff) as i16 as i32,
                    amsa,
                )));
            }
        }
        Ok(None)
    }
    fn promote_op_ok(&self, strat: i32, ct: u32, cls: i32, teq: bool) -> bool {
        sift_rs_qual_promote_op_ok(strat, ct, cls as u32, teq)
    }
    fn promote_saop_ok(
        &self,
        use_or: bool,
        amsearcharray: bool,
        ct: u32,
        et: u32,
        cls: i32,
        strat: i32,
        teq: bool,
    ) -> bool {
        sift_rs_qual_promote_saop_ok(use_or, amsearcharray, ct, et, cls as u32, strat, teq)
    }
    fn build_promoted_op(
        &self,
        op: u64,
        opno: u32,
        var: u64,
        att: i16,
        rhs: u64,
    ) -> Result<u64, SiftError> {
        Ok(s1_ast_6(
            30,
            [op, u64::from(opno), var, rhs, 0, 0],
            11,
            i64::from(att),
        )?[0])
    }
    fn build_promoted_saop(&self, sa: u64, var: u64, att: i16, rhs: u64) -> Result<u64, SiftError> {
        Ok(s1_ast_6(30, [sa, 0, var, rhs, 0, 0], 12, i64::from(att))?[0])
    }
    fn try_spec_install_iq(&self, iq: u64) -> Result<bool, SiftError> {
        // SAFETY: `self.spec` is valid during `specialize_optional`.
        let spec = unsafe { &mut *self.spec };
        if !spec.ext.is_null() {
            // SAFETY: `spec.ext` is valid.
            let ext = unsafe { &mut *spec.ext };
            if ext.unnest {
                if !self.allow_ext_where {
                    return Ok(false);
                }
                let ql = pg_list_op(5, [iq, 0, 0, 0, 0, 0])?;
                let mut sc: crate::agg_core::exec::filter_eval::CSiftClause =
                    // SAFETY: zero-init.
                    unsafe { core::mem::zeroed() };
                let cur_cx = s1_exec_q(1, 0, 0, 0, 0, 11)?[0];
                let mut fio = S1Io {
                    a: [
                        cur_cx,
                        ql,
                        self.spec as usize as u64,
                        (&mut sc as *mut _) as usize as u64,
                        0,
                        0,
                    ],
                    i: [0; 4],
                    f: [0.0; 4],
                    out: [0; 4],
                };
                crate::agg::plan::qual::clause::dispatch(1, &mut fio)?;
                if fio.out[0] == 0 {
                    return Ok(false);
                }
                let cp = pg_list_op(7, [ext.r#where as usize as u64, 0, 0, 0, 0, 0])?;
                ext.r#where = pg_list_op(3, [cp, iq, 0, 0, 0, 0])? as usize as *mut c_void;
                return Ok(true);
            }
        }
        let cp = pg_list_op(7, [spec.indexqual as usize as u64, 0, 0, 0, 0, 0])?;
        spec.indexqual = pg_list_op(3, [cp, iq, 0, 0, 0, 0])? as usize as *mut c_void;
        Ok(true)
    }
    fn split_check_clause(&self, clause: u64) -> Result<i32, SiftError> {
        let is_txt = sq_text_clause(clause, self.relid)?;
        if !is_txt {
            let ql = pg_list_op(5, [clause, 0, 0, 0, 0, 0])?;
            if s1_ast_6(
                30,
                [self.cx, ql, self.split_in, self.params, self.relid, 0],
                4,
                2,
            )?[0]
                != 0
            {
                return Ok(1);
            }
        }
        if is_txt {
            let batch = pg_op(4, clause, 0, 0)?;
            let _ = s1_ast_6(30, [batch, self.relid, SIFT_AGG_BQ_RELID, 0, 0, 0], 18, 0)?;
            if self.root == 0 || bq_plan_ok(self.root, self.split_in, batch)? {
                let _ = s1_ast_6(30, [self.split_out, batch, 0, 0, 0, 0], 19, 0)?;
                return Ok(2);
            }
        }
        Ok(0)
    }
    fn split_add_text_and_compile(
        &self,
        machine: &[u64],
        _texts: &[u64],
    ) -> Result<bool, SiftError> {
        let ml = pg_list(machine)?;
        Ok(s1_ast_6(
            30,
            [
                self.cx,
                ml,
                self.split_in,
                self.params,
                self.relid,
                self.split_out,
            ],
            4,
            3,
        )?[0]
            != 0)
    }
}

fn vexpr_filter_call(
    ctx: u64,
    vx_ptr: u64,
    cols: &[CSiftVec],
    in_mask: &[u64; SIFT_VEC_WORDS],
    out_mask: &mut [u64; SIFT_VEC_WORDS],
    n_raw: u16,
) -> Result<u16, SiftError> {
    Ok(s1_ast_6(
        30,
        [
            ctx,
            vx_ptr,
            cols.as_ptr() as usize as u64,
            in_mask.as_ptr() as usize as u64,
            out_mask.as_mut_ptr() as usize as u64,
            u64::from(n_raw),
        ],
        23,
        0,
    )?[0] as u16)
}

pub(crate) fn bq_open(
    cx: u64,
    quals: u64,
    in_ptr: u64,
    col_fn: u64,
    arg: u64,
    prepared: *mut CSiftAggPgExpr,
    ordered: bool,
) -> Result<*mut RustBq, SiftError> {
    let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
    let in_copy = s1_exec_q(1, cx, size_of::<CSiftAggInput>() as u64, 0, 0, 0)?[0];
    // SAFETY: `in_ptr` is valid `CSiftAggInput` and `in_copy` is freshly allocated for it.
    unsafe {
        *(in_copy as usize as *mut CSiftAggInput) = *(in_ptr as usize as *const CSiftAggInput)
    };
    let bq_raw = Box::into_raw(Box::new(RustBq {
        vx_ptr: 0,
        has_vx: false,
        steps: Vec::new(),
        pg: ptr::null_mut(),
        pgx: ptr::null_mut(),
        texts: Vec::new(),
        first_unsafe: 0,
        end_unsafe: 0,
        vexpr_ctx: 0,
        in_ptr: in_copy,
        src: Vec::new(),
        col: Vec::new(),
        narrow: Vec::new(),
    }));
    let host = S1QualPipeHost {
        cx,
        bq: bq_raw,
        prepared,
        index: 0,
        spec: ptr::null_mut(),
        allow_ext_where: false,
        root: 0,
        relid: 0,
        params: 0,
        split_in: 0,
        split_out: 0,
    };
    run_bq_open(&host, quals, ordered)?;
    // SAFETY: `bq_raw` is valid.
    let bq = unsafe { &mut *bq_raw };
    bq.vexpr_ctx = s1_ast_q(30, cx, 0, 0, 0, 20)?[0];
    // SAFETY: `in_copy` is a valid `CSiftAggInput`.
    let inp_ref = unsafe { &*(in_copy as usize as *const CSiftAggInput) };
    let ncols = inp_ref.ncols as usize;
    bq.src.resize(ncols, ptr::null());
    // SAFETY: zero-init `CSiftVec` array.
    bq.col.resize(ncols, unsafe { core::mem::zeroed() });
    bq.narrow.resize(ncols, ptr::null_mut());
    for i in 0..ncols {
        let ci = s1_ast_6(30, [in_copy, i as u64, col_fn, arg, 0, 0], 21, 0)?;
        if ci[0] == 0 {
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            return Err(SiftError::InvalidParam {
                msg: "the scan decodes the columns of its batch quals".into(),
            });
        }
        bq.src[i] = ci[0] as usize as *const CSiftVec;
        if inp_ref.col[i].r#type == SVEC_I32 {
            let bytes = (SIFT_VEC_LEN * size_of::<i32>() + SIFT_VEC_PAD) as u64;
            bq.narrow[i] = s1_exec_6(1, [cx, bytes, SIFT_VEC_ALIGN as u64, 0, 0, 0], 10, 0)?[0]
                as usize as *mut i32;
        }
    }
    crate::agg::plan::qual::batch::register_owned_drop(
        cx,
        old,
        bq_raw as usize as u64,
        drop_bq as *const () as usize as u64,
    )?;
    Ok(bq_raw)
}

pub(crate) fn bq_filter(bq_ptr: *mut RustBq, bs_ptr: *mut CSiftBatchSel) -> Result<(), SiftError> {
    // SAFETY: valid `bq_ptr` and `bs_ptr`.
    let (bq, bs) = unsafe { (&mut *bq_ptr, &mut *bs_ptr) };
    if bs.n_active == 0 {
        return Ok(());
    }
    if bq.has_vx {
        let mut out = [0u64; SIFT_VEC_WORDS];
        // SAFETY: `bq.in_ptr` is a valid `CSiftAggInput`.
        let inp_ref = unsafe { &*(bq.in_ptr as usize as *const CSiftAggInput) };
        for i in 0..bq.src.len() {
            // SAFETY: `bq.src[i]` is valid for this batch.
            let sv = unsafe { &*bq.src[i] };
            let ctype = inp_ref.col[i].r#type;
            let cscale = inp_ref.col[i].scale;
            bq.col[i] = *sv;
            if sv.r#type != SVEC_DICT32 {
                bq.col[i].r#type = ctype;
            }
            bq.col[i].scale = cscale;
            if ctype == SVEC_I32 && sv.r#type != SVEC_I32 {
                let n = usize::from(bs.n_raw);
                if n > 0 {
                    // SAFETY: `sv.data` holds `n` `i64`s and `bq.narrow[i]` holds `n` `i32`s.
                    let (src_s, dst_s) = unsafe {
                        (
                            slice::from_raw_parts(sv.data.cast::<i64>(), n),
                            slice::from_raw_parts_mut(bq.narrow[i], n),
                        )
                    };
                    qual_narrow_i64_to_i32(src_s, dst_s);
                }
                bq.col[i].data = bq.narrow[i].cast::<c_void>();
            }
        }
        let left = vexpr_filter_call(
            bq.vexpr_ctx,
            bq.vx_ptr,
            &bq.col,
            &bs.mask,
            &mut out,
            bs.n_raw,
        )?;
        let words = usize::from(bs.n_raw).div_ceil(64);
        bs.mask[..words].copy_from_slice(&out[..words]);
        finish_batch_sel(bs, left);
    }
    for st in &bq.steps {
        if bs.n_active == 0 {
            break;
        }
        // SAFETY: zero-init `CSiftBatchSel`.
        let mut heads: CSiftBatchSel = unsafe { core::mem::zeroed() };
        let mut head_of = [0u16; SIFT_VEC_LEN];
        let mut pass = [0u64; SIFT_VEC_WORDS];
        let _ = s1_exec_6(
            5,
            [
                st.step_ptr,
                bq.src[st.slot as usize] as usize as u64,
                (bs as *const CSiftBatchSel) as usize as u64,
                (&mut heads.mask as *mut _) as usize as u64,
                head_of.as_mut_ptr() as usize as u64,
                0,
            ],
            5,
            0,
        )?;
        heads.n_raw = bs.n_raw;
        let nw = usize::from(bs.n_raw).div_ceil(64);
        heads.n_active = heads.mask[..nw].iter().map(|w| w.count_ones() as u16).sum();
        heads.all_active = heads.n_active == heads.n_raw;
        if !st.pg.is_null() {
            pgqual_filter(st.pg, &mut heads, bq.src.as_ptr())?;
            pass = heads.mask;
        } else {
            let sl = st.slot as usize;
            // SAFETY: `bq.in_ptr` and `bq.src[sl]` are valid.
            let ctype = unsafe { (*(bq.in_ptr as usize as *const CSiftAggInput)).col[sl].r#type };
            // SAFETY: `bq.src[sl]` is valid.
            bq.col[sl] = unsafe { *bq.src[sl] };
            bq.col[sl].r#type = ctype;
            let _ = vexpr_filter_call(
                bq.vexpr_ctx,
                st.vx_ptr,
                &bq.col,
                &heads.mask,
                &mut pass,
                bs.n_raw,
            )?;
        }
        let n = usize::from(bs.n_raw);
        let left = if n == 0 {
            0
        } else {
            bq_propagate_step_mask(&mut bs.mask, bs.n_raw, &head_of[..n], &pass[..nw])
        };
        finish_batch_sel(bs, left);
    }
    for t in &bq.texts {
        if bs.n_active == 0 {
            break;
        }
        // SAFETY: `t.q_ptr` and `bq.src[t.slot]` are valid.
        unsafe {
            apply_bq_text_qual(
                t.q_ptr as usize as *const c_void,
                &*bq.src[t.slot as usize],
                bs,
            )
        };
    }
    if !bq.pg.is_null() {
        pgqual_filter(bq.pg, bs, bq.src.as_ptr())?;
    }
    if !bq.pgx.is_null() {
        pgqual_filter(bq.pgx, bs, bq.src.as_ptr())?;
    }
    Ok(())
}
