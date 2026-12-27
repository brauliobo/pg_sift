//! Direct Rust implementations replacing `src/host_pg/agg_exec_pipe.c`:
//! `sift_agg_key_expr_{new,reset}`, `sift_agg_key_takes_nan`, `sift_agg_pipe_new`,
//! `sift_agg_pipe_clone`, `sift_agg_pipe_semi`, `sift_agg_pipe_eval_expr`,
//! `sift_agg_pipe_run`, `sift_agg_pipe_unmatched`, `sift_agg_pipe_finish`,
//! plus `pg_check_filter_raises_rs` and `pg_reach_groups_rs` called by `pipe_ffi`.

use crate::abi::handles::sift_cb_pipe_invoke_sink;
use crate::host::sift_agg_result_vec_type;
use crate::host::sift_agg_type_native;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::{SVEC_DATUM, SVEC_I64};
use sift_abi::pg::NUMERICOID;
use sift_agg_vexpr::pipe_ops::{
    PIPE_MAX_DIMS, PIPE_SERIES_DIM, compute_resid_below, compute_slot_layout, mask_any_active,
    pay_vec_type, semi_pass_dim,
};
use sift_host::SiftError;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::abi::pg_leaves::check_interrupts;
use crate::abi::spec::{
    CSiftAggPipe, CSiftAggPipeBatch, CSiftAggPipeGate, CSiftAggSpec, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS,
};
use crate::abi::vec::CSiftBatchSel;
use crate::filter::eval::{sift_clause_eval, sift_clause_pred_reach};
use crate::guard::host_try;
use crate::host::sift_rs_pipe_run_pure;
use crate::host::{pipe_is_pure, sift_agg_vec_fclause};
use crate::host::{pipe_run_host, pipe_run_host_finish, pipe_run_host_unmatched};
use crate::host::{sift_series_expand, sift_series_in};
use crate::pipe::payload::sift_agg_pipe_pairs_of;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan_join_series::CSiftSeriesIn;
use crate::shared::plan_node_pipe::CPipePgArgs;
use sift_planner::join_exec::CSiftSeriesCursor;

use super::direct;
use crate::common::{pg_alloc_in, pg_base_type, pg_list_len, pg_list_nth, pg_run_void};
use crate::pg::externs::sift_host_pg_mcxt_delete;

const SIFT_AGG_JOINED_DIM: usize = SIFT_STAR_MAX_DIMS;
use crate::abi::spec::SIFT_AGG_MAX_FCOLS;

#[repr(transparent)]
struct SyncGate(CSiftAggPipeGate);

// SAFETY: `NO_GATE` is immutable and all pointers inside it are null.
unsafe impl Sync for SyncGate {}

/// Immutable default gate (all null/false), matching `static const SiftAggPipeGate no_gate = {0}`.
static NO_GATE: SyncGate = SyncGate(CSiftAggPipeGate {
    reach: ptr::null(),
    reach_arg: ptr::null_mut(),
    raise: ptr::null(),
    raise_jexpr: ptr::null(),
    raise_arg: ptr::null(),
    key_col: [0; SIFT_STAR_MAX_DIMS],
    raise_groups: false,
    groups_col: 0,
    filter_col: ptr::null(),
    first: [0; 1 + SIFT_STAR_MAX_DIMS],
    first_col: [0; 1 + SIFT_STAR_MAX_DIMS],
    late_row: ptr::null_mut(),
    exists_err: ptr::null_mut(),
    exists_stage: 0,
    joined_off: ptr::null(),
    derive_on: ptr::null(),
});

#[repr(C)]
struct PipeSeriesCur {
    r#in: CSiftSeriesIn,
    cur: CSiftSeriesCursor,
    nb: *mut CSiftAggPipeBatch,
}

const _: () = assert!(core::mem::size_of::<PipeSeriesCur>() <= 16 * 8);

