//! Rust orchestration and public C-ABI entrypoints for `SiftSrcFold`
//! (replaces `src/host_pg/col_fold.c`).

use crate::leaves::granules;
use crate::leaves::pg_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::host_try;
use crate::{
    host::sys::sift_rs_srcfold_any_gated, host::sys::sift_rs_srcfold_begin_batch,
    host::sys::sift_rs_srcfold_get_raise, host::sys::sift_rs_srcfold_load_vecs,
    host::sys::sift_rs_srcfold_merge_gran, host::sys::sift_rs_srcfold_reset_seen,
    host::sys::sift_rs_srcfold_set_flags, host::sys::sift_rs_srcfold_state_drop,
    host::sys::sift_rs_srcfold_state_new, host::sys::sift_rs_srcfold_take_raises,
};
use crate::{host::types::agg::CSiftBatchSel, host::types::agg::CSiftVec};

use crate::{pg_rs_call, pg_rs_call_out};
use sift_pg_core::sys::crt::host_cb::PgOpCb;
use sift_pg_core::sys::root::col::source_fold::sift_rs_srcfold_and_gate;

unsafe extern "C" fn srcfold_cb(
    arg: *mut c_void,
    op: u32,
    a: u64,
    _b: u64,
    _c: i64,
    _out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match op {
        1 => unsafe { granules::sift_cm_fold_union_rows(arg, a, err) },
        2 => unsafe { granules::sift_cm_fold_refuse_nan(arg, a, err) },
        _ => SiftStatus::Ok,
    }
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

pub unsafe fn srcfold_new_driver(
    args: *const c_void,
    cx: *mut c_void,
    out_fold: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let rs = sift_rs_srcfold_state_new();
        let (fold, old_cx, count_only) = unsafe {
            pg_leaf!(
                [fold, old_cx, count_only],
                granules::sift_cm_fold_create,
                args.cast_mut(),
                cx,
                rs,
                (sift_rs_srcfold_state_drop as *const ()).cast_mut().cast()
            )
        }?;
        let mut has_bq = false;
        let step = (|| -> Result<(), SiftError> {
            if !count_only {
                has_bq = unsafe { pg_leaf!([bound], granules::sift_cm_fold_bind, fold) }?;
                // SAFETY: `rs` is a valid `SrcFoldState`.
                if unsafe { sift_rs_srcfold_any_gated(rs) } {
                    unsafe { pg_leaf!(granules::sift_cm_fold_gates, fold) }?;
                }
            }
            // SAFETY: `rs` is valid.
            unsafe { sift_rs_srcfold_set_flags(rs, count_only, has_bq) };
            unsafe { pg_leaf!(granules::sift_cm_fold_vectors, fold, old_cx) }
        })();
        if step.is_err() {
            unsafe { crate::pg_prim::sift_cpg_mcxt_switch(old_cx.cast()) };
        }
        step?;
        // SAFETY: `out_fold` is writable.
        unsafe { *out_fold = fold };
        Ok(())
    })
}

pub unsafe fn srcfold_batch_driver(
    f: *mut c_void,
    b: *const c_void,
    cb: PgOpCb,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let fold_batch = unsafe { granules::sift_cm_fold_batch(f, b.cast_mut()) };
        let (bs, src_mask, rs, vecs) = (
            fold_batch.selection.cast::<CSiftBatchSel>(),
            fold_batch.mask.cast::<u64>(),
            fold_batch.state,
            fold_batch.vectors.cast::<CSiftVec>(),
        );
        let (b_n, ncols) = (fold_batch.rows as u16, fold_batch.ncols as c_int);
        let [count_only, has_bq_prefix, has_bq, has_gate] = [
            fold_batch.count_only,
            fold_batch.prefix,
            fold_batch.qualified,
            fold_batch.gated,
        ];
        // SAFETY: `bs` and `src_mask` come from live `SiftSrcFold` and `SiftAggBatch`.
        if unsafe { sift_rs_srcfold_begin_batch(bs, src_mask, b_n) } == 0 {
            return Ok(());
        }
        if count_only {
            // SAFETY: `bs` is valid.
            return unsafe {
                pg_leaf!(
                    granules::sift_cm_fold_count,
                    f,
                    u64::from({ (*bs).n_active })
                )
            };
        }

        let fold_columns = unsafe { granules::sift_cm_fold_columns(f, b.cast_mut()) };
        let b_col = fold_columns.columns.cast::<CSiftVec>();
        let raises = fold_columns.raises.cast::<*const u64>();
        let tags = fold_columns.tags.cast::<u64>();
        let scratch = fold_columns.scratch.cast::<u64>();
        let has_bq_uncast = fold_columns.uncast;
        host_try(|heb| unsafe { sift_rs_srcfold_load_vecs(rs, vecs, b_col, f, cb, heb) })?;
        if has_bq_prefix {
            unsafe { pg_leaf!(granules::sift_cm_fold_prefix, f) }?;
        }
        if !raises.is_null() {
            // SAFETY: copies current selection for uncast filter.
            let mut uncast = unsafe { *bs };
            if has_bq_uncast {
                unsafe {
                    pg_leaf!(
                        granules::sift_cm_fold_uncast,
                        f,
                        ptr::from_mut(&mut uncast).cast()
                    )
                }?;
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
            unsafe { pg_leaf!(granules::sift_cm_fold_filter, f) }?;
        }
        if !raises.is_null() {
            // SAFETY: `bs` is valid.
            let mask_ptr = unsafe { (*bs).mask.as_ptr() };
            take_raises(f, rs, bs, raises, ncols, 1, mask_ptr, tags, scratch, cb)?;
        }
        // SAFETY: reads `n_active` from live `bs`.
        if has_gate && unsafe { (*bs).n_active } > 0 {
            let mut allowed = [0u64; SIFT_VEC_WORDS];
            unsafe { pg_leaf!(granules::sift_cm_fold_gate, f, allowed.as_mut_ptr().cast()) }?;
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
        unsafe { pg_leaf!(granules::sift_cm_fold_derive, f) }?;
        if !raises.is_null() {
            take_raises(f, rs, bs, raises, ncols, 2, ptr::null(), tags, scratch, cb)?;
        }
        unsafe { pg_leaf!(granules::sift_cm_fold_emit, f, u64::from(b_n)) }
    })
}

