use super::host::{alloc_aligned, alloc_typed, pg_pfree};
use super::seg_abi::{
    CDocMap, CLive2, CSiftSegHeaderData, CSiftStreamReader, SIFT_ATTR_MAXCOLS, SIFT_BM25_SEGFMT_MAX, SIFT_MAX_FIELDS,
    SIFT_SEC_DICT, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEG_DIRTY, SIFT_SEGFMT_F21, SIFT_SEGFMT_FMT11,
    SIFT_SEGFMT_LIVEROWS, SIFT_SEGFMT_RANKBITS, SIFT_SIMD_ALIGN, seg_bad_format_err, seg_corrupt_hdr, seg_corrupt_msg,
    seg_read_header, seg_sr_init, seg_sr_read, seg_sr_release,
};
use crate::SiftSegEntry;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_SEG_IMMUTABLE};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftSegment {
    index: *mut sift_abi::HostRel,
    pub entry: SiftSegEntry,
    hdr: *mut CSiftSegHeaderData,
    pub sr: CSiftStreamReader,
    pub dict: *mut crate::dict::SegDict,
    mcxt: Option<ptr::NonNull<HostMemCtx>>,
    pub docmap: *mut CDocMap,
    pub live: *mut core::ffi::c_void,
    pub l2: *mut CLive2,
    pub first_live: u64,
    pub fmt: u8,
    pub uncached: bool,
}
impl CSiftSegment {
    pub(crate) fn context(&self) -> Option<&HostMemCtx> {
        self.mcxt.map(|cx| unsafe { cx.as_ref() })
    }

    pub(crate) const fn header(&self) -> &CSiftSegHeaderData {
        // SAFETY: open_segment installs the immutable header in the same memory context.
        unsafe { &*self.hdr }
    }
    pub(crate) const fn index(&self) -> &HostRel {
        // SAFETY: open_segment borrows the relation for the lifetime of the segment.
        unsafe { &*self.index }
    }