/// Direct Rust handler replacing C `sift_agg_pipe_pg_host` for `the planner's pipe host`.
///
/// # Safety
/// `a` and `a.pipe` must be valid.
pub unsafe fn pipe_pg_host_rs(op: u32, a: &mut CPipePgArgs) -> Result<(), SiftError> {
    let p = a.pipe.cast::<CSiftAggPipe>();
    // SAFETY: `p` is a valid `CSiftAggPipe`.
    unsafe {
        match op {
            1 => {
                let pr = &mut *p;
                let xs = &(*(*pr.spec).ext).series;
                let b = a.ptr_a.cast::<CSiftAggPipeBatch>();
                let sc = &mut *a.ptr_b.cast::<PipeSeriesCur>();
                if pr.series_b.is_null() {
                    pr.series_b = crate::pipe::payload::batch_new(p, 0)?;
                }
                sc.nb = pr.series_b;
                sc.cur = core::mem::zeroed();
                sc.r#in = sift_series_in(xs.r#type, xs.step, xs.left);
                sc.r#in.lo = direct::key_expr_derive(p, pr.series_lo, b, (*b).bs)?;
                sc.r#in.hi = direct::key_expr_derive(p, pr.series_hi, b, (*b).bs)?;
                sc.r#in.active = (*(*b).bs).mask.as_ptr();
                sc.r#in.n = (*(*b).bs).n_raw;
                Ok(())
            }
            2 => {
                let pr = &mut *p;
                let b = a.ptr_a.cast::<CSiftAggPipeBatch>();
                let sc = &mut *a.ptr_b.cast::<PipeSeriesCur>();
                let s = pr.pay_slot[PIPE_SERIES_DIM] as usize;
                let nb = &mut *sc.nb;
                let valid_ptr = nb.valid.add(s * VEC_WORDS);
                let m = sift_series_expand(
                    &sc.r#in,
                    &mut sc.cur,
                    pr.series_row,
                    (*nb.data.add(s)).cast::<i64>(),
                    valid_ptr,
                    VEC_LEN as u32,
                );
                a.ptr_c = ptr::null_mut();
                if m > 0 {
                    check_interrupts()?;
                    sift_agg_pipe_pairs_of(p, sc.nb, b, pr.nfact, pr.series_row, m);
                    *nb.vec.add(s) = CSiftVec {
                        data: (*nb.data.add(s)).cast::<c_void>(),
                        valid: valid_ptr,
                        nan: ptr::null_mut(),
                        sel: ptr::null_mut(),
                        dict: ptr::null(),
                        len: m as u16,
                        dense: true,
                        all_valid: false,
                        r#type: SVEC_I64,
                        scale: 0,
                        typid: 0,
                        typlen: 0,
                        typbyval: false,
                    };
                    a.ptr_c = sc.nb.cast::<c_void>();
                }
                Ok(())
            }
            3 | 4 => {
                let b = a.ptr_a.cast::<CSiftAggPipeBatch>();
                let mut reach: CSiftBatchSel = core::mem::zeroed();
                let target = if op == 3 && a.flag_a {
                    reach.mask = (*(*b).bs).mask;
                    reach.n_raw = (*(*b).bs).n_raw;
                    &raw mut reach
                } else {
                    (*b).bs
                };
                direct::resid_filter(p, b, target, a.i32_a, a.i32_b, op == 3)?;
                let (act, all) =
                    sift_agg_vexpr::pipe_ops::count_active(&(*target).mask, (*target).n_raw);
                (*target).n_active = act;
                (*target).all_active = all;
                (*target).has_sel = false;
                a.u32_a = u32::from(act);
                Ok(())
            }
            5..=8 => direct::gate_op(p, a.ptr_a, a.i32_a, op - 4),
            9 => pg_check_filter_raises_rs(p, a.ptr_a.cast::<CSiftAggPipeBatch>()),
            10 => pg_reach_groups_rs(p, a.ptr_a.cast::<CSiftAggPipeBatch>(), a.flag_a),
            11 => {
                let b = a.ptr_b.cast::<CSiftAggPipeBatch>();
                a.ptr_c = direct::key_expr_derive(p, a.ptr_a, b, (*b).bs)?.cast::<c_void>();
                Ok(())
            }
            12 => direct::resid_free(p),
            _ => Ok(()),
        }
    }
}

