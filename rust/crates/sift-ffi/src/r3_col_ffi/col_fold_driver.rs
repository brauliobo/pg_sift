//! Rust orchestration for `SiftSrcFold` lifecycle, batch loop, drain, and fused arms
//! (replaces `sift_srcfold_new`, `sift_srcfold_batch`, `sift_srcfold_drain`, `sift_srcfold_run`,
//! `sift_srcfold_arms`, and `setup_quals`/`setup_pipe` orchestration in `src/host_pg/col_fold.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::ffi_guard;
use crate::flip7_core_root::col_source_fold::sift_rs_srcfold_and_gate;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{CpgCall, cpg_call};
use crate::r3_core_ffi::host_cb::PgOpCb;
use crate::r3_core_ffi::src_fold_ffi::{
    sift_rs_srcfold_any_gated, sift_rs_srcfold_begin_batch, sift_rs_srcfold_get_raise,
    sift_rs_srcfold_load_vecs, sift_rs_srcfold_merge_gran, sift_rs_srcfold_reset_seen,
    sift_rs_srcfold_set_flags, sift_rs_srcfold_state_drop, sift_rs_srcfold_state_new,
    sift_rs_srcfold_take_raises,
};

unsafe extern "C" {
    fn sift_cpg_fold_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
}

fn f_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    cpg_call(sift_cpg_fold_op, op, c)
}

fn take_raises(
    f: *mut c_void,
    rs: *mut c_void,
    bs: *mut CSiftBatchSel,
    raises: *const *const u64,
    ncols: c_int,
    kind: c_int,
    rows: *const u64,
    tags: *const u64,
    scratch: *mut u64,
    cb: PgOpCb,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        sift_rs_srcfold_take_raises(rs, bs, raises, ncols, kind, rows, tags, scratch, f, cb, eb)
    })
}

/// Rust driver for `sift_srcfold_new`.
///
/// # Safety
/// `args`, `cx`, `out_fold`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_new_driver(
    args: *const c_void,
    cx: *mut c_void,
    out_fold: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let rs = sift_rs_srcfold_state_new();
        let mut c = CpgCall::default();
        c.p[0] = args.cast_mut();
        c.p[1] = cx;
        c.p[2] = rs;
        c.p[3] = (sift_rs_srcfold_state_drop as *const ()).cast_mut().cast();
        f_op(0, &mut c)?;
        let (fold, old_cx, count_only) = (c.p[4], c.p[5], c.b[0]);
        let mut has_bq = false;
        let step = (|| -> Result<(), SiftError> {
            if !count_only {
                let mut b = CpgCall::default();
                b.p[0] = fold;
                f_op(1, &mut b)?;
                has_bq = b.b[0];
                // SAFETY: `rs` is a valid `SrcFoldState`.
                if unsafe { sift_rs_srcfold_any_gated(rs) } {
                    let mut g = CpgCall::default();
                    g.p[0] = fold;
                    f_op(2, &mut g)?;
                }
            }
            // SAFETY: `rs` is valid.
            unsafe { sift_rs_srcfold_set_flags(rs, count_only, has_bq) };
            let mut fin = CpgCall::default();
            fin.p[0] = fold;
            fin.p[1] = old_cx;
            f_op(3, &mut fin)
        })();
        if step.is_err() {
            let mut sw = CpgCall::default();
            sw.p[0] = old_cx;
            let _ = f_op(16, &mut sw);
        }
        step?;
        // SAFETY: `out_fold` is writable.
        unsafe { *out_fold = fold };
        Ok(())
    })
}

