use super::wbuf_open::{wbuf_open_add, wbuf_stamp_summary};
use super::wread::hdr_size;
use super::{hook_dispatch, host};
use crate::SiftSegEntry;
pub(super) use crate::consts::{
    SIFT_WBUF_FORMAT_FIELDS, SIFT_WBUF_FORMAT_POS, SIFT_WBUF_FORMAT_WIDE, SIFT_WBUFPAGE_SPANS,
    SIFT_WBUFPAGE_WIDE,
};
use crate::dispatch::pg_check_interrupts;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::planner_maintenance::write_buffer;
use crate::{SiftAnalyzerConfig, SiftTermFreq};
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use sift_abi::ffi::CRelFileLocator;
pub(super) use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub(super) use sift_abi::pg::BLCKSZ;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::wbuf_codec::{WbufTermSize, wbuf_fit_piece, wbuf_terms_pos_inlineable};
use sift_bm25::wbuf_read::{
    SIFT_WBUF_WIDE_WORDS, WbufPackPieceIntoArgs, WbufPackTerm, wbuf_accum_recs_fields,
    wbuf_build_wide_bloom, wbuf_pack_piece_into,
};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_LANES;
const WBUF_SPLIT_ROOM: usize = 1024;
const WBUF_VACUUM_SEAL_PAGES: u32 = 8;
const WBUF_POS_LEN_MASK: u32 = 0x3FFF;
pub(super) const STAGE_HDR: usize = 48;
pub(super) const STAGE_BYTES: usize =
    SIFT_PAGE_PAYLOAD - (48 + SIFT_WBUF_WIDE_WORDS * 8 + SIFT_MAX_FIELDS * 4 + 4);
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
#[repr(C)]
pub(super) struct WbufPageHdr {
    next: u32,
    pub(super) ndocs: u16,
    pub(super) flags: u16,
    pub(super) sum_dl: u32,
    pub(super) _pad: u32,
    pub(super) bloom: [u64; 4],
}
#[repr(C)]
pub(super) struct WbufWideHdr {
    base: WbufPageHdr,
    wide: [u64; SIFT_WBUF_WIDE_WORDS],
}
#[repr(C)]
pub(super) struct WbufFieldHdr {
    wide: WbufWideHdr,
    sum_fdl: [u32; SIFT_MAX_FIELDS],
    nfdocs: u32,
}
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
pub(crate) struct PieceFill {
    tid: [u16; 3],
    dl: u32,
    fdl: [u16; SIFT_MAX_FIELDS],
    nfields: usize,
    cont: bool,
    terms: *const SiftTermFreq,
    n: usize,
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
pub struct StageFill {
    pub(super) recs: *const u8,
    pub(super) bytes: usize,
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
fn recsize_pos(
    nterms: usize,
    termbytes: usize,
    nfields: usize,
    posbytes: u32,
    has_empty: bool,
) -> usize {
    let bmap = if has_empty { nterms.div_ceil(8) } else { 0 };
    (rec_raw_size(nterms, termbytes, nfields) + 2 + bmap + posbytes as usize + 3) & !3
}
#[inline]
fn term_pos_len(t: &SiftTermFreq) -> u16 {
    if !t.pos.is_null() && t.poslen <= WBUF_POS_LEN_MASK {
        t.poslen as u16
    } else {
        0
    }
}
fn new_format(index: *mut sift_abi::HostRel) -> Result<u16, SiftError> {
    let r = hook_dispatch::buffer_options(index)?;
    if r.narrow {
        return Ok(0);
    }
    if r.positions {
        return Ok(SIFT_WBUF_FORMAT_POS);
    }
    Ok(if r.fields {
        SIFT_WBUF_FORMAT_FIELDS
    } else {
        SIFT_WBUF_FORMAT_WIDE
    })
}
pub(super) fn limit_pages(index: *mut sift_abi::HostRel) -> Result<u32, SiftError> {
    let r = host::wbuf_limit(index);
    if r.unique {
        return Ok((2 * SIFT_LANES) as u32);
    }
    let lim = (r.limit * 1024 / BLCKSZ as u64) as u32;
    Ok(lim.max((2 * SIFT_LANES) as u32))
}
fn stamp_sealed_summary(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
    entry: &SiftSegEntry,
) -> Result<(), SiftError> {
    if seg_gen == 0 || !super::step::claim(index, seg_gen, false)? {
        return Ok(());
    }
    let res = wbuf_stamp_summary(index, entry);
    let _ = super::step::unclaim(index, seg_gen);
    res
}
pub(crate) fn wbuf_seal(index: *mut sift_abi::HostRel, force: bool) -> Result<u64, SiftError> {
    let fmt = new_format(index)?;
    let lim = limit_pages(index)?;
    let mut sealed = SiftSegEntry::default();
    let r = write_buffer::seal_lane(
        index,
        (&raw mut sealed).cast(),
        hdr_size(fmt) as u64,
        u64::from(fmt),
        u64::from(lim),
        force,
    )?;
    let seg_gen = r;
    stamp_sealed_summary(index, seg_gen, &sealed)?;
    Ok(seg_gen)
}
#[cfg(feature = "testing")]
pub(crate) fn wbuf_rotate(index: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    let fmt = new_format(index)?;
    let mut sealed = SiftSegEntry::default();
    let r = write_buffer::rotate_lane(
        index,
        (&raw mut sealed).cast(),
        hdr_size(fmt) as u64,
        u64::from(fmt),
    )?;
    let seg_gen = r;
    stamp_sealed_summary(index, seg_gen, &sealed)?;
    Ok(seg_gen)
}
pub(crate) fn wbuf_seal_vacuum(index: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    let fmt = new_format(index)?;
    let mut sealed = SiftSegEntry::default();
    let r = write_buffer::seal_lane(
        index,
        (&raw mut sealed).cast(),
        hdr_size(fmt) as u64,
        u64::from(fmt),
        u64::from(WBUF_VACUUM_SEAL_PAGES),
        false,
    )?;
    let seg_gen = r;
    stamp_sealed_summary(index, seg_gen, &sealed)?;
    Ok(seg_gen)
}
pub(super) fn get_hint(index: *mut sift_abi::HostRel) -> Result<*mut WbufHint, SiftError> {
    let r = host::wbuf_cache(index, size_of::<WbufHint>() as u64)?;
    Ok(r.cast())
}
pub(super) fn lock_open_tail(
    index: *mut sift_abi::HostRel,
    h: &mut WbufHint,
) -> Result<(i32, i32), SiftError> {
    loop {
        unsafe { host_status!(pg_check_interrupts) }?;
        if h.seg_gen == 0 {
            let mut cfg = SiftAnalyzerConfig::default();
            unsafe {
                host_status!(
                    crate::dispatch::io::pg_analyzer_cfg_from_index,
                    index,
                    &raw mut cfg
                )
            }?;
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
            return Ok((r.buffer as i32, r.lane as i32));
        }
        h.seg_gen = 0;
    }
}
pub(super) struct PagePutPieceArgs<'a0, 'a1> {
    pub(super) page_ptr: *mut c_void,
    pub(super) pdata: *mut u8,
    pub(super) used: usize,
    pub(super) format: u16,
    pub(super) tid: [u16; 3],
    pub(super) dl: u32,
    pub(super) fdl: &'a0 [u16],
    pub(super) cont: bool,
    pub(super) terms: &'a1 [SiftTermFreq],
    pub(super) termbytes: usize,
    pub(super) store_pos: bool,
    pub(super) posbytes: u32,
    pub(super) has_empty: bool,
}
pub(super) unsafe fn page_put_piece(
    PagePutPieceArgs {
        page_ptr,
        pdata,
        used,
        format,
        tid,
        dl,
        fdl,
        cont,
        terms,
        termbytes,
        store_pos,
        posbytes,
        has_empty,
    }: PagePutPieceArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let nf = if cont { 0 } else { fdl.len() };
        if nf > 0 && format >= SIFT_WBUF_FORMAT_FIELDS {
            let fh = &mut *pdata.cast::<WbufFieldHdr>();
            fh.nfdocs += 1;
            for (dst, &v) in fh.sum_fdl.iter_mut().zip(fdl.iter()) {
                *dst += u32::from(v);
            }
        }
        let (ph, out) = (
            &mut *pdata.cast::<WbufPageHdr>(),
            opt_slice_mut(pdata.add(used), SIFT_PAGE_PAYLOAD - used),
        );
        let make_pack = |t: &SiftTermFreq| -> WbufPackTerm<'_> {
            let (tb, pb) = (
                opt_slice(t.term.cast::<u8>(), usize::from(t.len)),
                if store_pos && !t.pos.is_null() {
                    opt_slice(t.pos, t.poslen as usize)
                } else {
                    &[]
                },
            );
            WbufPackTerm {
                hash: t.hash,
                tf: t.tf,
                term: tb,
                pos: pb,
            }
        };
        let mut stack_terms = [WbufPackTerm {
            hash: 0,
            tf: 0,
            term: &[],
            pos: &[],
        }; 64];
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
        let sz = wbuf_pack_piece_into(WbufPackPieceIntoArgs {
            dst: out,
            tid_words: tid,
            dl: dl as u16,
            fdl,
            cont,
            terms: pack_slice,
            term_bytes: termbytes,
            store_pos,
            pos_bytes: posbytes,
            has_empty,
            bloom: &mut ph.bloom,
        });
        if !cont {
            ph.ndocs += 1;
            ph.sum_dl += dl;
        }
        host::set_used(page_ptr, (used + sz) as u64);
        Ok(())
    }
}
pub(super) unsafe fn compute_wide_bloom(
    pdata: *const u8,
    used: usize,
    format: u16,
    extra: &[SiftTermFreq],
    wide: &mut [u64; SIFT_WBUF_WIDE_WORDS],
) {
    let hs = hdr_size(format);
    let rslice = unsafe { opt_slice(pdata.add(hs), used.saturating_sub(hs)) };
    let hashes: Vec<u32> = extra.iter().map(|t| t.hash).collect();
    wbuf_build_wide_bloom(rslice, &hashes, wide);
}
pub(crate) fn fill_piece_cb(
    page: *mut u8,
    data: *mut u8,
    arg: *mut PieceFill,
    size: u64,
) -> Result<(), SiftError> {
    unsafe {
        let cp = page;
        let pdata = data.cast::<u8>();
        let used = size as usize;
        let a = &*arg.cast::<PieceFill>();
        if a.place {
            let tslice = opt_slice(a.terms, a.n);
            page_put_piece(PagePutPieceArgs {
                page_ptr: cp.cast(),
                pdata,
                used,
                format: a.format,
                tid: a.tid,
                dl: a.dl,
                fdl: &a.fdl[..a.nfields],
                cont: a.cont,
                terms: tslice,
                termbytes: a.termbytes,
                store_pos: a.store_pos,
                posbytes: a.posbytes,
                has_empty: a.has_empty,
            })?;
            if a.spans {
                (*pdata.cast::<WbufPageHdr>()).flags |= SIFT_WBUFPAGE_SPANS;
            }
        }
        if a.format >= SIFT_WBUF_FORMAT_WIDE {
            let wh = &mut *pdata.cast::<WbufWideHdr>();
            wh.wide = a.wide;
            wh.base.flags |= SIFT_WBUFPAGE_WIDE;
        }
        Ok(())
    }
}
pub(super) struct AppendRecsArgs<'a0, 'a1> {
    pub(super) page_ptr: *mut c_void,
    pub(super) pdata: *mut u8,
    pub(super) used: usize,
    pub(super) format: u16,
    pub(super) recs: &'a0 [u8],
    pub(super) ndocs: u32,
    pub(super) sum_dl: u32,
    pub(super) bloom: &'a1 [u64; 4],
}
pub(super) fn append_recs(
    AppendRecsArgs {
        page_ptr,
        pdata,
        used,
        format,
        recs,
        ndocs,
        sum_dl,
        bloom,
    }: AppendRecsArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::guard::write_slice(pdata.add(used), recs.as_ref());
        let ph = &mut *pdata.cast::<WbufPageHdr>();
        ph.ndocs += ndocs as u16;
        ph.sum_dl += sum_dl;
        if format >= SIFT_WBUF_FORMAT_FIELDS {
            let fh = &mut *pdata.cast::<WbufFieldHdr>();
            fh.nfdocs += wbuf_accum_recs_fields(recs, &mut fh.sum_fdl);
        }
        for i in 0..4 {
            ph.bloom[i] |= bloom[i];
        }
    }
    host::set_used(page_ptr, (used + recs.len()) as u64);
    Ok(())
}
pub(crate) fn fill_stage_cb(
    next: *mut c_void,
    data: *mut u8,
    arg: *mut StageFill,
    next_data: *mut c_void,
    size: u64,
) -> Result<(), SiftError> {
    unsafe {
        let cp_data = data.cast::<u8>();
        let np = next;
        let np_data = next_data.cast::<u8>();
        let np_used = size as usize;
        let f = &*arg.cast::<StageFill>();
        if f.format >= SIFT_WBUF_FORMAT_WIDE {
            {
                let wh = &mut *cp_data.cast::<WbufWideHdr>();
                wh.wide = f.wide;
                wh.base.flags |= SIFT_WBUFPAGE_WIDE;
            }
        }
        let recs = opt_slice(f.recs, f.bytes);
        append_recs(AppendRecsArgs {
            page_ptr: np,
            pdata: np_data,
            used: np_used,
            format: f.format,
            recs,
            ndocs: f.ndocs,
            sum_dl: f.sum_dl,
            bloom: &f.bloom,
        })
    }
}
pub(super) fn with_term_sizes<R>(
    terms: &[SiftTermFreq],
    f: impl FnOnce(&[WbufTermSize]) -> R,
) -> R {
    let to_size = |t: &SiftTermFreq| WbufTermSize {
        term_len: t.len,
        pos_len: t.poslen,
        has_pos_ptr: !t.pos.is_null(),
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
struct WriteDocArgs<'a0, 'a1, 'a2> {
    index: *mut sift_abi::HostRel,
    h: &'a0 WbufHint,
    lane: i32,
    cur: i32,
    tid: [u16; 3],
    terms: &'a1 [SiftTermFreq],
    dl: u32,
    fdl: &'a2 [u16],
}
fn write_doc(
    WriteDocArgs {
        index,
        h,
        lane,
        mut cur,
        tid,
        terms,
        dl,
        fdl,
    }: WriteDocArgs<'_, '_, '_>,
) -> Result<(bool, u32), SiftError> {
    with_term_sizes(terms, |sizes| {
        let max_rec = SIFT_PAGE_PAYLOAD - HDR_FIELD;
        let store_pos = h.format >= SIFT_WBUF_FORMAT_POS
            && wbuf_terms_pos_inlineable(sizes, fdl.len(), max_rec);
        let mut whole_bytes = 0usize;
        let mut whole_pos = 0u32;
        let mut whole_empty = false;
        for t in terms {
            whole_bytes += usize::from(t.len);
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
            let info = host::buffer_page(i64::from(cur));
            let used = info.used as usize;
            let room = SIFT_PAGE_PAYLOAD.saturating_sub(used);
            let pdata = info.data.cast::<u8>();
            let rem = terms.len() - i;
            let fit = wbuf_fit_piece(
                room,
                &sizes[i..],
                if first { fdl.len() } else { 0 },
                store_pos,
            );
            if fit.count == rem as i32 {
                let ed = host::edit_page(u64::from(h.format), i64::from(cur))?;
                unsafe {
                    page_put_piece(PagePutPieceArgs {
                        page_ptr: ed.page,
                        pdata: ed.data.cast(),
                        used: ed.used as usize,
                        format: h.format,
                        tid,
                        dl,
                        fdl,
                        cont: !first,
                        terms: &terms[i..],
                        termbytes: fit.term_bytes,
                        store_pos,
                        posbytes: fit.pos_bytes,
                        has_empty: fit.has_empty,
                    })?;
                }
                write_buffer::end_edit(index, ed.edit)?;
                break;
            }
            let fits_fresh = if store_pos {
                whole_pos <= WBUF_POS_LEN_MASK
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
                terms: unsafe { terms.as_ptr().add(i) },
                n: n_u,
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
                unsafe {
                    compute_wide_bloom(
                        pdata,
                        used,
                        h.format,
                        if place { &terms[i..i + n_u] } else { &[] },
                        &mut pa.wide,
                    );
                }
            }
            let lr = write_buffer::link_lane(write_buffer::LinkLaneArgs {
                index,
                arg: (&raw mut pa).cast(),
                generation: h.seg_gen,
                header: u64::from(h.hdr),
                size: hs as u64,
                block: u64::from(lim),
                lane: i64::from(lane),
                buffer: i64::from(cur),
                staged: false,
                crossed,
            })?;
            cur = lr.buffer as i32;
            crossed = lr.crossed;
            if place {
                first = false;
                i += n_u;
            }
        }
        let loc = unsafe { *crate::dispatch::io::pg_rel_locator(index) };
        wbuf_open_add(&loc, h.seg_gen, 1, u64::from(dl))?;
        let fin = hook_dispatch::release_block(i64::from(cur))?;
        Ok((crossed, fin as u32))
    })
}
pub(super) fn wbuf_append(
    index: *mut sift_abi::HostRel,
    tid: [u16; 3],
    terms: &[SiftTermFreq],
    dl: u32,
    fdl: &[u16],
) -> Result<bool, SiftError> {
    unsafe {
        let mut hint = *get_hint(index)?;
        let (buf, lane) = lock_open_tail(index, &mut hint)?;
        let (crossed, tail) = write_doc(WriteDocArgs {
            index,
            h: &hint,
            lane,
            cur: buf,
            tid,
            terms,
            dl,
            fdl,
        })?;
        hint.tail[lane as usize] = tail;
        *get_hint(index)? = hint;
        Ok(crossed)
    }
}
pub(crate) use super::wbuf_stage::{aminsert, flush_all_stages, stage_subxact};
use super::wread::HDR_FIELD;