#[inline]
unsafe fn spec_nvec(spec: &CSiftAggSpec) -> usize {
    let mut n = 2 * spec.naggs.max(0) as usize;
    let naggs = spec.naggs.max(0) as usize;
    for i in 0..naggs {
        // SAFETY: `spec.agg` covers `naggs` entries.
        n += unsafe { (*spec.agg.add(i)).nxcols.max(0) as usize };
    }
    n + spec.nfcols.max(0) as usize
}

#[inline]
unsafe fn spec_fvec(spec: &CSiftAggSpec) -> usize {
    unsafe { spec_nvec(spec) - spec.nfcols.max(0) as usize }
}

#[inline]
pub unsafe fn bind_batch_vecs(p: &mut CSiftAggPipe, b: &mut CSiftAggPipeBatch) {
    // SAFETY: `p.spec` is valid.
    let sp = unsafe { &*p.spec };
    let nkeys = sp.nkeys.max(0) as usize;
    for i in 0..nkeys {
        // SAFETY: `keyvec`, `key_slot`, and `b.vec` are sized to spec.
        unsafe {
            *p.keyvec.add(i) = b.vec.add(*p.key_slot.add(i) as usize);
        }
    }
    let nvec = unsafe { spec_nvec(sp) };
    for j in 0..nvec {
        // SAFETY: `argvec`, `arg_slot`, and `b.vec` are sized to spec.
        unsafe {
            let sl = *p.arg_slot.add(j);
            *p.argvec.add(j) = if sl < 0 {
                ptr::null_mut()
            } else {
                b.vec.add(sl as usize)
            };
        }
    }
}

/// Pure compute-thread sink call (`sift_agg_pipe_call_sink`), invoked directly by `pipe_ffi`.
///
/// # Safety
/// `p` and `b` must be valid.
pub unsafe fn pipe_call_sink_rs(p: *mut CSiftAggPipe, b: *mut CSiftAggPipeBatch) {
    // SAFETY: `p` and `b` are valid; `p.sink` is a pure C callback.
    unsafe {
        let pr = &mut *p;
        let br = &mut *b;
        bind_batch_vecs(pr, br);
        sift_cb_pipe_invoke_sink(pr.sink, pr.sink_arg, br.bs, pr.keyvec, pr.argvec);
        pr.rows_out += u64::from((*br.bs).n_active);
    }
}

unsafe fn init_null_joined_vec(
    p: &CSiftAggPipe,
    b: &mut CSiftAggPipeBatch,
    bs: &CSiftBatchSel,
    j: usize,
    s: usize,
) -> Result<(), SiftError> {
    let restype = unsafe { direct::key_expr_restype(*p.joined.add(j)) };
    // SAFETY: `b.valid` and `b.vec` are allocated for `p.nslots`.
    unsafe {
        let valid_ptr = b.valid.add(s * VEC_WORDS);
        ptr::write_bytes(valid_ptr, 0, VEC_WORDS);
        *b.vec.add(s) = CSiftVec {
            data: (*b.data.add(s)).cast::<c_void>(),
            valid: valid_ptr,
            nan: ptr::null_mut(),
            sel: ptr::null_mut(),
            dict: ptr::null(),
            len: bs.n_raw,
            dense: true,
            all_valid: false,
            r#type: *p.r#type.add(s),
            scale: 0,
            typid: restype,
            typlen: *p.typlen.add(s),
            typbyval: *p.typbyval.add(s),
        };
    }
    Ok(())
}

