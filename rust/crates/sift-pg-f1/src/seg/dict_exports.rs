//! Segment dictionary accessors on `Segment` and callback entrypoints.
use crate::abi::bm::sift_r3_mcxt_create;
use crate::host::sift_cseg_dict_peek;
use crate::seg::DictLookC;
#[cfg(feature = "testing")]
use crate::seg::dict::sift_stream_dict_count;
use crate::seg::dict::{
    DICT_LAZY_RATIO, DICT_STREAM_PARSE_MAX, borrow_lookup, cseg_dict, dict_load, dict_look, dict_region, look_bytes,
    look_lazy_left, lookup_entry, lookup_stub, sift_r3_set_lazy_view,
};
use crate::seg::segment::Segment;
use crate::table::col::dict::{SiftCDictC, SiftColDictC, sift_cdict_view};
use crate::table::col::dict_order::sift_cdict_str;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::host::types::DictLookup;
pub(crate) fn dict_stored(seg: Segment<'_>, col: c_int) -> Result<u64, SiftError> {
    if !seg.is_str(col) {
        return Ok(0);
    }
    let (_, len) = dict_region(seg, col)?;
    Ok(len)
}
pub(super) enum DictPeekResult<'s> {
    NotStr,
    Cached(*mut SiftCDictC),
    Look(Option<&'s DictLookup>),
}
pub(super) fn dict_peek_or_look(seg: Segment<'_>, col: c_int) -> Result<DictPeekResult<'_>, SiftError> {
    if !seg.is_str(col) {
        return Ok(DictPeekResult::NotStr);
    }
    if seg.leaf(col).dict.is_null() {
        // SAFETY: `seg` is an open segment.
        let dict = unsafe { sift_cseg_dict_peek(seg.as_ptr().cast(), col).cast() };
        seg.change_leaf(col, |leaf| leaf.dict = dict);
    }
    let cached = seg.leaf(col).dict;
    if !cached.is_null() {
        return Ok(DictPeekResult::Cached(cached));
    }
    Ok(DictPeekResult::Look(lookup_entry(seg, col)?))
}
pub(crate) fn dict_stream(seg: Segment<'_>, col: c_int) -> Result<*mut SiftCDictC, SiftError> {
    match dict_peek_or_look(seg, col)? {
        DictPeekResult::NotStr => return Ok(ptr::null_mut()),
        DictPeekResult::Cached(_) => {}
        DictPeekResult::Look(l) => {
            if let Some(owner) = l {
                let lr = borrow_lookup(owner);
                let est = (lr.nbytes as usize) + ((lr.n as usize) + 1) * 4;
                if est > DICT_STREAM_PARSE_MAX {
                    return Ok(lookup_stub(owner));
                }
            }
            // SAFETY: `seg.mcxt` is live; `cx` is stored in `leaf.stream_cx` and deleted by `cseg_dict_release`.
            let cx: *mut HostMemCtx = unsafe { sift_r3_mcxt_create(seg.mcxt, c"sift_col stream dictionary", false)? };
            seg.change_leaf(col, |leaf| leaf.stream_cx = cx);
            // SAFETY: `cx` is live until `cseg_dict_release`.
            let dict = dict_load(seg, col, unsafe { McxtRef::from_raw(cx) })?;
            seg.change_leaf(col, |leaf| leaf.dict = dict);
            #[cfg(feature = "testing")]
            sift_stream_dict_count(1);
        }
    }
    Ok(seg.leaf(col).dict)
}
fn dict_look_has(seg: Segment<'_>, col: c_int, pred: impl FnOnce(&DictLookC) -> bool) -> Result<bool, SiftError> {
    if !seg.is_str(col) {
        return Ok(false);
    }
    Ok(dict_look(seg, col)?.as_deref().is_some_and(pred))
}
pub(crate) fn dict_counted(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    dict_look_has(seg, col, |lr| lr.cum_at != 0)
}
pub(crate) fn dict_hashed(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    dict_look_has(seg, col, |lr| lr.hash_at != 0)
}
pub(crate) fn dict_lazy(seg: Segment<'_>, col: c_int, want: u32) -> Result<bool, SiftError> {
    let DictPeekResult::Look(Some(owner)) = dict_peek_or_look(seg, col)? else {
        return Ok(false);
    };
    let mut lr = borrow_lookup(owner);
    if (u64::from(lr.reads) + u64::from(want)) * DICT_LAZY_RATIO >= u64::from(lr.n) {
        return Ok(false);
    }
    lr.reads += want;
    Ok(true)
}
unsafe fn copy_entry(
    l: &mut DictLookC,
    code: u32,
    len: &mut u32,
    buf: *mut c_char,
) -> Result<*const c_char, SiftError> {
    let bytes = unsafe { look_bytes(l, code)? };
    *len = bytes.len() as u32;
    unsafe { sift_pg_base::guard::write_slice(buf.cast(), bytes) };
    Ok(buf)
}
pub unsafe fn sift_rs_lazy_get(
    gctx: *const DictLookup,
    code: u32,
    len: *mut u32,
    buf: *mut c_char,
    out: &mut *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let lr = &mut *borrow_lookup(&*gctx);
        let p = if !look_lazy_left(lr) {
            let d = cseg_dict(Segment::from_raw(lr.seg), lr.col)?;
            sift_cdict_str(d, code, len)
        } else {
            copy_entry(lr, code, &mut *len, buf)?
        };
        *out = p;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_dict_full(gctx: *const DictLookup, self_view: *mut SiftColDictC) -> Result<(), SiftError> {
    unsafe {
        let (l, id) = (borrow_lookup(&*gctx), (&*self_view).id);
        let d = cseg_dict(Segment::from_raw(l.seg), l.col)?;
        sift_cdict_view(d, id, self_view);
        Ok(())
    }
}
pub(crate) unsafe fn dict_view_lazy(seg: Segment<'_>, col: c_int, view: *mut SiftColDictC) -> Result<bool, SiftError> {
    let DictPeekResult::Look(Some(look)) = dict_peek_or_look(seg, col)? else {
        return Ok(false);
    };
    if !look_lazy_left(&borrow_lookup(look)) {
        return Ok(false);
    }
    // SAFETY: the lookup lives in the segment context and the caller supplies the destination.
    unsafe { sift_r3_set_lazy_view(ptr::from_ref(look).cast_mut().cast(), view) };
    Ok(true)
}
pub(crate) unsafe fn dict_get(
    seg: Segment<'_>,
    col: c_int,
    code: u32,
    len: &mut u32,
    buf: *mut c_char,
) -> Result<*const c_char, SiftError> {
    if let Some(mut look) = dict_look(seg, col)?
        && seg.leaf(col).dict.is_null()
    {
        return unsafe { copy_entry(&mut look, code, len, buf) };
    }
    let d = cseg_dict(seg, col)?;
    Ok(unsafe { sift_cdict_str(d, code, len) })
}
