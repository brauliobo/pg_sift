use crate::guard::{opt_slice, run_ffi};
use crate::host::types::agg::{CSiftBatchSel, CSiftVec};
use crate::leaves::granules;
use crate::pg_rs_call_out;
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::handles::{
    SiftAggBatch, SiftAggBq, SiftAggInput, SiftAggSource, SiftAggVexpr, SiftSrcFold, SiftSrcFoldArgs, SiftSrcOpenArg,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::src_fold::{FoldRaiseKind, SrcFoldState, VEC_WORDS};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::sys::root::col::sift_rs_srcfold_and_gate;
pub type SiftSrcOpen = unsafe extern "C" fn(
    *mut SiftSrcOpenArg,
    *const SiftAggInput,
    *const SiftAggVexpr,
    *const SiftAggBq,
) -> *mut SiftAggSource;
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
            let s = st.as_mut().ok_or_else(|| SiftError::invalid("null SrcFoldState"))?;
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
struct SourceFoldInput<'a> {
    fold: &'a SiftSrcFold,
    batch: granules::CmFoldBatch,
    columns: granules::CmFoldColumns,
    state: &'a mut SrcFoldState,
    source: &'a [CSiftVec],
    tags: &'a [u64],
}
impl<'a> SourceFoldInput<'a> {
    /// The fold owns the batch until emission. State, selection, scratch and all vector slots
    /// remain valid and exclusively available to the driver throughout that time.
    fn new(fold: &'a SiftSrcFold, input: &'a SiftAggBatch, batch: granules::CmFoldBatch) -> Self {
        unsafe {
            let columns = granules::sift_cm_fold_columns(fold.as_ptr(), input);
            let source = opt_slice(columns.columns, batch.ncols.max(0) as usize);
            let tags = if columns.raises.is_null() { &[] } else { opt_slice(columns.tags, batch.rows as usize) };
            let state = &mut *batch.state.cast::<SrcFoldState>();
            Self { fold, batch, columns, state, source, tags }
        }
    }

    fn load_vecs(&mut self) -> Result<(), SiftError> {
        for c in &self.state.cols {
            let slot = c.slot as usize;
            let mut value = *self.source.get(slot).ok_or_else(|| SiftError::invariant("missing fold column"))?;
            value.clear_sel();
            // SAFETY: the fold has a destination for each input column. C reads it after the write.
            unsafe {
                self.batch.vectors.add(slot).write(value);
                if !c.nan_ok {
                    host_result!(granules::sift_cm_fold_refuse_nan(self.fold.as_ptr(), slot as u64))?;
                }
            }
        }
        Ok(())
    }

    fn take_raises(&mut self, want: FoldRaiseKind, rows: &[u64]) -> Result<(), SiftError> {
        let state = &mut *self.state;
        let words = (self.batch.rows as usize).div_ceil(64).min(VEC_WORDS);
        let mut hit = [0u64; VEC_WORDS];
        // SAFETY: raises and scratch belong to this batch. Union reads the current selection,
        // so borrow it for mutation only after the last union.
        unsafe {
            let raises = opt_slice(self.columns.raises, self.batch.ncols.max(0) as usize);
            for (i, &rp) in raises.iter().enumerate() {
                if rp.is_null() || state.raise_kind(i as i32) != want {
                    continue;
                }
                let cast = if want == FoldRaiseKind::Gated {
                    let gates = state.col_by_slot(i as i32).map_or(0, |c| c.gates);
                    host_result!(granules::sift_cm_fold_union_rows(self.fold.as_ptr(), gates))?;
                    opt_slice(self.columns.scratch, words)
                } else {
                    rows
                };
                state.scan_raises_col(
                    cast,
                    opt_slice(rp, words),
                    &mut hit,
                    self.tags,
                    words,
                    i as i32,
                    want == FoldRaiseKind::Where,
                );
            }
            let b = &mut *self.batch.selection;
            let left = SrcFoldState::clear_hits(&mut b.mask, &hit, words);
            b.all_active &= left == b.n_active;
            b.n_active = left;
        }
        Ok(())
    }
}