/// Checks FILTER clause raising expressions on active rows (`pg_check_filter_raises`).
///
/// # Safety
/// `p` and `b` must be valid.
pub unsafe fn pg_check_filter_raises_rs(
    p: *mut CSiftAggPipe,
    b: *mut CSiftAggPipeBatch,
) -> Result<(), SiftError> {
    // SAFETY: `p`, `p.spec`, `p.gate`, `b`, and `b.bs` are valid.
    unsafe {
        let pr = &mut *p;
        let br = &mut *b;
        let sp = &*pr.spec;
        if sp.nfilters == 0 {
            return Ok(());
        }
        let clauses = direct::clause_bind_all(p)?;

        if clauses.is_null() {
            return Ok(());
        }
        let gate = &*pr.gate;
        let njoined = pr.njoined.max(0) as usize;
        for j in 0..njoined {
            let off = !gate.joined_off.is_null() && *gate.joined_off.add(j);
            if !off {
                let dst_slot = pr.pay_slot[SIFT_AGG_JOINED_DIM] as usize + j;
                *br.vec.add(dst_slot) = *direct::key_expr_derive(p, *pr.joined.add(j), b, br.bs)?;
            }
        }
        let fvec = spec_fvec(sp);
        let nfcols = (sp.nfcols.max(0) as usize).min(SIFT_AGG_MAX_FCOLS);
        let mut fvecs = [ptr::null_mut::<CSiftVec>(); SIFT_AGG_MAX_FCOLS];
        for (i, fv) in fvecs.iter_mut().enumerate().take(nfcols) {
            let sl = *pr.arg_slot.add(fvec + i);
            *fv = if sl >= 0 {
                br.vec.add(sl as usize)
            } else {
                ptr::null_mut()
            };
        }
        let bs = &*br.bs;
        let mut bits = [0u64; VEC_WORDS];
        for f in 0..(sp.nfilters.max(0) as usize) {
            let cl = &*clauses.add(f);
            for idx in 0..(cl.npred.max(0) as usize) {
                let vec_i = cl.pred[idx].vec;
                let col = if vec_i >= 0 && (vec_i as usize) < nfcols {
                    *gate.filter_col.add(fvec + vec_i as usize)
                } else {
                    -1
                };
                if col < 0 {
                    continue;
                }
                sift_clause_pred_reach(
                    cl,
                    idx as c_int,
                    fvecs.as_ptr(),
                    u32::from(bs.n_raw),
                    bs.mask.as_ptr(),
                    bits.as_mut_ptr(),
                );
                if mask_any_active(&bits, &bs.mask, bs.n_raw) {
                    direct::gate_op(p, ptr::null_mut(), col, 1)?;
                }
            }
            for v in 0..fvec {
                if sift_agg_vec_fclause(pr.spec, v as c_int) == (f as c_int + 1)
                    && *gate.filter_col.add(v) >= 0
                {
                    bits = [0u64; VEC_WORDS];
                    sift_clause_eval(
                        cl,
                        fvecs.as_ptr(),
                        u32::from(bs.n_raw),
                        bs.mask.as_ptr(),
                        bits.as_mut_ptr(),
                    );
                    if mask_any_active(&bits, &bs.mask, bs.n_raw) {
                        direct::gate_op(p, ptr::null_mut(), *gate.filter_col.add(v), 1)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Evaluates joined expressions (rowwise or batchwise) and dispatches to reach/sink/group
/// (`pg_reach_groups`).
///
/// # Safety
/// `p` and `b` must be valid.
pub unsafe fn pg_reach_groups_rs(
    p: *mut CSiftAggPipe,
    b: *mut CSiftAggPipeBatch,
    rowwise: bool,
) -> Result<(), SiftError> {
    // SAFETY: `p`, `b`, and `b.bs` are valid.
    unsafe {
        let pr = &mut *p;
        let br = &mut *b;
        let bs = &*br.bs;
        let gate = &*pr.gate;
        let njoined = pr.njoined.max(0) as usize;
        let jbase = pr.pay_slot[SIFT_AGG_JOINED_DIM] as usize;
        if rowwise {
            for j in 0..njoined {
                let s = jbase + j;
                let off = !gate.joined_off.is_null() && *gate.joined_off.add(j);
                if off {
                    init_null_joined_vec(pr, br, bs, j, s)?;
                    *pr.joined_valid.add(j) = false;
                } else {
                    direct::derive_row_begin(*pr.joined.add(j))?;
                    *pr.joined_valid.add(j) = bs.all_active;
                }
            }
            let nw = usize::from(bs.n_raw).div_ceil(64);
            for w in 0..nw {
                let mut bits = bs.mask[w];
                while bits != 0 {
                    let r = (w * 64 + bits.trailing_zeros() as usize) as u16;
                    bits &= bits - 1;
                    for j in 0..njoined {
                        let off = !gate.joined_off.is_null() && *gate.joined_off.add(j);
                        if off {
                            continue;
                        }
                        direct::derive_row_step(
                            p,
                            *pr.joined.add(j),
                            b,
                            pr.joined_valid.add(j),
                            r,
                        )?;
                    }
                }
            }
            for j in 0..njoined {
                let off = !gate.joined_off.is_null() && *gate.joined_off.add(j);
                if !off {
                    let derived =
                        direct::derive_row_end(*pr.joined.add(j), br.bs, *pr.joined_valid.add(j))?;
                    *br.vec.add(jbase + j) = *derived;
                }
            }
        } else {
            for j in 0..njoined {
                let s = jbase + j;
                let off = !gate.joined_off.is_null() && *gate.joined_off.add(j);
                if off {
                    init_null_joined_vec(pr, br, bs, j, s)?;
                } else {
                    *br.vec.add(s) = *direct::key_expr_derive(p, *pr.joined.add(j), b, br.bs)?;
                }
            }
        }
        bind_batch_vecs(pr, br);
        direct::reach_sink_group(p, b)?;
        pr.rows_out += u64::from(bs.n_active);
        Ok(())
    }
}

/// Compiles a join key expression (`sift_agg_key_expr_new`).
///
/// # Safety
/// `cx`, `x`, and `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_expr_new(
    cx: *mut c_void,
    ps: *mut c_void,
    x: *const c_void,
    e: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        out = direct::key_expr_new(cx, ps, x.cast(), e)?;
        Ok(())
    });
    out
}

/// Resets cached state of a join key expression (`sift_agg_key_expr_reset`).
///
/// # Safety
/// `ke` must be null or valid.
pub unsafe fn sift_agg_key_expr_reset(ke: *mut c_void) {
    if ke.is_null() {
        return;
    }
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe { direct::key_expr_reset(ke) });
}

/// Returns whether group key `i` accepts NaN (`sift_agg_key_takes_nan`).
///
/// # Safety
/// `spec` must be valid and `i < spec.nkeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_takes_nan(spec: *const CSiftAggSpec, i: c_int) -> bool {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    if sp.rows {
        return true;
    }
    let typid = unsafe { (*sp.key.add(i as usize)).typid };
    let mut base = 0u32;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        base = pg_base_type(typid)?;
        Ok(())
    });
    base == NUMERICOID
}

