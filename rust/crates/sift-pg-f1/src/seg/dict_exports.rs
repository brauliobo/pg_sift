//! Segment dictionary accessors on `Segment` and callback entrypoints.
use crate::host::sift_cseg_dict_peek;
#[cfg(feature = "testing")]
use crate::seg::dict::sift_stream_dict_count;
use crate::seg::dict::{
    DICT_LAZY_RATIO, DICT_STREAM_PARSE_MAX, borrow_lookup, cseg_dict, dict_load, dict_look, dict_region, loaded_dict,
    look_bytes, look_lazy_left, lookup_entry,
};
use crate::seg::segment::Segment;
use crate::table::col::dict::{SiftCDictC, SiftColDictC, sift_cdict_view};
use core::cell::{Cell, RefCell};
use core::ffi::c_int;
use core::mem::ManuallyDrop;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, PgMemCtx};
use sift_pg_col::host::types::{DictLookup, StreamDict};
pub(crate) fn dict_stored(seg: Segment<'_>, col: c_int) -> Result<u64, SiftError> {
    if !seg.is_str(col) {
        return Ok(0);
    }
    let (_, len) = dict_region(seg, col)?;
    Ok(len)
}
pub(super) enum DictPeekResult<'s> {
    NotStr,
    Cached(&'s Cell<SiftCDictC>),
    Look(Option<&'s DictLookup<'s>>),
}
pub(super) fn dict_peek_or_look(seg: Segment<'_>, col: c_int) -> Result<DictPeekResult<'_>, SiftError> {
    if !seg.is_str(col) {
        return Ok(DictPeekResult::NotStr);
    }
    if let Some(dict) = loaded_dict(seg, col) {
        return Ok(DictPeekResult::Cached(dict));
    }
    // SAFETY: a cache hit pins the dictionary while the segment is open.
    let cached = unsafe {
        sift_cseg_dict_peek(core::ptr::from_ref(seg.record()).cast_mut().cast(), col)
            .cast::<Cell<SiftCDictC>>()
            .as_ref()
    };
    if let Some(dict) = cached {
        seg.change_leaf(col, |leaf| leaf.dict = Some(dict));
        return Ok(DictPeekResult::Cached(dict));
    }
    Ok(DictPeekResult::Look(lookup_entry(seg, col)?))
}
pub(crate) enum Dictionary<'s> {
    Parsed(&'s Cell<SiftCDictC>),
    Lazy(&'s DictLookup<'s>),
}
pub(crate) fn dict_stream(seg: Segment<'_>, col: c_int) -> Result<Option<Dictionary<'_>>, SiftError> {
    match dict_peek_or_look(seg, col)? {
        DictPeekResult::NotStr => return Ok(None),
        DictPeekResult::Cached(dict) => return Ok(Some(Dictionary::Parsed(dict))),
        DictPeekResult::Look(Some(owner)) => {
            let lr = borrow_lookup(owner);
            if lr.nbytes as usize + (lr.n as usize + 1) * 4 > DICT_STREAM_PARSE_MAX {
                return Ok(Some(Dictionary::Lazy(owner)));
            }
        }
        DictPeekResult::Look(None) => {}
    }
    let memory = PgMemCtx::growing(seg.memory(), c"sift_col stream dictionary")?;
    let dict = *dict_load(seg, col, memory.mcxt())?;
    let stream = if let Some(stream) = seg.leaf(col).stream {
        stream.dict.set(dict);
        stream
    } else {
        let stream = &*seg.memory().alloc(StreamDict { memory: RefCell::new(None), dict: Cell::new(dict) })?;
        seg.change_leaf(col, |leaf| leaf.stream = Some(stream));
        stream
    };
    stream.memory.replace(Some(ManuallyDrop::new(memory)));
    #[cfg(feature = "testing")]
    sift_stream_dict_count(1);
    Ok(Some(Dictionary::Parsed(&stream.dict)))
}
pub(crate) fn dict_counted(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    Ok(seg.is_str(col) && dict_look(seg, col)?.is_some_and(|l| l.cum_at != 0))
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
pub(crate) fn dict_full(owner: &DictLookup<'_>, view: &mut SiftColDictC) -> Result<(), SiftError> {
    let l = borrow_lookup(owner);
    let d = cseg_dict(Segment::for_lookup(&l), l.col)?;
    unsafe { sift_cdict_view(d.map_or(ptr::null(), |d| d.as_ptr().cast_const()), view.id, view) };
    Ok(())
}
pub(crate) unsafe fn dict_view_lazy(seg: Segment<'_>, col: c_int, view: &mut SiftColDictC) -> Result<bool, SiftError> {
    let DictPeekResult::Look(Some(look)) = dict_peek_or_look(seg, col)? else {
        return Ok(false);
    };
    if !look_lazy_left(&borrow_lookup(look)) {
        return Ok(false);
    }
    // SAFETY: the lookup lives in the segment context and the caller supplies the destination.
    unsafe { crate::leaf::pg::dict_count(ptr::from_mut(view).cast(), ptr::from_ref(look).cast_mut().cast()) };
    Ok(true)
}
pub(crate) fn dict_get<'a>(seg: Segment<'_>, col: c_int, code: u32, buf: &'a mut [u8]) -> Result<&'a [u8], SiftError> {
    let copy = |dst: &'a mut [u8], bytes: &[u8]| {
        let dst = dst
            .get_mut(..bytes.len())
            .ok_or_else(|| crate::seg::seg_corrupt(format!("String {code} of leaf {col} is too long.")))?;
        dst.copy_from_slice(bytes);
        Ok(&*dst)
    };
    if let Some(mut look) = dict_look(seg, col)?
        && loaded_dict(seg, col).is_none()
    {
        return copy(buf, look_bytes(&mut look, code)?);
    }
    with_entry(seg, col, code, |bytes| copy(buf, bytes))?
}
pub(crate) fn with_entry<T>(
    seg: Segment<'_>,
    col: c_int,
    code: u32,
    f: impl FnOnce(&[u8]) -> T,
) -> Result<T, SiftError> {
    let d = cseg_dict(seg, col)?.ok_or_else(|| crate::seg::seg_corrupt(format!("Leaf {col} has no dictionary.")))?;
    let dict = d.get();
    if code >= dict.n {
        return Err(crate::seg::seg_corrupt(format!("The dictionary of leaf {col} has no string {code}.")));
    }
    // SAFETY: the dictionary is pinned through the copy.
    Ok(f(unsafe { crate::table::views::CDictView::from_ref(&dict) }.entry_bytes(code)))
}
