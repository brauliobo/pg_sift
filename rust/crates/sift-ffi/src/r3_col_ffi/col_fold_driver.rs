//! Rust orchestration and public C-ABI entrypoints for `SiftSrcFold`
//! (replaces `src/host_pg/col_fold.c`).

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
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

unsafe extern "C" {
    fn sift_cm_fold_q(op: i32, c: *mut CpgCall);
    fn sift_cpg_fold_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
}

fn f_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    cpg_call(sift_cpg_fold_op, op, c)
}

unsafe extern "C" fn srcfold_cb(
    arg: *mut c_void,
    op: u32,
    a: u64,
    _b: u64,
    _c: i64,
    _out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, arg).i(0, i64::from(op)).u(0, a);
    // SAFETY: `sift_cpg_fold_op` is `SIFT_HOST_TRY`-guarded.
    unsafe { sift_cpg_fold_op(25, &mut c, err) }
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

pub(crate) unsafe fn srcfold_new_driver(
    args: *const c_void,
    cx: *mut c_void,
    out_fold: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let rs = sift_rs_srcfold_state_new();
        let mut c = CpgCall::default()
            .p(0, args.cast_mut())
            .p(1, cx)
            .p(2, rs)
            .p(
                3,
                (sift_rs_srcfold_state_drop as *const ()).cast_mut().cast(),
            );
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
            let mut fin = CpgCall::default().p(0, fold).p(1, old_cx);
            f_op(3, &mut fin)
        })();
        if step.is_err() {
            unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_switch(old_cx.cast()) };
        }
        step?;
        // SAFETY: `out_fold` is writable.
        unsafe { *out_fold = fold };
        Ok(())
    })
}

pub(crate) unsafe fn srcfold_batch_driver(
    f: *mut c_void,
    b: *const c_void,
    cb: PgOpCb,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut info = CpgCall::default().p(0, f).p(1, b.cast_mut());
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
        let mut ptrs = CpgCall::default().p(0, f).p(1, b.cast_mut());
        f_op(6, &mut ptrs)?;
        let b_col = ptrs.p[2].cast::<CSiftVec>();
        let raises = ptrs.p[3].cast::<*const u64>();
        let tags = ptrs.p[4].cast::<u64>();
        let scratch = ptrs.p[5].cast::<u64>();
        let has_bq_uncast = ptrs.b[0];
        host_try(|heb| unsafe { sift_rs_srcfold_load_vecs(rs, vecs, b_col, f, cb, heb) })?;
        if has_bq_prefix {
            let mut pfx = CpgCall::default().p(0, f).i(0, 0);
            f_op(7, &mut pfx)?;
        }
        if !raises.is_null() {
            // SAFETY: copies current selection for uncast filter.
            let mut uncast = unsafe { *bs };
            if has_bq_uncast {
                let mut uc = CpgCall::default()
                    .p(0, f)
                    .p(1, ptr::from_mut(&mut uncast).cast())
                    .i(0, 1);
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
            let mut bq = CpgCall::default().p(0, f).i(0, 2);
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
            let mut gt = CpgCall::default().p(0, f).p(1, allowed.as_mut_ptr().cast());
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
        let mut emit = CpgCall::default().p(0, f).u(0, u64::from(b_n));
        f_op(10, &mut emit)
    })
}

pub(crate) unsafe fn srcfold_open_driver(
    f: *mut c_void,
    open_fn: *mut c_void,
    open_arg: *mut c_void,
    out_src: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut c = CpgCall::default().p(0, f).p(1, open_fn).p(2, open_arg);
        f_op(11, &mut c)?;
        // SAFETY: `c.p[4]` is `f->rs`.
        unsafe { sift_rs_srcfold_reset_seen(c.p[4]) };
        let mut o = CpgCall::default().p(0, f).p(1, open_fn).p(2, open_arg);
        f_op(12, &mut o)?;
        // SAFETY: `out_src` is writable.
        unsafe { *out_src = o.p[3] };
        Ok(())
    })
}

pub(crate) unsafe fn srcfold_drain_driver(
    f: *mut c_void,
    src: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut dr = CpgCall::default().p(0, f).p(1, src);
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
        let mut post = CpgCall::default()
            .p(0, f)
            .p(1, src)
            .p(2, st.as_mut_ptr().cast())
            .p(3, cur.as_mut_ptr().cast())
            .b(0, has_raise)
            .i(0, i64::from(rcol))
            .u(0, rtag);
        f_op(14, &mut post)?;
        if post.b[1] {
            // SAFETY: merges 10 granule counters into `st`.
            unsafe { sift_rs_srcfold_merge_gran(rs, st.as_mut_ptr(), cur.as_ptr()) };
            let mut wr = CpgCall::default()
                .p(0, f)
                .p(1, st.as_ptr().cast_mut().cast());
            f_op(15, &mut wr)?;
        }
        Ok(())
    })
}