/// Allocates and initializes a `CSiftAggPipe` (`sift_agg_pipe_new` inner).
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn pipe_new_inner(
    cx: *mut c_void,
    spec: *const CSiftAggSpec,
    group: *mut c_void,
    rows: *mut c_void,
    nfact: c_int,
    ftype: *const u32,
) -> Result<*mut CSiftAggPipe, SiftError> {
    // SAFETY: allocates all arrays in `cx` via `sift_host_alloc` (`SIFT_HOST_TRY`).
    unsafe {
        let p = pg_alloc_in::<CSiftAggPipe>(cx, 1, 0, true)?;
        let pr = &mut *p;
        let sp = &*spec;
        let x = sp.ext;
        pr.cx = cx.cast();
        pr.spec = spec;
        pr.group = group;
        pr.rows = rows;
        pr.nfact = nfact;
        pr.ndims = if x.is_null() { 0 } else { (*x).ndims };
        pr.njoined = if x.is_null() {
            0
        } else {
            pg_list_len((*x).jexpr.cast())? as c_int
        };
        pr.row_jexpr = !x.is_null() && (*x).jexpr_row;
        let ndims = pr.ndims.max(0) as usize;
        let mut dim_npay = [0i32; SIFT_STAR_MAX_DIMS];
        let mut dim_modes = [0i32; SIFT_STAR_MAX_DIMS];
        for d in 0..ndims {
            dim_npay[d] = (*x).dim[d].npay;
            dim_modes[d] = (*x).dim[d].mode as c_int;
            pr.nparts[d] = 1;
        }
        let has_series = !x.is_null() && (*x).series.lo > 0;
        let layout = compute_slot_layout(
            nfact,
            has_series,
            &dim_npay[..ndims],
            pr.njoined,
            !x.is_null(),
            !x.is_null() && (*x).elem.semi,
            if x.is_null() { pr.ndims } else { (*x).nmain },
        );
        pr.pay_slot = layout.pay_slot;
        pr.nslots = layout.nslots;
        let stop_dim = layout.stop_dim.max(0) as usize;

        let nslots = pr.nslots.max(1) as usize;
        pr.r#type = pg_alloc_in::<u32>(cx, nslots, 0, false)?;
        pr.typlen = pg_alloc_in::<i16>(cx, nslots, 0, true)?;
        pr.typbyval = pg_alloc_in::<bool>(cx, nslots, 0, true)?;
        if nfact > 0 {
            ptr::copy_nonoverlapping(ftype, pr.r#type, nfact as usize);
        }
        if has_series {
            *pr.r#type.add(pr.pay_slot[PIPE_SERIES_DIM] as usize) = SVEC_I64;
            let lo_e = pg_list_nth((*x).kexpr.cast(), ((*x).series.lo - 1) as usize)?;
            let hi_e = pg_list_nth((*x).kexpr.cast(), ((*x).series.hi - 1) as usize)?;
            pr.series_lo = direct::key_expr_new(cx, ptr::null_mut(), x, lo_e)?;
            pr.series_hi = direct::key_expr_new(cx, ptr::null_mut(), x, hi_e)?;
            pr.series_row = pg_alloc_in::<u32>(cx, VEC_LEN, 0, false)?;
        }
        for d in 0..ndims {
            let npay = (*x).dim[d].npay.max(0) as usize;
            for c in 0..npay {
                let typid = (*x).dim[d].ptype[c];
                let s = pr.pay_slot[d] as usize + c;
                let vt = pay_vec_type(
                    sift_agg_type_native(typid),
                    crate::common::agg_class_of_oid(typid) as c_int,
                );
                *pr.r#type.add(s) = vt;
                if vt == SVEC_DATUM {
                    let (length, by_value) = direct::type_layout(typid)?;
                    *pr.typlen.add(s) = length;
                    *pr.typbyval.add(s) = by_value;
                }
            }
        }
        let njoined = pr.njoined.max(0) as usize;
        pr.joined = pg_alloc_in::<*mut c_void>(cx, njoined.max(1), 0, false)?;
        if pr.row_jexpr && njoined > 0 {
            pr.joined_valid = pg_alloc_in::<bool>(cx, njoined, 0, false)?;
        }
        for j in 0..njoined {
            let s = pr.pay_slot[SIFT_AGG_JOINED_DIM] as usize + j;
            let ke = if let Some(joined) = direct::joined_key(sp.exec.cast(), j) {
                joined
            } else {
                let expr = pg_list_nth((*x).jexpr.cast(), j)?;
                direct::key_expr_new(cx, ptr::null_mut(), x, expr)?
            };
            *pr.joined.add(j) = ke;
            let restype = direct::key_expr_restype(ke);

            let vt = if sift_agg_type_native(restype) {
                sift_agg_result_vec_type(restype)
            } else {
                SVEC_DATUM
            };
            *pr.r#type.add(s) = vt;
            if vt == SVEC_DATUM {
                let (length, by_value) = direct::type_layout(restype)?;
                *pr.typlen.add(s) = length;
                *pr.typbyval.add(s) = by_value;
            }
        }
        let nkeys = (sp.nkeys.max(0) as usize).max(1);
        let nvec = spec_nvec(sp).max(1);
        pr.key_slot = pg_alloc_in::<c_int>(cx, nkeys, 0, false)?;
        pr.arg_slot = pg_alloc_in::<c_int>(cx, nvec, 0, false)?;
        pr.keyvec = pg_alloc_in::<*mut CSiftVec>(cx, nkeys, 0, false)?;
        pr.argvec = pg_alloc_in::<*mut CSiftVec>(cx, nvec, 0, false)?;

        let resid = direct::resid_new(cx, x)?;
        pr.resid = resid;

        if !x.is_null() && !(*x).resid.is_null() && stop_dim > 0 {
            let nc = pg_list_len((*x).resid.cast())?;
            let mut cdims = vec![0i32; nc];
            for (ci, slot) in cdims.iter_mut().enumerate().take(nc) {
                let expr = pg_list_nth((*x).resid.cast(), ci)?;
                let dimension = direct::resid_cond_dim(x, expr)?;
                *slot = dimension;
            }
            let sd = stop_dim.min(PIPE_MAX_DIMS);
            let below = compute_resid_below(sd, &dim_modes[..sd], &cdims);
            pr.resid_below[..sd].copy_from_slice(&below[..sd]);
        }
        for d in 0..stop_dim {
            let nk = (*x).dim[d].nkeys.max(0) as usize;
            for k in 0..nk.min(SIFT_STAR_MAX_KEYS) {
                if (*x).dim[d].kx[k] > 0 {
                    let expr = pg_list_nth((*x).kexpr.cast(), ((*x).dim[d].kx[k] - 1) as usize)?;
                    pr.kexpr[d][k] = direct::key_expr_new(cx, ptr::null_mut(), x, expr)?;
                }
            }
        }
        pr.semi_slot = -1;
        pr.pass_dim = stop_dim as c_int;
        pr.gate = &raw const NO_GATE.0;
        pr.r#match = pg_alloc_in::<u32>(cx, VEC_LEN, 0, false)?;
        pr.fact_idx = pg_alloc_in::<u16>(cx, VEC_LEN, 0, false)?;
        pr.dim_row = pg_alloc_in::<u32>(cx, VEC_LEN, 0, false)?;
        Ok(p)
    }
}

/// Allocates and initializes a `SiftAggPipe` (`sift_agg_pipe_new`).
///
/// # Safety
/// All pointers must satisfy `agg/pipe.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_new(
    cx: *mut c_void,
    spec: *const CSiftAggSpec,
    group: *mut c_void,
    rows: *mut c_void,
    nfact: c_int,
    ftype: *const u32,
) -> *mut CSiftAggPipe {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        out = pipe_new_inner(cx, spec, group, rows, nfact, ftype)?;
        Ok(())
    });
    out
}

