use crate::abi::spec::{CSiftAggExt, CSiftAggXCmp, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS};
use crate::common::aggk;
use crate::host::sift_unnest_any;
use crate::scan::gather::{sift_gather_width, sift_vec_gather};
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SVEC_F64;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest::test::{
    RowTestsScratch, advance_lookup_on_retry, apply_res_pred_to_keep, bitset_and_range,
    bitset_fill_range, bitset_or_range, build_matched_mask, dim_pay_vec_type_code,
    find_first_pass_or_late_err, init_chunk_mask, rebase_offsets,
};
use sift_vec::{VEC_LEN, VEC_WORDS};
/// C-ABI mirror of `SiftAggStreamIn` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggStreamIn {
    pub lay: *const CSiftArrayLayout,
    pub doc_valid: *const u64,
    pub ev: *const CSiftVec,
}
type EvalStepCb = unsafe fn(
    *mut c_void,
    c_int,
    *const CSiftVec,
    u32,
    u32,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;
type EvalPartCb = unsafe fn(
    *mut c_void,
    c_int,
    c_int,
    *const CSiftVec,
    u32,
    u32,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;
type EvalOrArmCb = unsafe fn(
    *mut c_void,
    c_int,
    c_int,
    *const CSiftVec,
    u32,
    u32,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;
type EvalDimCb = unsafe fn(
    *mut c_void,
    c_int,
    *const CSiftVec,
    *const CSiftVec,
    *const u32,
    u32,
    u32,
    u32,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;
type DimOnPredCb = unsafe fn(
    *mut c_void,
    *const u64,
    *mut *const bool,
    *mut *const usize,
    *mut SiftErrBuf,
) -> SiftStatus;
pub fn sift_rs_un_row_tests_buf_new() -> *mut c_void {
    Box::into_raw(Box::new(RowTestsScratch::new())).cast()
}
pub unsafe extern "C" fn sift_rs_un_row_tests_buf_drop(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RowTestsScratch>()) };
}
#[derive(Debug)]
pub struct SiftRsUnElemEvalChunksArgs<'a0> {
    pub nsteps: c_int,
    pub ev: *const CSiftVec,
    pub lo: u32,
    pub hi: u32,
    pub active: *const u64,
    pub keep: *mut u64,
    pub cb_ctx: *mut c_void,
    pub step_cb: EvalStepCb,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_elem_eval_chunks(
    SiftRsUnElemEvalChunksArgs {
        nsteps,
        ev,
        lo,
        hi,
        active,
        keep,
        cb_ctx,
        step_cb,
        err,
    }: SiftRsUnElemEvalChunksArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                if lo >= hi || keep.is_null() {
                    return Ok(());
                }
                let total_words = (hi as usize).div_ceil(64);
                let (act_opt, keep_s) = (
                    if active.is_null() {
                        None
                    } else {
                        Some(crate::guard::opt_slice(active, total_words))
                    },
                    crate::guard::opt_slice_mut(keep, total_words),
                );
                for at in (lo - (lo % 64)..hi).step_by(VEC_LEN) {
                    let mut chunk = [0u64; VEC_WORDS];
                    let (cnt, words) = init_chunk_mask(lo, hi, at, act_opt, &mut chunk);
                    for k in 0..nsteps {
                        crate::guard::call_host(|eb| {
                            step_cb(cb_ctx, k, ev, at, cnt, chunk.as_mut_ptr(), eb)
                        })?;
                    }
                    let base_w = (at / 64) as usize;
                    keep_s[base_w..base_w + (words as usize)]
                        .copy_from_slice(&chunk[..words as usize]);
                }
                Ok(())
            })(),
            err,
        )
    }
}
unsafe fn eval_cmp_rows(
    buf: &mut RowTestsScratch,
    cmp: &CSiftAggXCmp,
    e: *const CSiftVec,
    outer: *const CSiftVec,
    idx: *const u32,
    lo: u32,
    hi: u32,
    out: &mut [u64],
) {
    unsafe {
        let ev = &*e;
        let kern = aggk();
        for at in (lo - (lo % 64)..hi).step_by(VEC_LEN) {
            let cnt = (VEC_LEN as u32).min(hi - at);
            let a = ev.data.cast::<u8>().add((at as usize) * 8);
            let mut g = CSiftVec::default();
            let idx_ptr = if idx.is_null() {
                buf.zero.as_ptr()
            } else {
                idx.add(at as usize)
            };
            sift_vec_gather(
                &mut g,
                buf.gvalid.as_mut_ptr(),
                buf.gdata.as_mut_ptr().cast(),
                outer,
                idx_ptr,
                cnt,
            );
            let mut bits = [0u64; VEC_WORDS];
            if ev.r#type == SVEC_F64 {
                (kern.cmp2_f64)(
                    bits.as_mut_ptr(),
                    a.cast::<f64>(),
                    g.data.cast::<f64>(),
                    cnt as u16,
                    cmp.op as u32,
                );
            } else {
                (kern.cmp2_i64)(
                    bits.as_mut_ptr(),
                    a.cast::<i64>(),
                    g.data.cast::<i64>(),
                    cnt as u16,
                    cmp.op as u32,
                );
            }
            let words = (cnt as usize).div_ceil(64);
            let base_w = (at / 64) as usize;
            if ev.valid.is_null() {
                for w in 0..words {
                    out[base_w + w] = bits[w] & buf.gvalid[w];
                }
            } else {
                let e_valid = crate::guard::opt_slice(ev.valid.add(base_w), words);
                for w in 0..words {
                    out[base_w + w] = bits[w] & buf.gvalid[w] & e_valid[w];
                }
            }
        }
    }
}
unsafe fn eval_keep_cmps(
    buf: &mut RowTestsScratch,
    x: &CSiftAggExt,
    k: c_int,
    n_ors: c_int,
    ev: *const CSiftVec,
    outer_cols: &[*const CSiftVec; SIFT_AGG_XCMPS],
    use_par: bool,
    lo: u32,
    hi: u32,
    cb_ctx: *mut c_void,
    or_cb: EvalOrArmCb,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let xt = &x.test[k as usize];
        let ncmps = xt.ncmps.max(0) as usize;
        let par_ptr = if use_par {
            buf.par.as_ptr()
        } else {
            ptr::null()
        };
        let apply_cmp_group = |buf: &mut RowTestsScratch, target_group: c_int, into_any: bool| {
            for (c, &outer_c) in outer_cols.iter().enumerate().take(ncmps) {
                let cmp = xt.cmp[c];
                if cmp.group != target_group {
                    continue;
                }
                let mut arm = core::mem::take(&mut buf.arm);
                eval_cmp_rows(
                    buf,
                    &cmp,
                    ev.add(cmp.elem as usize),
                    outer_c,
                    par_ptr,
                    lo,
                    hi,
                    &mut arm,
                );
                if into_any {
                    bitset_or_range(&mut buf.any, &arm, lo, hi);
                } else {
                    bitset_and_range(&mut buf.keep, &arm, lo, hi);
                }
                buf.arm = arm;
            }
        };
        apply_cmp_group(buf, 0, false);
        for g_idx in 0..n_ors {
            bitset_fill_range(&mut buf.any, lo, hi, 0);
            crate::guard::call_host(|__eb| {
                or_cb(cb_ctx, k, g_idx, ev, lo, hi, buf.any.as_mut_ptr(), __eb)
            })?;
            apply_cmp_group(buf, g_idx + 1, true);
            bitset_and_range(&mut buf.keep, &buf.any, lo, hi);
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsUnRowTestsEvalMaskArgs<'a0> {
    pub buf_ptr: *mut RowTestsScratch,
    pub x_ptr: *const CSiftAggExt,
    pub nparts: *const c_int,
    pub n_ors: *const c_int,
    pub streams_in: *const CSiftAggStreamIn,
    pub col: *const CSiftVec,
    pub outer: *const c_int,
    pub rows: *const u64,
    pub test_mask: u32,
    pub yes: *mut [u64; VEC_WORDS],
    pub known: *mut [u64; VEC_WORDS],
    pub cb_ctx: *mut c_void,
    pub part_cb: EvalPartCb,
    pub or_cb: EvalOrArmCb,
    pub dim_cb: EvalDimCb,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_row_tests_eval_mask(
    SiftRsUnRowTestsEvalMaskArgs {
        buf_ptr,
        x_ptr,
        nparts,
        n_ors,
        streams_in,
        col,
        outer,
        rows,
        test_mask,
        yes,
        known,
        cb_ctx,
        part_cb,
        or_cb,
        dim_cb,
        err,
    }: SiftRsUnRowTestsEvalMaskArgs<'_>,
) -> SiftStatus {
    unsafe {
        if buf_ptr.is_null() || x_ptr.is_null() {
            return SiftStatus::Ok;
        }
        let (buf, x) = (&mut *buf_ptr.cast::<RowTestsScratch>(), &*x_ptr);
        let ntests = x.ntests.max(0) as usize;
        let mut par_of: c_int = -1;
        for k in 0..ntests {
            if ((test_mask >> k) & 1) == 0 {
                continue;
            }
            let xt = &x.test[k];
            let (st_in, src_lay) = {
                let si = &*streams_in.add(xt.stream as usize);
                (si, &*si.lay)
            };
            let np_plus1 = (src_lay.n_parents as usize) + 1;
            let mut offsets = [0u32; VEC_LEN + 1];
            let src_offs = crate::guard::opt_slice(src_lay.offsets, np_plus1);
            let (base, lo, hi) = rebase_offsets(src_offs, &mut offsets[..np_plus1]);
            let lay = CSiftArrayLayout {
                n_parents: src_lay.n_parents,
                n_elems: src_lay.n_elems,
                block_elem_off: src_lay.block_elem_off,
                lengths: src_lay.lengths,
                offsets: offsets.as_ptr(),
            };
            let (yes_k, known_k) = ((*yes.add(k)).as_mut_ptr(), (*known.add(k)).as_mut_ptr());
            if lo == hi {
                sift_unnest_any(&lay, ptr::null(), rows, st_in.doc_valid, yes_k, known_k);
                continue;
            }
            buf.reserve(hi as usize);
            let stream_elem = if xt.stream == 0 {
                &x.elem
            } else {
                &x.streams[(xt.stream - 1) as usize]
            };
            let stream_ncols = stream_elem.ncols.max(0) as usize;
            let mut ev = [CSiftVec::default(); SIFT_AGG_XELEM_COLS];
            for (e, dst) in ev.iter_mut().enumerate().take(stream_ncols) {
                let v = {
                    let mut v = *st_in.ev.add(e);
                    if !v.data.is_null() {
                        let w = sift_gather_width(v.r#type);
                        v.data = v.data.byte_add((base as usize) * w);
                    }
                    if !v.valid.is_null() {
                        v.valid = v.valid.add((base / 64) as usize);
                    }
                    v
                };
                *dst = v;
            }
            if (xt.ncmps > 0 || xt.dim >= 0) && par_of != xt.stream {
                buf.fill_parents(&offsets[..np_plus1]);
            }
            if xt.ncmps > 0 || xt.dim >= 0 {
                par_of = xt.stream;
            }
            let mut outer_cols = [ptr::null::<CSiftVec>(); SIFT_AGG_XCMPS];
            for (c, dst) in outer_cols
                .iter_mut()
                .enumerate()
                .take(xt.ncmps.max(0) as usize)
            {
                *dst = {
                    let idx = *outer.add(k * SIFT_AGG_XCMPS + c);
                    col.add(idx as usize)
                };
            }
            let (np_k, no_k) = (*nparts.add(k), *n_ors.add(k));
            let res = (|| -> Result<(), sift_host::SiftError> {
                for i in 0..np_k {
                    crate::guard::call_host(|eb| {
                        part_cb(
                            cb_ctx,
                            k as c_int,
                            i,
                            ev.as_ptr(),
                            lo,
                            hi,
                            buf.keep.as_mut_ptr(),
                            eb,
                        )
                    })?;
                    eval_keep_cmps(
                        buf,
                        x,
                        k as c_int,
                        no_k,
                        ev.as_ptr(),
                        &outer_cols,
                        true,
                        lo,
                        hi,
                        cb_ctx,
                        or_cb,
                    )?;
                    if xt.dim >= 0 {
                        crate::guard::call_host(|eb| {
                            dim_cb(
                                cb_ctx,
                                k as c_int,
                                ev.as_ptr(),
                                col,
                                buf.par.as_ptr(),
                                0,
                                lo,
                                hi,
                                buf.keep.as_mut_ptr(),
                                eb,
                            )
                        })?;
                    }
                    let r_in = if i == 0 { rows } else { buf.prior.as_ptr() };
                    let kn_out = if i == 0 {
                        known_k
                    } else {
                        buf.scratch.as_mut_ptr()
                    };
                    sift_unnest_any(
                        &lay,
                        buf.keep.as_ptr(),
                        r_in,
                        st_in.doc_valid,
                        yes_k,
                        kn_out,
                    );
                    buf.prior
                        .copy_from_slice(crate::guard::opt_slice(yes_k, VEC_WORDS));
                }
                Ok(())
            })();
            let st = crate::common::status(res, err);
            if !st.is_ok() {
                return st;
            }
        }
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftRsUnRowTestOneArgs<'a0, 'a1, 'a2> {
    pub buf_ptr: *mut RowTestsScratch,
    pub x_ptr: *const CSiftAggExt,
    pub k: c_int,
    pub nparts_k: c_int,
    pub n_ors_k: c_int,
    pub ev: *const CSiftVec,
    pub nel: u32,
    pub outer: *const CSiftVec,
    pub col: *const CSiftVec,
    pub row: u32,
    pub late_ptrs: *const *const c_void,
    pub cb_ctx: *mut c_void,
    pub part_cb: EvalPartCb,
    pub or_cb: EvalOrArmCb,
    pub dim_cb: EvalDimCb,
    pub passed_out: &'a0 mut bool,
    pub late_err_idx_out: &'a1 mut c_int,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_row_test_one(
    SiftRsUnRowTestOneArgs {
        buf_ptr,
        x_ptr,
        k,
        nparts_k,
        n_ors_k,
        ev,
        nel,
        outer,
        col,
        row,
        late_ptrs,
        cb_ctx,
        part_cb,
        or_cb,
        dim_cb,
        passed_out,
        late_err_idx_out,
        err,
    }: SiftRsUnRowTestOneArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *passed_out = false;
        *late_err_idx_out = -1;
        if buf_ptr.is_null() || x_ptr.is_null() {
            return SiftStatus::Ok;
        }
        let (buf, x) = (&mut *buf_ptr.cast::<RowTestsScratch>(), &*x_ptr);
        let xt = &x.test[k as usize];
        buf.reserve(nel as usize);
        let mut outer_cols = [ptr::null::<CSiftVec>(); SIFT_AGG_XCMPS];
        for (c, dst) in outer_cols
            .iter_mut()
            .enumerate()
            .take(xt.ncmps.max(0) as usize)
        {
            *dst = outer.add(c);
        }
        let late_flags: Option<Vec<bool>> = if late_ptrs.is_null() || nel == 0 {
            None
        } else {
            let s = crate::guard::opt_slice(late_ptrs, nel as usize);
            Some(s.iter().map(|p| !p.is_null()).collect())
        };
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                for i in 0..nparts_k {
                    crate::guard::call_host(|eb| {
                        part_cb(cb_ctx, k, i, ev, 0, nel, buf.keep.as_mut_ptr(), eb)
                    })?;
                    eval_keep_cmps(
                        buf,
                        x,
                        k,
                        n_ors_k,
                        ev,
                        &outer_cols,
                        false,
                        0,
                        nel,
                        cb_ctx,
                        or_cb,
                    )?;
                    if xt.dim >= 0 {
                        crate::guard::call_host(|eb| {
                            dim_cb(
                                cb_ctx,
                                k,
                                ev,
                                col,
                                ptr::null(),
                                row,
                                0,
                                nel,
                                buf.keep.as_mut_ptr(),
                                eb,
                            )
                        })?;
                    }
                    match find_first_pass_or_late_err(&buf.keep, nel, late_flags.as_deref()) {
                        Ok(true) => {}
                        Ok(false) => return Ok(()),
                        Err(e_idx) => {
                            *late_err_idx_out = e_idx as c_int;
                            return Ok(());
                        }
                    }
                }
                *passed_out = true;
                Ok(())
            })(),
            err,
        )
    }
}
pub fn sift_rs_un_dim_pay_vec_type(is_native: bool, agg_class: u32) -> u32 {
    dim_pay_vec_type_code(is_native, agg_class)
}
#[derive(Debug)]
pub struct SiftRsUnDimFilterOnArgs<'a0> {
    pub cnt: u32,
    pub bs_mask: *const u64,
    pub matches: *mut u32,
    pub dense: bool,
    pub next_chain: *const u32,
    pub dim_nrows: u32,
    pub cb_ctx: *mut c_void,
    pub eval_cb: DimOnPredCb,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_dim_filter_on(
    SiftRsUnDimFilterOnArgs {
        cnt,
        bs_mask,
        matches,
        dense,
        next_chain,
        dim_nrows,
        cb_ctx,
        eval_cb,
        err,
    }: SiftRsUnDimFilterOnArgs<'_>,
) -> SiftStatus {
    unsafe {
        let words = (cnt as usize).div_ceil(64).min(VEC_WORDS);
        if words == 0 || bs_mask.is_null() || matches.is_null() {
            return SiftStatus::Ok;
        }
        let (bs_m, mat, next_s) = (
            crate::guard::opt_slice(bs_mask, words),
            crate::guard::opt_slice_mut(matches, cnt as usize),
            if dense || next_chain.is_null() {
                &[][..]
            } else {
                crate::guard::opt_slice(next_chain, dim_nrows as usize)
            },
        );
        let mut obs_mask = [0u64; VEC_WORDS];
        let mut pending = build_matched_mask(bs_m, words, mat, &mut obs_mask);
        let mut truthy = [false; VEC_LEN];
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                while pending != 0 {
                    let (mut isnull_ptr, mut vals_ptr) = (ptr::null(), ptr::null());
                    crate::guard::call_host(|eb| {
                        eval_cb(
                            cb_ctx,
                            obs_mask.as_ptr(),
                            &mut isnull_ptr,
                            &mut vals_ptr,
                            eb,
                        )
                    })?;
                    let (nul_s, val_s) = (
                        crate::guard::opt_slice(isnull_ptr, cnt as usize),
                        crate::guard::opt_slice(vals_ptr, cnt as usize),
                    );
                    for r in 0..(cnt as usize) {
                        truthy[r] = val_s[r] != 0;
                    }
                    pending = advance_lookup_on_retry(
                        &mut obs_mask,
                        words,
                        nul_s,
                        &truthy[..cnt as usize],
                        mat,
                        dense,
                        next_s,
                    );
                }
                Ok(())
            })(),
            err,
        )
    }
}
pub unsafe fn sift_rs_un_dim_apply_res(
    keep: *mut u64,
    at_word: u32,
    bs_mask: *const u64,
    cnt: u32,
    isnull: *const bool,
    vals: *const usize,
) {
    let words = (cnt as usize).div_ceil(64).min(VEC_WORDS);
    if words == 0 || keep.is_null() || bs_mask.is_null() || isnull.is_null() || vals.is_null() {
        return;
    }
    let (k_s, b_s, n_s, v_s) = unsafe {
        (
            crate::guard::opt_slice_mut(keep, (at_word as usize) + words),
            crate::guard::opt_slice(bs_mask, words),
            crate::guard::opt_slice(isnull, cnt as usize),
            crate::guard::opt_slice(vals, cnt as usize),
        )
    };
    let mut truthy = [false; VEC_LEN];
    for r in 0..(cnt as usize) {
        truthy[r] = v_s[r] != 0;
    }
    apply_res_pred_to_keep(
        k_s,
        at_word as usize,
        b_s,
        words,
        n_s,
        &truthy[..cnt as usize],
    );
}

sift_pg_base::from_zeros!(CSiftAggStreamIn);
