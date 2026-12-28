use super::host_cb::{PgHost, PgOpCb};
use crate::guard::opt_slice;
use crate::guard::run_ffi;
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::src_fold::AddOrFindColArgs;
use sift_col_am::src_fold::{FoldRaiseKind, SrcFoldState, VEC_WORDS};
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
pub fn sift_rs_srcfold_state_new() -> *mut c_void {
    Box::into_raw(Box::new(SrcFoldState::new())).cast::<c_void>()
}
pub unsafe fn sift_rs_srcfold_state_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<SrcFoldState>()) };
    }
}
pub unsafe extern "C" fn sift_rs_srcfold_add_col(
    st: *mut c_void,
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
            let s = (st.cast::<SrcFoldState>().as_mut())
                .ok_or_else(|| SiftError::invalid("null SrcFoldState"))?;
            let (slot, is_new) = s.add_or_find_col(AddOrFindColArgs {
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
                next_slot,
            })?;
            sift_pg_base::guard::write_opt(slot_out, slot);
            sift_pg_base::guard::write_opt(is_new_out, is_new);
            Ok(())
        };
        run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_srcfold_set_flags(st: *mut c_void, count_only: bool, has_bq: bool) {
    if let Some(s) = unsafe { st.cast::<SrcFoldState>().as_mut() } {
        s.count_only = count_only;
        s.has_bq = has_bq;
    }
}
pub unsafe fn sift_rs_srcfold_any_gated(st: *const c_void) -> bool {
    unsafe { st.cast::<SrcFoldState>().as_ref() }.is_some_and(SrcFoldState::any_gated)
}
pub unsafe fn sift_rs_srcfold_reset_seen(st: *mut c_void) {
    if let Some(s) = unsafe { st.cast::<SrcFoldState>().as_mut() } {
        s.reset_seen();
    }
}
pub unsafe fn sift_rs_srcfold_merge_gran(st: *mut c_void, stats: *mut u64, cur: *const u64) {
    unsafe {
        if let Some(s) = st.cast::<SrcFoldState>().as_mut() {
            let st_arr = &mut *(stats.cast::<[u64; 10]>());
            let cur_arr = &*(cur.cast::<[u64; 10]>());
            s.add_gran_deltas(st_arr, cur_arr);
        }
    }
}
pub unsafe fn sift_rs_srcfold_get_raise(
    st: *const c_void,
    col_out: *mut c_int,
    tag_out: *mut u64,
) -> bool {
    unsafe {
        let Some(s) = st.cast::<SrcFoldState>().as_ref() else {
            return false;
        };
        {
            if let Some(p) = col_out.as_mut() {
                *p = s.raise_col;
            }
            if let Some(p) = tag_out.as_mut() {
                *p = s.raise_tag;
            }
        }
        s.raising
    }
}
#[derive(Debug)]
pub struct SiftRsSrcfoldTakeRaisesArgs {
    pub st: *mut c_void,
    pub bs: *mut CSiftBatchSel,
    pub raises: *const *const u64,
    pub ncols: c_int,
    pub kind: c_int,
    pub rows: *const u64,
    pub tags: *const u64,
    pub gated_scratch: *mut u64,
    pub ctx: *mut c_void,
    pub cb: PgOpCb,
}
pub unsafe fn sift_rs_srcfold_take_raises(
    SiftRsSrcfoldTakeRaisesArgs {
        st,
        bs,
        raises,
        ncols,
        kind,
        rows,
        tags,
        gated_scratch,
        ctx,
        cb,
    }: SiftRsSrcfoldTakeRaisesArgs,
) -> Result<(), SiftError> {
    unsafe {
        let (s, b) = (st.cast::<SrcFoldState>().as_mut(), bs.as_mut());
        let (Some(s), Some(b)) = (s, b) else {
            return Ok(());
        };
        let want = match kind {
            0 => FoldRaiseKind::Where,
            1 => FoldRaiseKind::Read,
            _ => FoldRaiseKind::Gated,
        };
        let words = usize::from(b.n_raw).div_ceil(64).min(VEC_WORDS);
        let nc = ncols.max(0) as usize;
        let (r_ptrs, tag_sl) = (opt_slice(raises, nc), opt_slice(tags, usize::from(b.n_raw)));
        let host = PgHost::new(ctx, cb);
        let mut hit = [0u64; VEC_WORDS];
        for (i, &rp) in r_ptrs.iter().enumerate() {
            if rp.is_null() || s.raise_kind(i as i32) != want {
                continue;
            }
            let cast_ptr = if want == FoldRaiseKind::Gated {
                let gates = s.col_by_slot(i as i32).map_or(0, |c| c.gates);
                let _ = host.call(1, gates, 0, 0)?;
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
pub unsafe fn sift_rs_srcfold_load_vecs(
    st: *const c_void,
    dst_vecs: *mut CSiftVec,
    src_vecs: *const CSiftVec,
    ctx: *mut c_void,
    cb: PgOpCb,
) -> Result<(), SiftError> {
    unsafe {
        let s = (st.cast::<SrcFoldState>().as_ref())
            .ok_or_else(|| SiftError::invalid("null SrcFoldState"))?;
        let host = PgHost::new(ctx, cb);
        for c in &s.cols {
            let slot = c.slot as usize;
            let dst = dst_vecs.add(slot);
            *dst = *src_vecs.add(slot);
            (*dst).sel = core::ptr::null_mut();
            if !c.nan_ok {
                let _ = host.call(2, slot as u64, 0, 0)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_srcfold_begin_batch(
    bs: *mut CSiftBatchSel,
    src_mask: *const u64,
    n_raw: u16,
) -> u16 {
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