/// Clones `p` for parallel compute-thread execution (`sift_agg_pipe_clone`).
///
/// # Safety
/// `cx`, `p`, and `sink` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_clone(
    cx: *mut c_void,
    p: *const CSiftAggPipe,
    sink: *const c_void,
    sink_arg: *mut c_void,
) -> *mut CSiftAggPipe {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let pr = &*p;
        let c = pipe_new_inner(
            cx,
            pr.spec,
            ptr::null_mut(),
            ptr::null_mut(),
            pr.nfact,
            pr.r#type,
        )?;
        let cr = &mut *c;
        cr.sink = sink;
        cr.sink_arg = sink_arg;
        cr.dim = pr.dim;
        cr.found = pr.found;
        cr.found_slot = pr.found_slot;
        cr.nparts = pr.nparts;
        cr.part = pr.part;
        cr.fslot = pr.fslot;
        let sp = &*pr.spec;
        let nkeys = (sp.nkeys.max(0) as usize).max(1);
        let nvec = spec_nvec(sp).max(1);
        ptr::copy_nonoverlapping(pr.key_slot, cr.key_slot, nkeys);
        ptr::copy_nonoverlapping(pr.arg_slot, cr.arg_slot, nvec);
        for l in 0..=cr.ndims {
            let _ = crate::abi::handles::sift_agg_pipe_level_of(c, l);
        }
        out = c;
        Ok(())
    });
    out
}