fn begin_batch(b: &mut CSiftBatchSel, mask: Option<&[u64]>, n_raw: u16) -> u16 {
    b.n_raw = n_raw;
    let active = SrcFoldState::init_batch_mask(&mut b.mask, mask, n_raw);
    b.n_active = active;
    b.all_active = active == n_raw;
    b.has_sel = false;
    active
}
fn srcfold_new_driver(args: &SiftSrcFoldArgs, cx: McxtRef<'_>) -> Result<*mut SiftSrcFold, SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let (rs, own) = sift_pg_base::pg::mcxt::pg_own_box(cx.as_ptr(), SrcFoldState::new())?;
        let (fold, old_cx, count_only) = {
            let mut fold = Default::default();
            let mut old_cx = Default::default();
            let mut count_only = Default::default();
            host_result!(granules::sift_cm_fold_create(
                args,
                cx.as_ptr(),
                rs.cast(),
                own,
                &mut fold,
                &mut old_cx,
                &mut count_only
            ))
            .map(|()| (fold, old_cx, count_only))
        }?;
        let rs_ref = &mut *rs;
        let mut has_bq = false;
        if !count_only {
            has_bq = host_out(Default::default(), |bound, eb| granules::sift_cm_fold_bind(fold, bound, eb))?;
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
fn srcfold_batch_driver(fold: &SiftSrcFold, batch: &SiftAggBatch) -> Result<(), SiftError> {
    unsafe {
        let f = fold.as_ptr();
        let info = granules::sift_cm_fold_batch(f, batch);
        let bs = info.selection;
        let n = info.rows as u16;
        let words = usize::from(n).div_ceil(64).min(VEC_WORDS);
        let mask = (!info.mask.is_null()).then(|| opt_slice(info.mask, words));
        let active = begin_batch(&mut *bs, mask, n);
        if active == 0 {
            return Ok(());
        }
        if info.count_only {
            return host_result!(granules::sift_cm_fold_count(f, u64::from(active)));
        }
        let mut input = SourceFoldInput::new(fold, batch, info);
        let raises = !input.columns.raises.is_null();
        input.load_vecs()?;
        if input.batch.prefix {
            host_result!(granules::sift_cm_fold_prefix(f))?;
        }
        if raises {
            let mut uncast = *bs;
            if input.columns.uncast {
                host_result!(granules::sift_cm_fold_uncast(f, &mut uncast))?;
            }
            input.take_raises(FoldRaiseKind::Where, &uncast.mask)?;
        }
        if input.batch.qualified {
            host_result!(granules::sift_cm_fold_filter(f))?;
        }
        if raises {
            let rows = (*bs).mask;
            input.take_raises(FoldRaiseKind::Read, &rows)?;
        }
        if input.batch.gated && (*bs).n_active > 0 {
            let mut allowed = [0u64; SIFT_VEC_WORDS];
            host_result!(granules::sift_cm_fold_gate(f, allowed.as_mut_ptr()))?;
            let b = &mut *bs;
            b.n_active = sift_rs_srcfold_and_gate(&mut b.mask, &allowed);
            b.all_active = b.n_active == b.n_raw;
        }
        if (*bs).n_active == 0 {
            return Ok(());
        }
        host_result!(granules::sift_cm_fold_derive(f))?;
        if raises {
            input.take_raises(FoldRaiseKind::Gated, &[])?;
        }
        host_result!(granules::sift_cm_fold_emit(f, u64::from(n)))
    }
}
fn srcfold_open_driver(
    f: &SiftSrcFold,
    open_fn: SiftSrcOpen,
    open_arg: Option<&SiftSrcOpenArg>,
) -> Result<*mut SiftAggSource, SiftError> {
    unsafe {
        let c_res = granules::sift_cm_fold_state(f.as_ptr());
        let state = &mut *c_res.cast::<SrcFoldState>();
        state.reset_seen();
        let mut o_res = ptr::null_mut();
        host_result!(granules::sift_cm_fold_open(
            f.as_ptr(),
            open_fn,
            open_arg.map_or(ptr::null_mut(), SiftSrcOpenArg::as_ptr),
            &mut o_res
        ))?;
        Ok(o_res)
    }
}
fn srcfold_drain_driver(f: &SiftSrcFold, src: &SiftAggSource) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fold_drain_info = granules::sift_cm_fold_drain_info(f.as_ptr());
        if fold_drain_info.no_joins {
            return Ok(());
        }
        let rs = &mut *fold_drain_info.state.cast::<SrcFoldState>();
        let (has_raise, rcol, rtag) = (rs.raising, rs.raise_col, rs.raise_tag);
        let mut cur = [0u64; 10];
        let mut st = [0u64; 10];
        let mut post_res: bool = false;
        host_result!(granules::sift_cm_fold_counts(
            f.as_ptr(),
            src.as_ptr(),
            has_raise,
            i64::from(rcol),
            rtag,
            st.as_mut_ptr(),
            cur.as_mut_ptr(),
            &mut post_res
        ))?;
        if post_res {
            rs.add_gran_deltas(&mut st, &cur);
            granules::sift_cm_fold_update_stats(f.as_ptr(), st.as_ptr());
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
            *o = srcfold_new_driver(&*a, McxtRef::from_raw(cx))?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_srcfold_batch(f: Option<&SiftSrcFold>, b: Option<&sift_abi::handles::SiftAggBatch>) {
    let (Some(f), Some(b)) = (f, b) else { return };
    crate::common::global_entry(|| srcfold_batch_driver(f, b));
}
pub unsafe extern "C" fn sift_srcfold_open(
    f: *mut SiftSrcFold,
    open: SiftSrcOpen,
    open_arg: *mut SiftSrcOpenArg,
) -> *mut SiftAggSource {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |o| {
            *o = srcfold_open_driver(&*f, open, open_arg.as_ref())?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_srcfold_drain(f: Option<&SiftSrcFold>, src: Option<&SiftAggSource>) {
    let (Some(f), Some(src)) = (f, src) else { return };
    unsafe {
        if sift_srcfold_joins_none(f) {
            return;
        }
        pg_global::result(|| {
            host_result!(granules::sift_cm_fold_drain(f.as_ptr(), src.as_ptr()))?;
            srcfold_drain_driver(f, src)
        })
    }
}
pub unsafe extern "C" fn sift_srcfold_run(f: *mut SiftSrcFold, open: SiftSrcOpen, open_arg: *mut SiftSrcOpenArg) {
    unsafe {
        if sift_srcfold_joins_none(f) {
            return;
        }
        let src = sift_srcfold_open(f, open, open_arg);
        sift_srcfold_drain(f.as_ref(), src.as_ref());
        pg_global::call(|eb| granules::sift_cm_fold_close(src, eb))
    }
}
pub extern "C" fn sift_srcfold_finish(f: Option<&SiftSrcFold>) {
    let Some(f) = f else { return };
    unsafe { pg_global::call(|eb| granules::sift_cm_fold_scan_end(ptr::from_ref(f).cast_mut(), eb)) }
}
pub extern "C" fn sift_srcfold_unmatched(f: Option<&SiftSrcFold>) {
    let Some(f) = f else { return };
    unsafe { pg_global::call(|eb| granules::sift_cm_fold_finish(ptr::from_ref(f).cast_mut(), eb)) }
}
pub unsafe extern "C" fn sift_srcfold_arms(
    cohort: *mut sift_abi::handles::SiftAggFuseCohort,
    arms: *const sift_abi::handles::SiftAggScanArm,
    common: *const sift_abi::handles::SiftSrcFoldArgs,
    open: SiftSrcOpen,
    open_arg: *mut SiftSrcOpenArg,
) {
    unsafe {
        pg_global::result(|| {
            for i in 0..granules::sift_cm_fold_arm_count(cohort) {
                host_result!(granules::sift_cm_fold_arm(arms, i, common, open, open_arg))?;
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_srcfold_count_chunk(
    stats: Option<&mut sift_abi::handles::SiftAggScanStats>,
    bridge: Option<&sift_abi::handles::SiftTidBridge>,
) {
    let (Some(stats), Some(bridge)) = (stats, bridge) else { return };
    unsafe { granules::sift_cm_fold_chunk(ptr::from_mut(stats), ptr::from_ref(bridge)) };
}
pub unsafe extern "C" fn sift_srcfold_scankey_quals(
    index: *mut HostRel,
    keys: *mut sift_pg_base::sys::pg::ScanKeyData,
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
        pg_rs_call_out(host, ptr::null_mut(), |out, eb| granules::sift_cm_fold_heap_quals(indexqual, host, out, eb))
    }
}
unsafe extern "C" {
    pub fn sift_srcfold_joins_none(f: *const SiftSrcFold) -> bool;
    pub fn sift_srcfold_nsets(quals: *const sift_abi::handles::SiftAggVexpr) -> c_int;
    pub fn sift_srcfold_nranges(quals: *const sift_abi::handles::SiftAggVexpr, set: c_int) -> c_int;
}

#[test]
fn batch_selection_masks_tail_and_clears_previous_rows() {
    use sift_pg_base::zero::FromZeros;
    let mut batch = CSiftBatchSel::new_zeroed();
    assert_eq!(begin_batch(&mut batch, None, 129), 129);
    assert!(batch.all_active);
    batch.has_sel = true;
    assert_eq!(begin_batch(&mut batch, Some(&[2, u64::MAX]), 65), 2);
    assert_eq!(&batch.mask[..3], &[2, 1, 0]);
    assert!(!batch.has_sel && !batch.all_active);
    assert_eq!(begin_batch(&mut batch, None, 0), 0);
    assert!(batch.mask.iter().all(|&word| word == 0));
}