    /// # Safety
    /// The segment must be open and no other borrow of its dictionary may be live.
    pub(crate) unsafe fn dict_mut(&mut self) -> &mut crate::dict::SegDict {
        // SAFETY: an open segment owns an initialized dictionary.
        unsafe { &mut *self.dict }
    }
}
mod attrs;
mod docmap;
mod rows;
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
pub(crate) use attrs::attr_block_get;
pub use attrs::sift_seg_attr_page_mask;
pub(crate) use attrs::{attr_excludes, attr_ncols, block_attr};
#[cfg(feature = "host-pg")]
pub(crate) use docmap::note_sb_dirty;
pub(crate) use docmap::{docmap_rs, docref_rs, index_sb_rs, load_sb_rs};
pub(crate) use rows::{
    dl_row_rs, field_block, indexed_rs, loaded_rs, seg_block_dl_rs, seg_docs_next_rs, seg_docs_rs, seg_field_sums_rs,
    seg_nfields_rs, seg_page_rs, seg_sb_dirty_rs,
};
pub(super) const ATTR_POINT_READS: c_int = 16;
pub(super) const ATTR_POINT_MIN: usize = 8192;
#[cold]
#[inline(never)]
pub(crate) unsafe fn seg_corrupt_err(seg: &CSiftSegment, msg: &core::ffi::CStr) -> SiftError {
    match unsafe { seg_corrupt_msg(seg.index(), seg.entry.seg_gen, msg) } {
        Err(e) => e,
        Ok(()) => SiftError::corrupt_index(msg.to_string_lossy()),
    }
}
pub(super) unsafe fn seg_read_rs(
    seg: &mut CSiftSegment,
    off: u64,
    _len: usize,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    seg_sr_read(&mut seg.sr, off, dst)
}
pub(super) unsafe fn window_grow<'a, T>(
    mcxt: Option<&'a sift_abi::HostMemCtx>,
    old: &mut [core::mem::MaybeUninit<T>],
    need: usize,
    pad: usize,
) -> Result<&'a mut [core::mem::MaybeUninit<T>], SiftError> {
    let new = unsafe { alloc_aligned::<T>(mcxt, need.saturating_add(pad), SIFT_SIMD_ALIGN, false)? };
    if !old.is_empty() {
        unsafe { pg_pfree(old.as_mut_ptr()) };
    }
    Ok(new)
}
pub fn sift_seg_init() {}
pub unsafe fn sift_seg_release_sb(seg: &mut CSiftSegment) {
    unsafe {
        let seg = &mut *seg;
        if !seg.docmap.is_null() {
            let dm = &mut *seg.docmap;
            crate::guard::free_opt(core::mem::take(&mut dm.ix));
            crate::guard::free_opt(core::mem::take(&mut dm.rec));
            crate::guard::free_opt(core::mem::take(&mut dm.om));
            crate::guard::free_opt(core::mem::take(&mut dm.live_om));
            crate::guard::free_opt(core::mem::take(&mut dm.xdl));
            crate::guard::free_opt(core::mem::take(&mut dm.live_bits));
            crate::guard::free_opt(core::mem::take(&mut dm.frec));
            dm.reccap = 0;
            dm.live_cap = 0;
            dm.xcap = 0;
            dm.freccap = 0;
            for f in 0..SIFT_MAX_FIELDS {
                crate::guard::free_opt(core::mem::take(&mut dm.fxdl[f]));
                dm.fxcap[f] = 0;
                dm.fxsb[f] = -1;
            }
            for c in 0..SIFT_ATTR_MAXCOLS {
                crate::guard::free_opt(core::mem::take(&mut dm.arec[c]));
                dm.arecap[c] = 0;
                dm.acur[c] = -1;
            }
            dm.cur = -1;
            dm.indexed = false;
            dm.live_ok = false;
            dm.live_om_ok = false;
        }
        if !seg.l2.is_null() {
            let l2 = &mut *seg.l2;
            crate::guard::free_opt(core::mem::take(&mut l2.rbuf));
            l2.rcap = 0;
            l2.rok = false;
        }
    }
}
pub unsafe fn sift_seg_close(seg: &mut CSiftSegment) {
    unsafe {
        seg_sr_release(&mut seg.sr);
        if seg.uncached {
            sift_seg_release_sb(seg);
        }
    }
}
/// # Safety
/// The context must remain live without resets for the lifetime of the segment.
pub(crate) unsafe fn open_segment<'cx>(
    index: &'cx HostRel,
    entry: &SiftSegEntry,
    mcxt: &'cx HostMemCtx,
    once: bool,
) -> Result<&'cx mut CSiftSegment, SiftError> {
    unsafe {
        let _old_mcxt = crate::dispatch::switch_context(Some(mcxt));
        let mcxt = Some(mcxt);
        let raw = alloc_typed::<CSiftSegment>(mcxt, 1, true, false)?.as_mut_ptr().cast::<CSiftSegment>();
        let seg = &mut *raw;
        let ent = *entry;
        seg.index = index.as_ptr();
        seg.entry = ent;
        seg.mcxt = mcxt.map(ptr::NonNull::from);
        seg.fmt = ent.format.max(SIFT_SEGFMT_RANKBITS);
        if ent.kind != SIFT_SEG_IMMUTABLE {
            return Err(seg_corrupt_err(seg, c"The segment is not immutable."));
        }
        if ent.format > SIFT_BM25_SEGFMT_MAX {
            seg_bad_format_err(index, ent.format, SIFT_BM25_SEGFMT_MAX)?;
        }
        seg.hdr = seg_read_header(index.as_ptr(), entry)?;
        seg.uncached = once;
        let h = &*seg.hdr;
        let avg_ok = h.avgdl_ref > 0.0 || (h.avgdl_ref == 0.0 && h.sum_dl == 0);
        if h.seg_gen != ent.seg_gen
            || h.ndocs != ent.ndocs
            || h.sum_dl != ent.sum_dl
            || h.ndocs == 0
            || h.sb_lo != ent.sb_lo
            || h.sb_hi != ent.sb_hi
            || h.sb_lo > h.sb_hi
            || !avg_ok
            || h.live_npages == 0
        {
            seg_corrupt_hdr(index, seg.entry.seg_gen, h.seg_gen, h.ndocs, h.sb_lo, h.sb_hi, h.avgdl_ref)?;
        }
        let ext_ptr = (&raw const (*seg.hdr).nextents).add(1).cast();
        seg_sr_init(&raw mut seg.sr, index.as_ptr(), ext_ptr, h.nextents as i32, ent.seg_gen)?;
        let (size, s) = (u64::from(seg.sr.npages) * (SIFT_PAGE_PAYLOAD as u64), &h.sections);
        if s[SIFT_SEC_DOCMAP].off != 0
            || s[SIFT_SEC_DOCMAP].len < size_of::<u32>() as u64
            || s[SIFT_SEC_POSTINGS].off != s[SIFT_SEC_DOCMAP].len
            || s[SIFT_SEC_DICT].off != s[SIFT_SEC_POSTINGS].off + s[SIFT_SEC_POSTINGS].len
            || h.dictroot_off + u64::from(h.dictroot_n) * (size_of::<u64>() as u64) > size
        {
            return Err(seg_corrupt_err(seg, sift_bm25::damage::SECTIONS));
        }
        let format = crate::dict::DictFormat {
            fst: seg.fmt >= SIFT_SEGFMT_F21,
            fmt11: seg.fmt >= SIFT_SEGFMT_FMT11,
            slots: seg.fmt >= SIFT_SEGFMT_LIVEROWS && (ent.flags & SIFT_SEG_DIRTY) != 0,
        };
        seg.dict = crate::dict::SegDict::open(&mut seg.sr, h, format, mcxt)?;
        seg_sr_release(&mut seg.sr);
        Ok(seg)
    }
}