/// Enables semi-join deduplication on `slot` (`sift_agg_pipe_semi`).
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_agg_pipe_semi(p: *mut CSiftAggPipe, slot: c_int) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let pr = &mut *p;
        let sp = &*pr.spec;
        let x = sp.ext;
        let nmain = if x.is_null() { pr.ndims } else { (*x).nmain };
        let last_mode = if nmain > 0 && !x.is_null() {
            Some((*x).dim[(nmain - 1) as usize].mode as c_int)
        } else {
            None
        };
        pr.semi_slot = slot;
        pr.semi_seen = pg_alloc_in::<u64>(pr.cx.cast(), VEC_WORDS, 0, true)?;
        pr.pass_dim = semi_pass_dim(nmain, last_mode, pr.pass_dim);
        Ok(())
    });
}

/// Evaluates a late expression `e` against batch `b` in a temporary context (`sift_agg_pipe_eval_expr`).
///
/// # Safety
/// `p`, `b`, and `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_eval_expr(
    p: *mut CSiftAggPipe,
    b: *mut CSiftAggPipeBatch,
    e: *mut c_void,
) {
    // SAFETY: runs under `pg_rs_call`; deletes `tmp` context on both Ok and Err.
    pg_run_void(|| unsafe {
        let tmp = direct::tmp_mcxt_new()?;

        let eval_res = (|| {
            let ke = direct::key_expr_new(tmp.cast(), ptr::null_mut(), (*(*p).spec).ext, e)?;
            direct::key_expr_derive(p, ke, b, (*b).bs).map(|_| ())
        })();
        let del_res = host_try(|err| sift_host_pg_mcxt_delete(tmp, err));
        eval_res?;
        del_res
    });
}

