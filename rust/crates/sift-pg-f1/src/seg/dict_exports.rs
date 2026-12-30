use crate::abi::bm::sift_r3_mcxt_create;
use crate::common::host_out;
use crate::host::sift_cseg_dict_peek;
#[cfg(feature = "testing")]
use crate::seg::dict::sift_stream_dict_count;
use crate::seg::dict::{
    DICT_LAZY_RATIO, DICT_STREAM_PARSE_MAX, cseg_dict_impl, dict_load_impl, look_code_str_impl,
    look_lazy_left, seg_dict_look_impl, seg_dict_region, sift_r3_set_lazy_view,
};
use crate::seg::{DictLookC, SiftColSegmentC};
use crate::table::col::api::SIFT_COLS_STR;
use crate::table::col::dict::{SiftCDictC, SiftColDictC, sift_cdict_view};
use crate::table::col::dict_order::sift_cdict_str;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

#[inline]
unsafe fn col_is_str(s: &SiftColSegmentC, col: c_int) -> bool {
    unsafe {
        let sc = &*s.schema;
        opt_slice(sc.cols, sc.ncols as usize)[col as usize].store == SIFT_COLS_STR
    }
}
/* ---------- FFI entrypoints ---------- */
pub unsafe fn sift_rs_cseg_dict_stored(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !col_is_str(&*seg, col) {
            *out = 0;
            return Ok(());
        }
        let (_, len) = seg_dict_region(seg, col)?;
        *out = len;
        Ok(())
    }
}
pub unsafe fn sift_rs_dict_load(
    seg: *mut SiftColSegmentC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    out: &mut *mut SiftCDictC,
) -> Result<(), sift_host::SiftError> {
    let d = unsafe { dict_load_impl(seg, col, mcxt)? };
    *out = d;
    Ok(())
}
pub unsafe fn sift_rs_cseg_dict(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut *mut SiftCDictC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let d = cseg_dict_impl(seg, col)?;
            *out = d;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub(super) enum DictPeekResult {
    NotStr,
    Cached(*mut SiftCDictC),
    Look(*mut DictLookC),
}
pub(super) unsafe fn dict_peek_or_look(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<DictPeekResult, sift_host::SiftError> {
    unsafe {
        let s = &*seg;
        if !col_is_str(s, col) {
            return Ok(DictPeekResult::NotStr);
        }
        let pv = &mut *s.priv_ptr;
        let ncols = (&*s.schema).ncols as usize;
        let dicts = opt_slice_mut(pv.dict, ncols);
        let c = col as usize;
        if dicts[c].is_null() {
            dicts[c] = sift_cseg_dict_peek(seg.cast(), col).cast();
        }
        let cached = dicts[c];
        if !cached.is_null() {
            return Ok(DictPeekResult::Cached(cached));
        }
        Ok(DictPeekResult::Look(seg_dict_look_impl(seg, col)?))
    }
}
pub unsafe fn sift_rs_cseg_dict_stream(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: &mut *mut SiftCDictC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &*seg;
        let pv = &mut *s.priv_ptr;
        let ncols = (&*s.schema).ncols as usize;
        let c = col as usize;
        match dict_peek_or_look(seg, col)? {
            DictPeekResult::NotStr => {
                *out = ptr::null_mut();
                return Ok(());
            }
            DictPeekResult::Cached(_) => {}
            DictPeekResult::Look(l) => {
                if !l.is_null() {
                    let lr = &mut *l;
                    let est = (lr.nbytes as usize) + ((lr.n as usize) + 1) * 4;
                    if est > DICT_STREAM_PARSE_MAX {
                        *out = &mut lr.stub;
                        return Ok(());
                    }
                }
                let cx: *mut HostMemCtx = host_out(ptr::null_mut(), |output, err| {
                    sift_r3_mcxt_create(
                        s.mcxt,
                        c"sift_col stream dictionary".as_ptr(),
                        false,
                        output,
                        err,
                    )
                })?;
                opt_slice_mut(pv.stream_cx, ncols)[c] = cx;
                opt_slice_mut(pv.dict, ncols)[c] = dict_load_impl(seg, col, cx)?;
                #[cfg(feature = "testing")]
                sift_stream_dict_count(1);
            }
        }
        *out = opt_slice(pv.dict, ncols)[c];
        Ok(())
    }
}
pub unsafe fn sift_rs_seg_dict_look(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: &mut *mut DictLookC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let l = seg_dict_look_impl(seg, col)?;
        *out = l;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_dict_counted(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ok = if !col_is_str(&*seg, col) {
            false
        } else {
            seg_dict_look_impl(seg, col)?
                .as_ref()
                .is_some_and(|lr| lr.cum_at != 0)
        };
        *out = ok;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_dict_hashed(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ok = if !col_is_str(&*seg, col) {
            false
        } else {
            seg_dict_look_impl(seg, col)?
                .as_ref()
                .is_some_and(|lr| lr.hash_at != 0)
        };
        *out = ok;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_dict_lazy(
    seg: *mut SiftColSegmentC,
    col: c_int,
    want: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let l = match dict_peek_or_look(seg, col)? {
            DictPeekResult::Look(l) if !l.is_null() => l,
            _ => {
                *out = false;
                return Ok(());
            }
        };
        let lr = &mut *l;
        if (u64::from(lr.reads) + u64::from(want)) * DICT_LAZY_RATIO >= u64::from(lr.n) {
            *out = false;
            return Ok(());
        }
        lr.reads += want;
        *out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_lazy_get(
    gctx: *const DictLookC,
    code: u32,
    len: *mut u32,
    buf: *mut c_char,
    out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let l = gctx as *mut DictLookC;
        let lr = &*l;
        let p = if !look_lazy_left(lr) {
            let d = cseg_dict_impl(lr.seg, lr.col)?;
            sift_cdict_str(d, code, len)
        } else {
            look_code_str_impl(l, code, len, buf)?
        };
        *out = p;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_dict_full(
    gctx: *const DictLookC,
    self_view: *mut SiftColDictC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (l, id) = (&*gctx, (&*self_view).id);
        let d = cseg_dict_impl(l.seg, l.col)?;
        sift_cdict_view(d, id, self_view);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_dict_view_lazy(
    seg: *mut SiftColSegmentC,
    col: c_int,
    view: *mut SiftColDictC,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let l = match dict_peek_or_look(seg, col)? {
            DictPeekResult::Look(l) if !l.is_null() && look_lazy_left(&*l) => l,
            _ => {
                *out = false;
                return Ok(());
            }
        };
        sift_r3_set_lazy_view(l, view);
        *out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_dict_get(
    seg: *mut SiftColSegmentC,
    col: c_int,
    code: u32,
    len: &mut u32,
    buf: *mut c_char,
    out: *mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let l = seg_dict_look_impl(seg, col)?;
        let s = &*seg;
        let ncols = (&*s.schema).ncols as usize;
        let cached = !opt_slice((&*s.priv_ptr).dict, ncols)[col as usize].is_null();
        let p = if l.is_null() || cached {
            let d = cseg_dict_impl(seg, col)?;
            sift_cdict_str(d, code, len)
        } else {
            look_code_str_impl(l, code, len, buf)?
        };
        *out = p;
        Ok(())
    }
}
