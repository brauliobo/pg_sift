use super::wbuf_open::{wbuf_open_add, wbuf_stamp_summary};
pub(super) use super::wread::{
    HDR_BASE, HDR_FIELD, hdr_size, header_accum_fields, header_add_docs, header_add_fields, header_bloom,
    header_or_bloom, header_set_flag, header_set_wide, page_data, page_data_mut, page_set_used, page_used,
};
use super::{hook_dispatch, host};
use crate::SiftSegEntry;
use crate::SiftTermFreq;
pub(super) use crate::consts::{
    SIFT_WBUF_FORMAT_FIELDS, SIFT_WBUF_FORMAT_POS, SIFT_WBUF_FORMAT_WIDE, SIFT_WBUFPAGE_SPANS, SIFT_WBUFPAGE_WIDE,
};
use crate::dispatch::live::index_analyzer_config;
use crate::index_access::check_interrupts;
use crate::planner_maintenance::write_buffer;
use crate::text_index::TextIndex;
use core::cell::RefCell;
use core::mem::size_of;
use sift_abi::bytes::PageBytes;
use sift_abi::ffi::CRelFileLocator;
pub(super) use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub(super) use sift_abi::pg::BLCKSZ;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::wbuf_codec::{WbufTermSize, wbuf_fit_piece, wbuf_terms_pos_inlineable};
use sift_bm25::wbuf_read::{SIFT_WBUF_WIDE_WORDS, WbufPackTerm, wbuf_build_wide_bloom, wbuf_pack_piece_into};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_LANES;
use sift_pg_base::pg::RelFields;
const WBUF_SPLIT_ROOM: usize = 1024;
const WBUF_VACUUM_SEAL_PAGES: u32 = 8;
const WBUF_POS_LEN_MASK: u16 = 0x3FFF;
pub(super) const STAGE_HDR: usize = HDR_BASE;
pub(super) const STAGE_BYTES: usize = SIFT_PAGE_PAYLOAD - HDR_FIELD;
const _: () = assert!(STAGE_HDR == 48);
const _: () = assert!(STAGE_BYTES == SIFT_PAGE_PAYLOAD - 1136);
pub(super) const STAGE_SLOTS: usize = 64;
pub(super) const SELF_PROMOTE_MIN_DOCS: u32 = 32;
pub(super) const SELF_PROMOTE_SEALED: u8 = 4;
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct WbufHint {
    pub(super) seg_gen: u64,
    pub(super) format: u16,
    pub(super) hdr: u32,
    pub(super) tail: [u32; SIFT_LANES],
    has_bm25_64bit: bool,
    bm25_64bit: bool,
}
const _: () = assert!(size_of::<WbufHint>() == 56);
#[repr(C, align(8))]
pub(super) struct StagePageBuf(pub(super) [u8; BLCKSZ]);
pub(super) struct WbufStageSlot {
    pub(super) relid: u32,
    pub(super) locator: CRelFileLocator,
    pub(super) subid: u32,
    pub(super) stmt_docs: u32,
    pub(super) page: Box<StagePageBuf>,
}
pub(super) struct StageState {
    pub(super) slots: Vec<Option<WbufStageSlot>>,
}
sift_pg_base::pg_backend_local! {
    pub(super) static STAGES: RefCell<StageState> = const { RefCell::new(StageState { slots: Vec::new() }) };
}
pub(crate) struct PieceFill<'t> {
    tid: [u16; 3],
    dl: u32,
    fdl: [u16; SIFT_MAX_FIELDS],
    nfields: usize,
    cont: bool,
    terms: &'t [SiftTermFreq<'t>],
    termbytes: usize,
    store_pos: bool,
    posbytes: u32,
    has_empty: bool,
    spans: bool,
    format: u16,
    place: bool,
    wide: [u64; SIFT_WBUF_WIDE_WORDS],
}
#[allow(missing_debug_implementations)]
pub struct StageFill<'a> {
    pub(super) recs: &'a [u8],
    pub(super) ndocs: u32,
    pub(super) sum_dl: u32,
    pub(super) bloom: [u64; 4],
    pub(super) format: u16,
    pub(super) wide: [u64; SIFT_WBUF_WIDE_WORDS],
}
#[inline]
fn rec_raw_size(nterms: usize, termbytes: usize, nfields: usize) -> usize {
    let fdl_bytes = (nfields * 2 + 3) & !3;
    16 + fdl_bytes + nterms * 6 + termbytes
}
#[inline]
fn recsize(nterms: usize, termbytes: usize, nfields: usize) -> usize {
    (rec_raw_size(nterms, termbytes, nfields) + 3) & !3
}
#[inline]
fn recsize_pos(nterms: usize, termbytes: usize, nfields: usize, posbytes: u32, has_empty: bool) -> usize {
    let bmap = if has_empty { nterms.div_ceil(8) } else { 0 };
    (rec_raw_size(nterms, termbytes, nfields) + 2 + bmap + posbytes as usize + 3) & !3
}
#[inline]
fn term_pos_len(term: &SiftTermFreq<'_>) -> u16 {
    term.positions().map_or(0, <[u8]>::len).try_into().ok().filter(|&len| len <= WBUF_POS_LEN_MASK).unwrap_or(0)
}
fn new_format(index: &TextIndex) -> Result<u16, SiftError> {
    let r = hook_dispatch::buffer_options(index)?;
    if r.narrow {
        return Ok(0);
    }
    if r.positions {
        return Ok(SIFT_WBUF_FORMAT_POS);
    }
    Ok(if r.fields { SIFT_WBUF_FORMAT_FIELDS } else { SIFT_WBUF_FORMAT_WIDE })
}
pub(super) fn limit_pages(index: &TextIndex) -> Result<u32, SiftError> {
    let r = host::wbuf_limit(index);
    if r.unique {
        return Ok((2 * SIFT_LANES) as u32);
    }
    let lim = (r.limit * 1024 / BLCKSZ as u64) as u32;
    Ok(lim.max((2 * SIFT_LANES) as u32))
}
/// Keeps the totals of a write buffer that takes no more documents. Whoever works on it does so otherwise.
fn stamp_sealed(index: &TextIndex, seg_gen: u64, entry: &SiftSegEntry) -> Result<u64, SiftError> {
    if seg_gen != 0 && super::step::claim(index, seg_gen, false)? {
        wbuf_stamp_summary(index, entry)?;
        super::step::unclaim(index, seg_gen)?;
    }
    Ok(seg_gen)
}
fn seal(index: &TextIndex, pages: u32, force: bool) -> Result<u64, SiftError> {
    let mut sealed = SiftSegEntry::default();
    let seg_gen = write_buffer::seal_lane(index, &mut sealed, new_format(index)?, pages, force)?;
    stamp_sealed(index, seg_gen, &sealed)
}
/// Closes the open write buffer when it has grown to its limit, or with `force`. Returns its generation.
pub(crate) fn wbuf_seal(index: &TextIndex, force: bool) -> Result<u64, SiftError> {
    seal(index, limit_pages(index)?, force)
}
pub(crate) fn wbuf_seal_vacuum(index: &TextIndex) -> Result<u64, SiftError> {
    seal(index, WBUF_VACUUM_SEAL_PAGES, false)
}
#[cfg(feature = "testing")]
pub(crate) fn wbuf_rotate(index: &TextIndex) -> Result<u64, SiftError> {
    let mut sealed = SiftSegEntry::default();
    let seg_gen = write_buffer::rotate_lane(index, &mut sealed, new_format(index)?)?;
    stamp_sealed(index, seg_gen, &sealed)
}
pub(super) fn read_hint(index: &TextIndex) -> Result<WbufHint, SiftError> {
    let raw = host::wbuf_cache(index, size_of::<WbufHint>() as u64)?;
    // SAFETY: `wbuf_cache` returns a live zero-initialized `WbufHint` in `rd_amcache`.
    Ok(unsafe { *raw.cast::<WbufHint>() })
}
pub(super) fn write_hint(index: &TextIndex, hint: WbufHint) -> Result<(), SiftError> {
    let raw = host::wbuf_cache(index, size_of::<WbufHint>() as u64)?;
    // SAFETY: `wbuf_cache` returns a writable `WbufHint` in `rd_amcache` on the backend thread.
    unsafe { *raw.cast::<WbufHint>() = hint };
    Ok(())
}
pub(super) struct LockedTail {
    buf: i32,
    pub(super) lane: i32,
    released: bool,
}
impl LockedTail {
    pub(super) fn with_page<R>(&self, body: impl FnOnce(&PageBytes, usize) -> R) -> R {
        // SAFETY: `self` owns an exclusive PostgreSQL lock on `self.buf`.
        let page = unsafe { &*sift_pg_sys::pg::BufferGetPage(self.buf).cast::<PageBytes>() };
        body(page, page_used(page))
    }
    pub(super) fn edit(
        &mut self,
        index: &TextIndex,
        format: u16,
        body: impl FnOnce(&mut PageBytes, usize) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let ed = host::edit_page(u64::from(format), i64::from(self.buf))?;
        // SAFETY: `ed` holds an exclusive edit on `self.buf` until `end_edit`.
        body(unsafe { &mut *ed.page.cast::<PageBytes>() }, ed.used as usize)?;
        write_buffer::end_edit(index, ed.edit)
    }
    pub(super) unsafe fn link(
        &mut self,
        index: &TextIndex,
        arg: *mut core::ffi::c_void,
        h: &WbufHint,
        hs: usize,
        lim: u32,
        staged: bool,
        crossed: bool,
    ) -> Result<bool, SiftError> {
        let lr = write_buffer::link_lane(
            index,
            arg,
            h.seg_gen,
            u64::from(h.hdr),
            hs as u64,
            u64::from(lim),
            i64::from(self.lane),
            i64::from(self.buf),
            staged,
            crossed,
        )?;
        self.buf = lr.buffer as i32;
        Ok(lr.crossed)
    }
    pub(super) fn release(mut self) -> Result<u32, SiftError> {
        self.released = true;
        Ok(hook_dispatch::release_block(i64::from(self.buf))? as u32)
    }
}
impl Drop for LockedTail {
    fn drop(&mut self) {
        if !self.released {
            // SAFETY: `self` holds a pinned, locked buffer; `UnlockReleaseBuffer` cannot fail.
            unsafe { sift_pg_base::pg::buf::unlock_release_buffer(self.buf) };
        }
    }
}
pub(super) fn lock_open_tail(index: &TextIndex, h: &mut WbufHint) -> Result<LockedTail, SiftError> {
    loop {
        check_interrupts()?;
        if h.seg_gen == 0 {
            // SAFETY: the caller holds the index open.
            let cfg = unsafe { index_analyzer_config(index.as_ptr()) }?;
            let fmt = new_format(index)?;
            let r = write_buffer::open_lane(
                index,
                h.tail.as_mut_ptr().cast(),
                u64::from(cfg.hash),
                hdr_size(fmt) as u64,
                u64::from(fmt),
            )?;
            h.seg_gen = r.generation;
            h.hdr = r.header as u32;
            h.format = r.format as u16;
        }
        let r = write_buffer::lock_tail(index, h.tail.as_mut_ptr().cast(), h.seg_gen)?;
        if r.buffer != 0 {
            return Ok(LockedTail { buf: r.buffer as i32, lane: r.lane as i32, released: false });
        }
        h.seg_gen = 0;
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn page_put_piece<'t>(
    page: &mut PageBytes,
    used: usize,
    format: u16,
    tid: [u16; 3],
    dl: u32,
    fdl: &[u16],
    cont: bool,
    terms: &[SiftTermFreq<'t>],
    termbytes: usize,
    store_pos: bool,
    posbytes: u32,
    has_empty: bool,
) -> Result<(), SiftError> {
    let pdata = page_data_mut(page);
    if !cont && !fdl.is_empty() && format >= SIFT_WBUF_FORMAT_FIELDS {
        header_add_fields(pdata, fdl);
    }
    let make_pack = |t: &SiftTermFreq<'t>| {
        let pos = t.positions().filter(|_| store_pos).unwrap_or_default();
        WbufPackTerm { hash: t.hash, tf: t.tf, term: t.term(), pos }
    };
    let mut stack_terms = [WbufPackTerm { hash: 0, tf: 0, term: &[], pos: &[] }; 64];
    let heap_terms: Vec<WbufPackTerm<'_>>;
    let pack_slice: &[WbufPackTerm<'_>] = if terms.len() <= stack_terms.len() {
        for (dst, t) in stack_terms.iter_mut().zip(terms.iter()) {
            *dst = make_pack(t);
        }
        &stack_terms[..terms.len()]
    } else {
        heap_terms = terms.iter().map(make_pack).collect();
        &heap_terms
    };
    let mut bloom = header_bloom(pdata);
    let sz = wbuf_pack_piece_into(
        &mut pdata[used..SIFT_PAGE_PAYLOAD],
        tid,
        dl as u16,
        fdl,
        cont,
        pack_slice,
        termbytes,
        store_pos,
        posbytes,
        has_empty,
        &mut bloom,
    );
    header_or_bloom(pdata, &bloom);
    if !cont {
        header_add_docs(pdata, 1, dl);
    }
    page_set_used(page, used + sz);
    Ok(())
}
pub(super) fn compute_wide_bloom(
    pdata: &[u8],
    used: usize,
    format: u16,
    extra: &[SiftTermFreq<'_>],
    wide: &mut [u64; SIFT_WBUF_WIDE_WORDS],
) {
    let hs = hdr_size(format);
    let rslice = pdata.get(hs..used).unwrap_or_default();
    let hashes: Vec<u32> = extra.iter().map(|t| t.hash).collect();
    wbuf_build_wide_bloom(rslice, &hashes, wide);
}
pub(crate) fn fill_piece_cb(page: &mut PageBytes, a: &PieceFill<'_>) -> Result<(), SiftError> {
    let used = page_used(page);
    if a.place {
        page_put_piece(
            page,
            used,
            a.format,
            a.tid,
            a.dl,
            &a.fdl[..a.nfields],
            a.cont,
            a.terms,
            a.termbytes,
            a.store_pos,
            a.posbytes,
            a.has_empty,
        )?;
        if a.spans {
            header_set_flag(page_data_mut(page), SIFT_WBUFPAGE_SPANS);
        }
    }
    if a.format >= SIFT_WBUF_FORMAT_WIDE {
        let pdata = page_data_mut(page);
        header_set_wide(pdata, &a.wide);
        header_set_flag(pdata, SIFT_WBUFPAGE_WIDE);
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub(super) fn append_recs(
    page: &mut PageBytes,
    used: usize,
    format: u16,
    recs: &[u8],
    ndocs: u32,
    sum_dl: u32,
    bloom: &[u64; 4],
) -> Result<(), SiftError> {
    let pdata = page_data_mut(page);
    pdata[used..used + recs.len()].copy_from_slice(recs);
    header_add_docs(pdata, ndocs as u16, sum_dl);
    if format >= SIFT_WBUF_FORMAT_FIELDS {
        header_accum_fields(pdata, recs);
    }
    header_or_bloom(pdata, bloom);
    page_set_used(page, used + recs.len());
    Ok(())
}
pub(crate) fn fill_stage_cb(
    cur_page: &mut PageBytes,
    next_page: &mut PageBytes,
    f: &StageFill<'_>,
) -> Result<(), SiftError> {
    if f.format >= SIFT_WBUF_FORMAT_WIDE {
        let cp_data = page_data_mut(cur_page);
        header_set_wide(cp_data, &f.wide);
        header_set_flag(cp_data, SIFT_WBUFPAGE_WIDE);
    }
    let next_used = page_used(next_page);
    append_recs(next_page, next_used, f.format, f.recs, f.ndocs, f.sum_dl, &f.bloom)
}
pub(super) fn with_term_sizes<R>(terms: &[SiftTermFreq<'_>], f: impl FnOnce(&[WbufTermSize]) -> R) -> R {
    let to_size = |t: &SiftTermFreq<'_>| {
        let positions = t.positions();
        WbufTermSize {
            term_len: t.term().len() as u16,
            pos_len: positions.map_or(0, <[u8]>::len) as u32,
            has_pos_ptr: positions.is_some(),
        }
    };
    let mut stack = [WbufTermSize::default(); 64];
    if terms.len() <= stack.len() {
        for (dst, t) in stack.iter_mut().zip(terms.iter()) {
            *dst = to_size(t);
        }
        f(&stack[..terms.len()])
    } else {
        let heap: Vec<WbufTermSize> = terms.iter().map(to_size).collect();
        f(&heap)
    }
}
#[allow(clippy::too_many_arguments)]
fn write_doc(
    index: &TextIndex,
    h: &WbufHint,
    mut tail: LockedTail,
    tid: [u16; 3],
    terms: &[SiftTermFreq<'_>],
    dl: u32,
    fdl: &[u16],
) -> Result<(bool, u32), SiftError> {
    with_term_sizes(terms, |sizes| {
        let max_rec = SIFT_PAGE_PAYLOAD - HDR_FIELD;
        let store_pos = h.format >= SIFT_WBUF_FORMAT_POS && wbuf_terms_pos_inlineable(sizes, fdl.len(), max_rec);
        let mut whole_bytes = 0usize;
        let mut whole_pos = 0u32;
        let mut whole_empty = false;
        for t in terms {
            whole_bytes += t.term().len();
            if store_pos {
                let pl = term_pos_len(t);
                whole_pos += u32::from(pl);
                whole_empty |= pl == 0;
            }
        }
        let mut crossed = false;
        let mut first = true;
        let mut i = 0usize;
        let lim = limit_pages(index)?;
        let hs = hdr_size(h.format);
        let mut fdl_arr = [0u16; SIFT_MAX_FIELDS];
        for (dst, &v) in fdl_arr.iter_mut().zip(fdl.iter()) {
            *dst = v;
        }
        loop {
            let used = tail.with_page(|_, used| used);
            let room = SIFT_PAGE_PAYLOAD.saturating_sub(used);
            let rem = terms.len() - i;
            let fit = wbuf_fit_piece(room, &sizes[i..], if first { fdl.len() } else { 0 }, store_pos);
            if fit.count == rem as i32 {
                tail.edit(index, h.format, |page, ed_used| {
                    page_put_piece(
                        page,
                        ed_used,
                        h.format,
                        tid,
                        dl,
                        fdl,
                        !first,
                        &terms[i..],
                        fit.term_bytes,
                        store_pos,
                        fit.pos_bytes,
                        fit.has_empty,
                    )
                })?;
                break;
            }
            let fits_fresh = if store_pos {
                whole_pos <= u32::from(WBUF_POS_LEN_MASK)
                    && recsize_pos(terms.len(), whole_bytes, fdl.len(), whole_pos, whole_empty)
                        <= SIFT_PAGE_PAYLOAD - hs
            } else {
                recsize(terms.len(), whole_bytes, fdl.len()) <= SIFT_PAGE_PAYLOAD - hs
            };
            let n_u = fit.count.max(0) as usize;
            let place = fit.count > 0 && (room >= WBUF_SPLIT_ROOM || !(first && fits_fresh));
            let mut pa = PieceFill {
                tid,
                dl,
                fdl: fdl_arr,
                nfields: fdl.len(),
                cont: !first,
                terms: &terms[i..i + n_u],
                termbytes: fit.term_bytes,
                store_pos,
                posbytes: fit.pos_bytes,
                has_empty: fit.has_empty,
                spans: i + n_u < terms.len(),
                format: h.format,
                place,
                wide: [0u64; SIFT_WBUF_WIDE_WORDS],
            };
            if h.format >= SIFT_WBUF_FORMAT_WIDE {
                tail.with_page(|page, page_used| {
                    compute_wide_bloom(
                        page_data(page),
                        page_used,
                        h.format,
                        if place { &terms[i..i + n_u] } else { &[] },
                        &mut pa.wide,
                    );
                });
            }
            // SAFETY: `staged = false` matches `PieceFill` expected by `fill_piece_cb`.
            crossed = unsafe { tail.link(index, core::ptr::from_mut(&mut pa).cast(), h, hs, lim, false, crossed) }?;
            if place {
                first = false;
                i += n_u;
            }
        }
        wbuf_open_add(&index.locator(), h.seg_gen, 1, u64::from(dl))?;
        let fin = tail.release()?;
        Ok((crossed, fin))
    })
}
pub(super) fn wbuf_append(
    index: &TextIndex,
    tid: [u16; 3],
    terms: &[SiftTermFreq<'_>],
    dl: u32,
    fdl: &[u16],
) -> Result<bool, SiftError> {
    let mut hint = read_hint(index)?;
    let tail = lock_open_tail(index, &mut hint)?;
    let lane = tail.lane as usize;
    let (crossed, fin) = write_doc(index, &hint, tail, tid, terms, dl, fdl)?;
    hint.tail[lane] = fin;
    write_hint(index, hint)?;
    Ok(crossed)
}
pub(super) use super::wbuf_stage::aminsert;
pub(crate) use super::wbuf_stage::{flush_all_stages, stage_subxact};