/// Runs one fact batch through `pipe` (returns `Result` for internal Rust callers).
///
/// # Safety
/// `p`, `fact`, and `bs` must be valid.
pub unsafe fn pipe_run_inner(
    p: *mut CSiftAggPipe,
    fact: *const *mut CSiftVec,
    bs: *mut CSiftBatchSel,
) -> Result<(), SiftError> {
    // SAFETY: `p` is valid.
    let pure = unsafe { pipe_is_pure(&*p, (&raw const NO_GATE.0).cast::<c_void>()) };
    if pure {
        // SAFETY: pure compute path touches zero PG APIs.
        unsafe { sift_rs_pipe_run_pure(p, fact.cast::<c_void>(), bs.cast::<c_void>()) };
        Ok(())
    } else {
        pipe_run_host(p, fact as usize, bs as usize)
    }
}

/// Runs one fact batch through `p` (`sift_agg_pipe_run`).
///
/// # Safety
/// `p`, `fact`, and `bs` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_run(
    p: *mut CSiftAggPipe,
    fact: *const *mut CSiftVec,
    bs: *mut CSiftBatchSel,
) {
    // SAFETY: fast path for pure compute-thread pipes (ZERO `pg_rs_call` / `SiftFfiFrame`!).
    if unsafe { pipe_is_pure(&*p, (&raw const NO_GATE.0).cast::<c_void>()) } {
        unsafe { sift_rs_pipe_run_pure(p, fact.cast::<c_void>(), bs.cast::<c_void>()) };
        return;
    }
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| pipe_run_host(p, fact as usize, bs as usize));
}

/// Emits unmatched rows of right/full dimension `d` (`sift_agg_pipe_unmatched`).
///
/// # Safety
/// `p` and `dim` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_unmatched(
    p: *mut CSiftAggPipe,
    d: c_int,
    dim: *const c_void,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| pipe_run_host_unmatched(p, d.max(0) as usize, dim as usize));
}

/// Finalizes the pipeline (`sift_agg_pipe_finish`).
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_finish(p: *mut CSiftAggPipe) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| pipe_run_host_finish(p));
}
