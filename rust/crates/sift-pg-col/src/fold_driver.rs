use crate::guard::{opt_slice, run_ffi};
use crate::host::types::agg::{CSiftBatchSel, CSiftVec};
use crate::leaves::granules;
use crate::pg_rs_call_out;
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::handles::{
    SiftAggBq, SiftAggFuseCohort, SiftAggInput, SiftAggScanArm, SiftAggSource, SiftAggVexpr,
    SiftSrcFold, SiftSrcFoldArgs, SiftSrcFoldState, SiftSrcOpenArg,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::src_fold::{FoldRaiseKind, SrcFoldState, VEC_WORDS};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_pg_core::sys::root::col::source_fold::sift_rs_srcfold_and_gate;
pub type SiftSrcOpen = unsafe extern "C" fn(
    *mut SiftSrcOpenArg,
    *const SiftAggInput,
    *const SiftAggVexpr,
    *const SiftAggBq,
) -> *mut SiftAggSource;
unsafe extern "C" fn drop_fold_state(state: *mut SiftSrcFoldState) {
    unsafe { sift_pg_base::guard::drop_raw_box(state.cast::<SrcFoldState>()) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_srcfold_add_col(
    st: *mut SrcFoldState,
    attno: c_int,
    jmember: c_int,
    cls: c_int,
    takes_nan: bool,
    gate: c_int,
    vatt: c_int,
    jsonb_cast: bool,
    jint: bool,
    vatt_raises: bool,
    reads_vqual: bool,
    next_slot: c_int,
    slot_out: *mut c_int,
    is_new_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let s = st
                .as_mut()
                .ok_or_else(|| SiftError::invalid("null SrcFoldState"))?;
            let (slot, is_new) = s.add_or_find_col(
                sift_col_am::src_fold::SrcFoldColSpec {
                    attno,
                    jmember,
                    cls,
                    takes_nan,
                    gate,
                    vatt,
                    jsonb_cast,
                    jint,
                    vatt_raises,
                    reads_vqual,
                },
                next_slot,
            )?;
            sift_pg_base::guard::write_opt(slot_out, slot);
            sift_pg_base::guard::write_opt(is_new_out, is_new);
            Ok(())
        };
        run_ffi(err, _f)
    }
}
unsafe fn take_raises(
    f: *mut SiftSrcFold,
    s: &mut SrcFoldState,
    bs: *mut CSiftBatchSel,
    raises: *const *const u64,
    ncols: c_int,
    want: FoldRaiseKind,
    rows: *const u64,
    tags: *const u64,
    gated_scratch: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let b = &mut *bs;
        let words = usize::from(b.n_raw).div_ceil(64).min(VEC_WORDS);
        let nc = ncols.max(0) as usize;
        let (r_ptrs, tag_sl) = (opt_slice(raises, nc), opt_slice(tags, usize::from(b.n_raw)));
        let mut hit = [0u64; VEC_WORDS];
        for (i, &rp) in r_ptrs.iter().enumerate() {
            if rp.is_null() || s.raise_kind(i as i32) != want {
                continue;
            }
            let cast_ptr = if want == FoldRaiseKind::Gated {
                let gates = s.col_by_slot(i as i32).map_or(0, |c| c.gates);
                host_result!(granules::sift_cm_fold_union_rows(f, gates))?;
                gated_scratch.cast_const()
            } else {
                rows
            };
            let (cast_sl, col_r) = (opt_slice(cast_ptr, words), opt_slice(rp, words));
            s.scan_raises_col(
                cast_sl,
                col_r,
                &mut hit,
                tag_sl,
                words,
                i as i32,
                want == FoldRaiseKind::Where,
            );
        }
        let left = SrcFoldState::clear_hits(&mut b.mask, &hit, words);
        b.all_active &= left == b.n_active;
        b.n_active = left;
        Ok(())
    }
}
unsafe fn load_vecs(
    f: *mut SiftSrcFold,
    s: &SrcFoldState,
    dst_vecs: *mut CSiftVec,
    src_vecs: *const CSiftVec,
) -> Result<(), SiftError> {
    unsafe {
        for c in &s.cols {
            let slot = c.slot as usize;
            let dst = &mut sift_pg_base::guard::opt_slice_mut(dst_vecs, slot + 1)[slot];
            *dst = opt_slice(src_vecs, slot + 1)[slot];
            dst.sel = core::ptr::null_mut();
            if !c.nan_ok {
                host_result!(granules::sift_cm_fold_refuse_nan(f, slot as u64))?;
            }
        }
        Ok(())
    }
}
unsafe fn begin_batch(bs: *mut CSiftBatchSel, src_mask: *const u64, n_raw: u16) -> u16 {
    unsafe {
        let b = &mut *bs;
        let words = usize::from(n_raw).div_ceil(64).min(VEC_WORDS);
        let sm = if src_mask.is_null() {
            None
        } else {
            Some(opt_slice(src_mask, words))
        };
        b.n_raw = n_raw;
        let active = SrcFoldState::init_batch_mask(&mut b.mask, sm, n_raw);
        b.n_active = active;
        b.all_active = active == n_raw;
        b.has_sel = false;
        active
    }
}
unsafe fn srcfold_new_driver(
    args: *const SiftSrcFoldArgs,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut SiftSrcFold, SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let rs = Box::into_raw(Box::new(SrcFoldState::new()));
        let (fold, old_cx, count_only) = {
            let mut fold = Default::default();
            let mut old_cx = Default::default();
            let mut count_only = Default::default();
            host_result!(granules::sift_cm_fold_create(
                args,
                cx,
                rs.cast(),
                drop_fold_state,
                &mut fold,
                &mut old_cx,
                &mut count_only
            ))
            .map(|()| (fold, old_cx, count_only))
        }?;
        let rs_ref = &mut *rs;
        let mut has_bq = false;
        if !count_only {
            has_bq = host_out(Default::default(), |bound, eb| {
                granules::sift_cm_fold_bind(fold, bound, eb)
            })?;
            if rs_ref.any_gated() {
                host_result!(granules::sift_cm_fold_gates(fold))?;
            }
        }
        rs_ref.count_only = count_only;
        rs_ref.has_bq = has_bq;
        host_result!(granules::sift_cm_fold_vectors(fold, old_cx))?;
        Ok(fold)
    }
}
unsafe fn srcfold_batch_driver(
    f: *mut SiftSrcFold,
    b: *const sift_abi::handles::SiftAggBatch,
) -> Result<(), SiftError> {
    unsafe {
        let fold_batch = granules::sift_cm_fold_batch(f, b);
        let (bs, src_mask, rs, vecs) = (
            fold_batch.selection,
            fold_batch.mask,
            &mut *fold_batch.state.cast::<SrcFoldState>(),
            fold_batch.vectors,
        );
        let (b_n, ncols) = (fold_batch.rows as u16, fold_batch.ncols as c_int);
        let [count_only, has_bq_prefix, has_bq, has_gate] = [
            fold_batch.count_only,
            fold_batch.prefix,
            fold_batch.qualified,
            fold_batch.gated,
        ];
        if begin_batch(bs, src_mask, b_n) == 0 {
            return Ok(());
        }
        if count_only {
            let n_active = (&*bs).n_active;
            return host_result!(granules::sift_cm_fold_count(f, u64::from(n_active)));
        }
        let fold_columns = granules::sift_cm_fold_columns(f, b);
        let b_col = fold_columns.columns;
        let raises = fold_columns.raises;
        let tags = fold_columns.tags;
        let scratch = fold_columns.scratch;
        let has_bq_uncast = fold_columns.uncast;
        load_vecs(f, rs, vecs, b_col)?;
        if has_bq_prefix {
            host_result!(granules::sift_cm_fold_prefix(f))?;
        }
        if !raises.is_null() {
            let mut uncast = *bs;
            if has_bq_uncast {
                host_result!(granules::sift_cm_fold_uncast(f, &mut uncast))?;
            }
            take_raises(
                f,
                rs,
                bs,
                raises,
                ncols,
                FoldRaiseKind::Where,
                uncast.mask.as_ptr(),
                tags,
                scratch,
            )?;
        }
        if has_bq {
            host_result!(granules::sift_cm_fold_filter(f))?;
        }
        if !raises.is_null() {
            let mask_ptr = (&*bs).mask.as_ptr();
            take_raises(
                f,
                rs,
                bs,
                raises,
                ncols,
                FoldRaiseKind::Read,
                mask_ptr,
                tags,
                scratch,
            )?;
        }
        {
            let b_ref = &mut *bs;
            if has_gate && b_ref.n_active > 0 {
                let mut allowed = [0u64; SIFT_VEC_WORDS];
                host_result!(granules::sift_cm_fold_gate(f, allowed.as_mut_ptr()))?;
                b_ref.n_active = sift_rs_srcfold_and_gate(
                    b_ref.mask.as_mut_ptr(),
                    allowed.as_ptr(),
                    SIFT_VEC_WORDS,
                );
                b_ref.all_active = b_ref.n_active == b_ref.n_raw;
            }
            if b_ref.n_active == 0 {
                return Ok(());
            }
        }
        host_result!(granules::sift_cm_fold_derive(f))?;
        if !raises.is_null() {
            take_raises(
                f,
                rs,
                bs,
                raises,
                ncols,
                FoldRaiseKind::Gated,
                ptr::null(),
                tags,
                scratch,
            )?;
        }
        host_result!(granules::sift_cm_fold_emit(f, u64::from(b_n)))
    }
}
unsafe fn srcfold_open_driver(
    f: *mut SiftSrcFold,
    open_fn: SiftSrcOpen,
    open_arg: *mut SiftSrcOpenArg,
) -> Result<*mut SiftAggSource, SiftError> {
    unsafe {
        let c_res = granules::sift_cm_fold_state(f);
        let state = &mut *c_res.cast::<SrcFoldState>();
        state.reset_seen();
        let mut o_res = ptr::null_mut();
        host_result!(granules::sift_cm_fold_open(
            f, open_fn, open_arg, &mut o_res
        ))?;
        Ok(o_res)
    }
}
unsafe fn srcfold_drain_driver(
    f: *mut SiftSrcFold,
    src: *mut SiftAggSource,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fold_drain_info = granules::sift_cm_fold_drain_info(f);
        if fold_drain_info.no_joins {
            return Ok(());
        }
        let rs = &mut *fold_drain_info.state.cast::<SrcFoldState>();
        let (has_raise, rcol, rtag) = (rs.raising, rs.raise_col, rs.raise_tag);
        let mut cur = [0u64; 10];
        let mut st = [0u64; 10];
        let mut post_res: bool = false;
        host_result!(granules::sift_cm_fold_counts(
            f,
            src,
            has_raise,
            i64::from(rcol),
            rtag,
            st.as_mut_ptr(),
            cur.as_mut_ptr(),
            &mut post_res
        ))?;
        if post_res {
            rs.add_gran_deltas(&mut st, &cur);
            granules::sift_cm_fold_update_stats(f, st.as_ptr());
        }
        Ok(())
    }
}
unsafe fn srcfold_arms_driver(
    cohort: *mut SiftAggFuseCohort,
    arms: *const SiftAggScanArm,
    common: *const SiftSrcFoldArgs,
    open_fn: SiftSrcOpen,
    open_arg: *mut SiftSrcOpenArg,
) -> Result<(), SiftError> {
    unsafe {
        let narms = granules::sift_cm_fold_arm_count(cohort);
        for i in 0..narms {
            host_result!(granules::sift_cm_fold_arm(
                arms, i, common, open_fn, open_arg
            ))?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_srcfold_new(
    a: *const sift_abi::handles::SiftSrcFoldArgs,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut SiftSrcFold {
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |o| {
            *o = srcfold_new_driver(a, cx)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_srcfold_batch(
    f: *mut SiftSrcFold,
    b: *const sift_abi::handles::SiftAggBatch,
) {
    unsafe { pg_global::result(|| srcfold_batch_driver(f, b)) }
}
pub unsafe extern "C" fn sift_srcfold_open(
    f: *mut SiftSrcFold,
    open: SiftSrcOpen,
    open_arg: *mut SiftSrcOpenArg,
) -> *mut SiftAggSource {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |o| {
            *o = srcfold_open_driver(f, open, open_arg)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_srcfold_drain(f: *mut SiftSrcFold, src: *mut SiftAggSource) {
    if unsafe { sift_srcfold_joins_none(f) } {
        return;
    }
    unsafe {
        pg_global::result(|| {
            host_result!(granules::sift_cm_fold_drain(f, src))?;
            srcfold_drain_driver(f, src)
        })
    }
}
pub unsafe extern "C" fn sift_srcfold_run(
    f: *mut SiftSrcFold,
    open: SiftSrcOpen,
    open_arg: *mut SiftSrcOpenArg,
) {
    if unsafe { sift_srcfold_joins_none(f) } {
        return;
    }
    let src = unsafe { sift_srcfold_open(f, open, open_arg) };
    unsafe {
        sift_srcfold_drain(f, src);
        pg_global::call(|eb| granules::sift_cm_fold_close(src, eb))
    }
}
pub unsafe extern "C" fn sift_srcfold_finish(f: *mut SiftSrcFold) {
    unsafe { pg_global::call(|eb| granules::sift_cm_fold_scan_end(f, eb)) }
}
pub unsafe extern "C" fn sift_srcfold_unmatched(f: *mut SiftSrcFold) {
    unsafe { pg_global::call(|eb| granules::sift_cm_fold_finish(f, eb)) }
}
pub unsafe extern "C" fn sift_srcfold_arms(
    cohort: *mut sift_abi::handles::SiftAggFuseCohort,
    arms: *const sift_abi::handles::SiftAggScanArm,
    common: *const sift_abi::handles::SiftSrcFoldArgs,
    open: SiftSrcOpen,
    open_arg: *mut SiftSrcOpenArg,
) {
    unsafe { pg_global::result(|| srcfold_arms_driver(cohort, arms, common, open, open_arg)) }
}
pub unsafe extern "C" fn sift_srcfold_count_chunk(
    stats: *mut sift_abi::handles::SiftAggScanStats,
    bridge: *const sift_abi::handles::SiftTidBridge,
) {
    unsafe { granules::sift_cm_fold_chunk(stats, bridge) };
}
pub unsafe extern "C" fn sift_srcfold_scankey_quals(
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: c_int,
) -> *mut sift_abi::PgList {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            granules::sift_cm_fold_scan_quals(i64::from(nkeys), keys, index, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_srcfold_heap_quals(
    host: *mut sift_abi::HostRel,
    indexqual: *const sift_abi::PgList,
) -> *mut sift_abi::PgList {
    unsafe {
        pg_rs_call_out(host, ptr::null_mut(), |out, eb| {
            granules::sift_cm_fold_heap_quals(indexqual, host, out, eb)
        })
    }
}
unsafe extern "C" {
    pub fn sift_srcfold_joins_none(f: *const SiftSrcFold) -> bool;
    pub fn sift_srcfold_nsets(quals: *const sift_abi::handles::SiftAggVexpr) -> c_int;
    pub fn sift_srcfold_nranges(quals: *const sift_abi::handles::SiftAggVexpr, set: c_int)
    -> c_int;
}