pub unsafe fn srcfold_open_driver(
    f: *mut c_void,
    open_fn: *mut c_void,
    open_arg: *mut c_void,
    out_src: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let c_res = unsafe { granules::sift_cm_fold_state(f) };
        // SAFETY: `c_res` is `f->rs`.
        unsafe { sift_rs_srcfold_reset_seen(c_res) };
        let mut o_res: *mut c_void = ptr::null_mut();
        unsafe {
            pg_leaf!(
                granules::sift_cm_fold_open,
                f,
                open_fn,
                open_arg,
                &mut o_res
            )
        }?;
        // SAFETY: `out_src` is writable.
        unsafe { *out_src = o_res };
        Ok(())
    })
}

pub unsafe fn srcfold_drain_driver(
    f: *mut c_void,
    src: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let fold_drain_info = unsafe { granules::sift_cm_fold_drain_info(f) };
        if fold_drain_info.no_joins {
            return Ok(());
        }
        let rs = fold_drain_info.state;
        let mut rcol: c_int = 0;
        let mut rtag = 0u64;
        // SAFETY: `rs` is valid.
        let has_raise = unsafe { sift_rs_srcfold_get_raise(rs, &mut rcol, &mut rtag) };
        let mut cur = [0u64; 10];
        let mut st = [0u64; 10];
        let mut post_res: bool = false;
        unsafe {
            pg_leaf!(
                granules::sift_cm_fold_counts,
                f,
                src,
                has_raise,
                i64::from(rcol),
                rtag,
                st.as_mut_ptr().cast(),
                cur.as_mut_ptr().cast(),
                &mut post_res
            )
        }?;
        if post_res {
            // SAFETY: merges 10 granule counters into `st`.
            unsafe { sift_rs_srcfold_merge_gran(rs, st.as_mut_ptr(), cur.as_ptr()) };

            unsafe { granules::sift_cm_fold_update_stats(f, st.as_ptr().cast_mut().cast()) };
        }
        Ok(())
    })
}

pub unsafe fn srcfold_arms_driver(
    cohort: *mut c_void,
    arms: *const c_void,
    common: *const c_void,
    open_fn: *mut c_void,
    open_arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let narms = unsafe { granules::sift_cm_fold_arm_count(cohort) };
        for i in 0..narms {
            unsafe {
                pg_leaf!(
                    granules::sift_cm_fold_arm,
                    arms.cast_mut(),
                    i,
                    common.cast_mut(),
                    open_fn,
                    open_arg
                )
            }?;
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
pub unsafe extern "C" fn sift_srcfold_drain(f: *mut c_void, src: *mut c_void) {
    if unsafe { sift_srcfold_joins_none(f) } {
        return;
    }
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::try_status!(granules::sift_cm_fold_drain(f, src, eb));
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
    unsafe { pg_rs_call(ptr::null_mut(), |eb| granules::sift_cm_fold_close(src, eb)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_finish(f: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| granules::sift_cm_fold_scan_end(f, eb)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_unmatched(f: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| granules::sift_cm_fold_finish(f, eb)) }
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
pub unsafe extern "C" fn sift_srcfold_count_chunk(stats: *mut c_void, bridge: *const c_void) {
    unsafe { granules::sift_cm_fold_chunk(stats, bridge.cast_mut()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srcfold_scankey_quals(
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            let mut c_res: *mut c_void = ptr::null_mut();
            let st =
                granules::sift_cm_fold_scan_quals(i64::from(nkeys), keys, index, &mut c_res, eb);
            if st == SiftStatus::Ok {
                *out = c_res;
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
            let mut c_res: *mut c_void = ptr::null_mut();
            let st = granules::sift_cm_fold_heap_quals(indexqual.cast_mut(), host, &mut c_res, eb);
            if st == SiftStatus::Ok {
                *out = c_res;
            }
            st
        })
    }
}

unsafe extern "C" {
    pub fn sift_srcfold_input(f: *const c_void) -> *const c_void;
    pub fn sift_srcfold_tags(f: *const c_void) -> *const u64;
    pub fn sift_srcfold_set_into(f: *mut c_void, into: *mut c_void);
    pub fn sift_srcfold_joins_none(f: *const c_void) -> bool;
    pub fn sift_srcfold_bounds(quals: *const c_void, out: *mut c_void) -> c_int;
    pub fn sift_srcfold_range(
        quals: *const c_void,
        set: c_int,
        range: c_int,
        out: *mut c_void,
    ) -> c_int;
    pub fn sift_srcfold_nsets(quals: *const c_void) -> c_int;
    pub fn sift_srcfold_nranges(quals: *const c_void, set: c_int) -> c_int;
}