/// Rust driver for `sift_srcfold_batch`.
///
/// # Safety
/// `f`, `b`, `cb`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_batch_driver(
    f: *mut c_void,
    b: *const c_void,
    cb: PgOpCb,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut info = CpgCall::default();
        info.p[0] = f;
        info.p[1] = b.cast_mut();
        f_op(4, &mut info)?;
        let bs = info.p[2].cast::<CSiftBatchSel>();
        let src_mask = info.p[3].cast::<u64>();
        let rs = info.p[4];
        let vecs = info.p[5].cast::<CSiftVec>();
        let b_n = info.u[0] as u16;
        let ncols = info.i[0] as c_int;
        let count_only = info.b[0];
        let has_bq_prefix = info.b[1];
        let has_bq = info.b[2];
        let has_gate = info.b[3];
        // SAFETY: `bs` and `src_mask` come from live `SiftSrcFold` and `SiftAggBatch`.
        if unsafe { sift_rs_srcfold_begin_batch(bs, src_mask, b_n) } == 0 {
            return Ok(());
        }
        if count_only {
            let mut cnt = CpgCall::default();
            cnt.p[0] = f;
            // SAFETY: `bs` is valid.
            cnt.u[0] = u64::from(unsafe { (*bs).n_active });
            return f_op(5, &mut cnt);
        }
        let mut ptrs = CpgCall::default();
        ptrs.p[0] = f;
        ptrs.p[1] = b.cast_mut();
        f_op(6, &mut ptrs)?;
        let b_col = ptrs.p[2].cast::<CSiftVec>();
        let raises = ptrs.p[3].cast::<*const u64>();
        let tags = ptrs.p[4].cast::<u64>();
        let scratch = ptrs.p[5].cast::<u64>();
        let has_bq_uncast = ptrs.b[0];
        host_try(|heb| unsafe { sift_rs_srcfold_load_vecs(rs, vecs, b_col, f, cb, heb) })?;
        if has_bq_prefix {
            let mut pfx = CpgCall::default();
            pfx.p[0] = f;
            pfx.i[0] = 0;
            f_op(7, &mut pfx)?;
        }
        if !raises.is_null() {
            // SAFETY: copies current selection for uncast filter.
            let mut uncast = unsafe { *bs };
            if has_bq_uncast {
                let mut uc = CpgCall::default();
                uc.p[0] = f;
                uc.p[1] = ptr::from_mut(&mut uncast).cast();
                uc.i[0] = 1;
                f_op(7, &mut uc)?;
            }
            take_raises(
                f,
                rs,
                bs,
                raises,
                ncols,
                0,
                uncast.mask.as_ptr(),
                tags,
                scratch,
                cb,
            )?;
        }
        if has_bq {
            let mut bq = CpgCall::default();
            bq.p[0] = f;
            bq.i[0] = 2;
            f_op(7, &mut bq)?;
        }
        if !raises.is_null() {
            // SAFETY: `bs` is valid.
            let mask_ptr = unsafe { (*bs).mask.as_ptr() };
            take_raises(f, rs, bs, raises, ncols, 1, mask_ptr, tags, scratch, cb)?;
        }
        // SAFETY: reads `n_active` from live `bs`.
        if has_gate && unsafe { (*bs).n_active } > 0 {
            let mut allowed = [0u64; SIFT_VEC_WORDS];
            let mut gt = CpgCall::default();
            gt.p[0] = f;
            gt.p[1] = allowed.as_mut_ptr().cast();
            f_op(8, &mut gt)?;
            // SAFETY: updates `bs` mask and active counts.
            unsafe {
                (*bs).n_active = sift_rs_srcfold_and_gate(
                    (*bs).mask.as_mut_ptr(),
                    allowed.as_ptr(),
                    SIFT_VEC_WORDS,
                );
                (*bs).all_active = (*bs).n_active == (*bs).n_raw;
            }
        }
        // SAFETY: reads `n_active`.
        if unsafe { (*bs).n_active } == 0 {
            return Ok(());
        }
        let mut mid = CpgCall::default();
        mid.p[0] = f;
        f_op(9, &mut mid)?;
        if !raises.is_null() {
            take_raises(f, rs, bs, raises, ncols, 2, ptr::null(), tags, scratch, cb)?;
        }
        let mut emit = CpgCall::default();
        emit.p[0] = f;
        emit.u[0] = u64::from(b_n);
        f_op(10, &mut emit)
    })
}

/// Rust driver for `sift_srcfold_open`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_open_driver(
    f: *mut c_void,
    open_fn: *mut c_void,
    open_arg: *mut c_void,
    out_src: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.p[0] = f;
        c.p[1] = open_fn;
        c.p[2] = open_arg;
        f_op(11, &mut c)?;
        // SAFETY: `c.p[4]` is `f->rs`.
        unsafe { sift_rs_srcfold_reset_seen(c.p[4]) };
        let mut o = CpgCall::default();
        o.p[0] = f;
        o.p[1] = open_fn;
        o.p[2] = open_arg;
        f_op(12, &mut o)?;
        // SAFETY: `out_src` is writable.
        unsafe { *out_src = o.p[3] };
        Ok(())
    })
}

/// Rust driver for `sift_srcfold_drain`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_drain_driver(
    f: *mut c_void,
    src: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut dr = CpgCall::default();
        dr.p[0] = f;
        dr.p[1] = src;
        f_op(13, &mut dr)?;
        if dr.b[0] {
            return Ok(());
        }
        let rs = dr.p[2];
        let mut rcol: c_int = 0;
        let mut rtag = 0u64;
        // SAFETY: `rs` is valid.
        let has_raise = unsafe { sift_rs_srcfold_get_raise(rs, &mut rcol, &mut rtag) };
        let mut cur = [0u64; 10];
        let mut st = [0u64; 10];
        let mut post = CpgCall::default();
        post.p[0] = f;
        post.p[1] = src;
        post.p[2] = st.as_mut_ptr().cast();
        post.p[3] = cur.as_mut_ptr().cast();
        post.b[0] = has_raise;
        post.i[0] = i64::from(rcol);
        post.u[0] = rtag;
        f_op(14, &mut post)?;
        if post.b[1] {
            // SAFETY: merges 10 granule counters into `st`.
            unsafe { sift_rs_srcfold_merge_gran(rs, st.as_mut_ptr(), cur.as_ptr()) };
            let mut wr = CpgCall::default();
            wr.p[0] = f;
            wr.p[1] = st.as_ptr().cast_mut().cast();
            f_op(15, &mut wr)?;
        }
        Ok(())
    })
}

/// Rust driver for `sift_srcfold_arms`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_arms_driver(
    cohort: *mut c_void,
    arms: *const c_void,
    common: *const c_void,
    open_fn: *mut c_void,
    open_arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.p[0] = cohort;
        f_op(17, &mut c)?;
        let narms = c.i[0];
        for i in 0..narms {
            let mut run = CpgCall::default();
            run.p[0] = arms.cast_mut();
            run.p[1] = common.cast_mut();
            run.p[2] = open_fn;
            run.p[3] = open_arg;
            run.i[0] = i;
            f_op(18, &mut run)?;
        }
        Ok(())
    })
}