pub(crate) unsafe fn srcfold_arms_driver(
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
            let mut run = CpgCall::default()
                .p(0, arms.cast_mut())
                .p(1, common.cast_mut())
                .p(2, open_fn)
                .p(3, open_arg)
                .i(0, i);
            f_op(18, &mut run)?;
        }
        Ok(())
    })
}

// ---- Public C-ABI entrypoints (replacing col_fold.c wrappers) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_new(a: *const c_void, cx: *mut c_void) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |o, eb| {
            srcfold_new_driver(a, cx, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_batch(f: *mut c_void, b: *const c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            srcfold_batch_driver(f, b, srcfold_cb, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_input(f: *const c_void) -> *const c_void {
    let mut c = CpgCall::default();
    c.p[0] = f.cast_mut();
    unsafe { sift_cm_fold_q(0, &mut c) };
    c.p[1].cast_const()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_tags(f: *const c_void) -> *const u64 {
    let mut c = CpgCall::default();
    c.p[0] = f.cast_mut();
    unsafe { sift_cm_fold_q(1, &mut c) };
    c.p[1].cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_set_into(f: *mut c_void, into: *mut c_void) {
    let mut c = CpgCall::default().p(0, f).p(1, into);
    unsafe { sift_cm_fold_q(2, &mut c) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_open(
    f: *mut c_void,
    open: *mut c_void,
    open_arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |o, eb| {
            srcfold_open_driver(f, open, open_arg, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_joins_none(f: *const c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = f.cast_mut();
    unsafe { sift_cm_fold_q(3, &mut c) };
    c.b[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_drain(f: *mut c_void, src: *mut c_void) {
    if unsafe { sift_srcfold_joins_none(f) } {
        return;
    }
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = CpgCall::default().p(0, f).p(1, src);
            let st = sift_cpg_fold_op(19, &mut c, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            srcfold_drain_driver(f, src, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_run(
    f: *mut c_void,
    open: *mut c_void,
    open_arg: *mut c_void,
) {
    if unsafe { sift_srcfold_joins_none(f) } {
        return;
    }
    let src = unsafe { sift_srcfold_open(f, open, open_arg) };
    unsafe { sift_srcfold_drain(f, src) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = CpgCall::default();
            c.p[0] = src;
            sift_cpg_fold_op(20, &mut c, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_finish(f: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = CpgCall::default();
            c.p[0] = f;
            sift_cpg_fold_op(21, &mut c, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_unmatched(f: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = CpgCall::default();
            c.p[0] = f;
            sift_cpg_fold_op(22, &mut c, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    common: *const c_void,
    open: *mut c_void,
    open_arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            srcfold_arms_driver(cohort, arms, common, open, open_arg, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_bounds(quals: *const c_void, out: *mut c_void) -> c_int {
    let mut c = CpgCall::default().p(0, quals.cast_mut()).p(1, out);
    unsafe { sift_cm_fold_q(4, &mut c) };
    c.i[0] as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_nsets(quals: *const c_void) -> c_int {
    let mut c = CpgCall::default();
    c.p[0] = quals.cast_mut();
    unsafe { sift_cm_fold_q(5, &mut c) };
    c.i[0] as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_nranges(quals: *const c_void, set: c_int) -> c_int {
    let mut c = CpgCall::default()
        .p(0, quals.cast_mut())
        .i(0, i64::from(set));
    unsafe { sift_cm_fold_q(6, &mut c) };
    c.i[1] as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_range(
    quals: *const c_void,
    set: c_int,
    range: c_int,
    out: *mut c_void,
) -> c_int {
    let mut c = CpgCall::default()
        .p(0, quals.cast_mut())
        .p(1, out)
        .i(0, i64::from(set))
        .i(1, i64::from(range));
    unsafe { sift_cm_fold_q(7, &mut c) };
    c.i[2] as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_count_chunk(stats: *mut c_void, bridge: *const c_void) {
    let mut c = CpgCall::default().p(0, stats).p(1, bridge.cast_mut());
    unsafe { sift_cm_fold_q(8, &mut c) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_scankey_quals(
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            let mut c = CpgCall::default()
                .p(0, index)
                .p(1, keys)
                .i(0, i64::from(nkeys));
            let st = sift_cpg_fold_op(23, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.p[2];
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_heap_quals(
    host: *mut c_void,
    indexqual: *const c_void,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(host, ptr::null_mut(), |out, eb| {
            let mut c = CpgCall::default().p(0, host).p(1, indexqual.cast_mut());
            let st = sift_cpg_fold_op(24, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.p[2];
            }
            st
        })
    }
}
