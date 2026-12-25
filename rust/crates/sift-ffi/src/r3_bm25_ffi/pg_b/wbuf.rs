//! Write-buffer insertion, staging, sealing, rotation, and `sift_aminsert`
//! (migrated from `src/host_pg/bm25_wbuf.c`).

use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::wbuf_codec::{WbufTermSize, wbuf_fit_piece, wbuf_terms_pos_inlineable};
use sift_bm25::wbuf_read::{
    SIFT_WBUF_WIDE_WORDS, WbufPackTerm, wbuf_accum_recs_fields, wbuf_build_wide_bloom,
    wbuf_pack_piece_into, wbuf_stage_take,
};
use sift_host::SiftError;

use super::wbuf_open::{
    wbuf_open_add, wbuf_open_clear, wbuf_open_totals, wbuf_stamp_summary, wbuf_summary,
};
use super::wread::{
    RsPgWbufReader, collect_docs_cb, hdr_size, page_ruled_out_cb, verify_page_cb, wbuf_bulkdelete,
    wbuf_close, wbuf_has_docs, wbuf_next, wbuf_note_walked, wbuf_open, wbuf_skipped_fields,
    wbuf_totals, wbuf_verify,
};
use super::{Bm25PgCall, pg_op};
use crate::bm25_engine::{SiftAnalyzerConfig, SiftTermFreq};
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_bm25_ffi::eval_abi::CSiftWbufDoc;
use crate::r3_bm25_ffi::host_ops::r3_host_check_interrupts;

pub(super) use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub(super) use sift_abi::pg::BLCKSZ;
const SIFT_LANES: usize = 8;
pub(super) const SIFT_WBUF_FORMAT_WIDE: u16 = 6;
const SIFT_WBUF_FORMAT_FIELDS: u16 = 8;
const SIFT_WBUF_FORMAT_POS: u16 = 10;
const SIFT_WBUFPAGE_SPANS: u16 = 0x0002;
const SIFT_WBUFPAGE_WIDE: u16 = 0x0004;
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
    pub(super) slots: Vec<WbufStageSlot>,
}

thread_local! {
    pub(super) static STAGES: RefCell<StageState> = const { RefCell::new(StageState { slots: Vec::new() }) };
}

struct PieceFill {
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

pub(super) struct StageFill {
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

fn new_format(index: *mut c_void) -> Result<u16, SiftError> {
    let r = pg_op(4, 0, |c| c.p[0] = index)?;
    if r.b[0] {
        return Ok(0);
    }
    if r.b[1] {
        return Ok(SIFT_WBUF_FORMAT_POS);
    }
    Ok(if r.b[2] {
        SIFT_WBUF_FORMAT_FIELDS
    } else {
        SIFT_WBUF_FORMAT_WIDE
    })
}

pub(super) fn limit_pages(index: *mut c_void) -> Result<u32, SiftError> {
    let r = pg_op(4, 1, |c| c.p[0] = index)?;
    if r.b[0] {
        return Ok((2 * SIFT_LANES) as u32);
    }
    let lim = (r.u[0] * 1024 / BLCKSZ as u64) as u32;
    Ok(lim.max((2 * SIFT_LANES) as u32))
}

fn stamp_sealed_summary(
    index: *mut c_void,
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

pub(crate) fn wbuf_seal(index: *mut c_void, force: bool) -> Result<u64, SiftError> {
    let fmt = new_format(index)?;
    let lim = limit_pages(index)?;
    let mut sealed = SiftSegEntry::default();
    let r = pg_op(4, 3, |c| {
        c.p[0] = index;
        c.b[0] = force;
        c.u[0] = hdr_size(fmt) as u64;
        c.u[1] = u64::from(fmt);
        c.u[2] = u64::from(lim);
        c.p[1] = (&raw mut sealed).cast();
    })?;
    let seg_gen = r.u[3];
    stamp_sealed_summary(index, seg_gen, &sealed)?;
    Ok(seg_gen)
}

pub(crate) fn wbuf_rotate(index: *mut c_void) -> Result<u64, SiftError> {
    let fmt = new_format(index)?;
    let mut sealed = SiftSegEntry::default();
    let r = pg_op(4, 4, |c| {
        c.p[0] = index;
        c.u[0] = hdr_size(fmt) as u64;
        c.u[1] = u64::from(fmt);
        c.p[1] = (&raw mut sealed).cast();
    })?;
    let seg_gen = r.u[3];
    stamp_sealed_summary(index, seg_gen, &sealed)?;
    Ok(seg_gen)
}

pub(crate) fn wbuf_seal_vacuum(index: *mut c_void) -> Result<u64, SiftError> {
    let fmt = new_format(index)?;
    let mut sealed = SiftSegEntry::default();
    let r = pg_op(4, 3, |c| {
        c.p[0] = index;
        c.b[0] = false;
        c.u[0] = hdr_size(fmt) as u64;
        c.u[1] = u64::from(fmt);
        c.u[2] = u64::from(WBUF_VACUUM_SEAL_PAGES);
        c.p[1] = (&raw mut sealed).cast();
    })?;
    let seg_gen = r.u[3];
    stamp_sealed_summary(index, seg_gen, &sealed)?;
    Ok(seg_gen)
}

pub(super) fn get_hint(index: *mut c_void) -> Result<*mut WbufHint, SiftError> {
    let r = pg_op(4, 5, |c| {
        c.p[0] = index;
        c.u[0] = size_of::<WbufHint>() as u64;
    })?;
    Ok(r.p[1].cast())
}

pub(super) fn lock_open_tail(
    index: *mut c_void,
    h: &mut WbufHint,
) -> Result<(i32, i32), SiftError> {
    loop {
        crate::guard::host_try(|eb| unsafe { r3_host_check_interrupts(eb) })?;
        if h.seg_gen == 0 {
            let mut cfg = SiftAnalyzerConfig::zeroed();
            crate::guard::host_try(|eb| unsafe {
                crate::r3_bm25_ffi::host_ops::io_ops::r3_host_analyzer_cfg_from_index(
                    index,
                    &raw mut cfg,
                    eb,
                )
            })?;
            let fmt = new_format(index)?;
            let r = pg_op(4, 6, |c| {
                c.p[0] = index;
                c.u[0] = u64::from(cfg.hash);
                c.u[1] = hdr_size(fmt) as u64;
                c.u[2] = u64::from(fmt);
                c.p[1] = h.tail.as_mut_ptr().cast();
            })?;
            h.seg_gen = r.u[3];
            h.hdr = r.u[4] as u32;
            h.format = r.u[5] as u16;
        }
        let r = pg_op(4, 7, |c| {
            c.p[0] = index;
            c.u[0] = h.seg_gen;
            c.p[1] = h.tail.as_mut_ptr().cast();
        })?;
        if r.i[1] != 0 {
            return Ok((r.i[1] as i32, r.i[2] as i32));
        }
        h.seg_gen = 0;
    }
}

pub(super) unsafe fn page_put_piece(
    page_ptr: *mut c_void,
    pdata: *mut u8,
    used: usize,
    format: u16,
    tid: [u16; 3],
    dl: u32,
    fdl: &[u16],
    cont: bool,
    terms: &[SiftTermFreq],
    termbytes: usize,
    store_pos: bool,
    posbytes: u32,
    has_empty: bool,
) -> Result<(), SiftError> {
    let nf = if cont { 0 } else { fdl.len() };
    if nf > 0 && format >= SIFT_WBUF_FORMAT_FIELDS {
        // SAFETY: `pdata` points to `WbufFieldHdr`.
        let fh = unsafe { &mut *pdata.cast::<WbufFieldHdr>() };
        fh.nfdocs += 1;
        for (dst, &v) in fh.sum_fdl.iter_mut().zip(fdl.iter()) {
            *dst += u32::from(v);
        }
    }
    // SAFETY: `pdata` points to `WbufPageHdr` and `pdata.add(used)` has `SIFT_PAGE_PAYLOAD - used` bytes.
    let (ph, out) = unsafe {
        (
            &mut *pdata.cast::<WbufPageHdr>(),
            opt_slice_mut(pdata.add(used), SIFT_PAGE_PAYLOAD - used),
        )
    };
    let mut pack_terms = Vec::with_capacity(terms.len());
    for t in terms {
        let (tb, pb) = unsafe {
            (
                opt_slice(t.term.cast::<u8>(), usize::from(t.len)),
                if store_pos && !t.pos.is_null() {
                    opt_slice(t.pos, t.poslen as usize)
                } else {
                    &[]
                },
            )
        };
        pack_terms.push(WbufPackTerm {
            hash: t.hash,
            tf: t.tf,
            term: tb,
            pos: pb,
        });
    }
    let sz = wbuf_pack_piece_into(
        out,
        tid,
        dl as u16,
        fdl,
        cont,
        &pack_terms,
        termbytes,
        store_pos,
        posbytes,
        has_empty,
        &mut ph.bloom,
    );
    if !cont {
        ph.ndocs += 1;
        ph.sum_dl += dl;
    }
    let _ = pg_op(5, 1, |c| {
        c.p[0] = page_ptr;
        c.u[0] = (used + sz) as u64;
    })?;
    Ok(())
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

pub(crate) fn fill_piece_cb(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let cp = c.p[0];
    let pdata = c.p[2].cast::<u8>();
    let used = c.u[0] as usize;
    let a = unsafe { &*c.p[3].cast::<PieceFill>() };
    if a.place {
        let tslice = unsafe { opt_slice(a.terms, a.n) };
        unsafe {
            page_put_piece(
                cp,
                pdata,
                used,
                a.format,
                a.tid,
                a.dl,
                &a.fdl[..a.nfields],
                a.cont,
                tslice,
                a.termbytes,
                a.store_pos,
                a.posbytes,
                a.has_empty,
            )?;
            if a.spans {
                (*pdata.cast::<WbufPageHdr>()).flags |= SIFT_WBUFPAGE_SPANS;
            }
        }
    }
    if a.format >= SIFT_WBUF_FORMAT_WIDE {
        unsafe {
            let wh = &mut *pdata.cast::<WbufWideHdr>();
            wh.wide = a.wide;
            wh.base.flags |= SIFT_WBUFPAGE_WIDE;
        }
    }
    Ok(())
}

pub(super) fn append_recs(
    page_ptr: *mut c_void,
    pdata: *mut u8,
    used: usize,
    format: u16,
    recs: &[u8],
    ndocs: u32,
    sum_dl: u32,
    bloom: &[u64; 4],
) -> Result<(), SiftError> {
    unsafe {
        ptr::copy_nonoverlapping(recs.as_ptr(), pdata.add(used), recs.len());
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
    let _ = pg_op(5, 1, |c| {
        c.p[0] = page_ptr;
        c.u[0] = (used + recs.len()) as u64;
    })?;
    Ok(())
}

pub(crate) fn fill_stage_cb(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let cp_data = c.p[2].cast::<u8>();
    let np = c.p[1];
    let np_data = c.p[4].cast::<u8>();
    let np_used = c.u[1] as usize;
    let f = unsafe { &*c.p[3].cast::<StageFill>() };
    if f.format >= SIFT_WBUF_FORMAT_WIDE {
        unsafe {
            let wh = &mut *cp_data.cast::<WbufWideHdr>();
            wh.wide = f.wide;
            wh.base.flags |= SIFT_WBUFPAGE_WIDE;
        }
    }
    let recs = unsafe { opt_slice(f.recs, f.bytes) };
    append_recs(
        np, np_data, np_used, f.format, recs, f.ndocs, f.sum_dl, &f.bloom,
    )
}

pub(super) fn term_sizes(terms: &[SiftTermFreq]) -> Vec<WbufTermSize> {
    terms
        .iter()
        .map(|t| WbufTermSize {
            term_len: t.len,
            pos_len: t.poslen,
            has_pos_ptr: !t.pos.is_null(),
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn write_doc(
    index: *mut c_void,
    h: &WbufHint,
    lane: i32,
    mut cur: i32,
    tid: [u16; 3],
    terms: &[SiftTermFreq],
    dl: u32,
    fdl: &[u16],
) -> Result<(bool, u32), SiftError> {
    let sizes = term_sizes(terms);
    let max_rec = SIFT_PAGE_PAYLOAD - HDR_FIELD;
    let store_pos =
        h.format >= SIFT_WBUF_FORMAT_POS && wbuf_terms_pos_inlineable(&sizes, fdl.len(), max_rec);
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
        let info = pg_op(5, 0, |c| c.i[1] = i64::from(cur))?;
        let used = info.u[0] as usize;
        let room = SIFT_PAGE_PAYLOAD.saturating_sub(used);
        let pdata = info.p[1].cast::<u8>();
        let rem = terms.len() - i;
        let fit = wbuf_fit_piece(
            room,
            &sizes[i..],
            if first { fdl.len() } else { 0 },
            store_pos,
        );
        if fit.count == rem as i32 {
            let ed = pg_op(5, 2, |c| {
                c.p[0] = index;
                c.i[1] = i64::from(cur);
                c.u[0] = u64::from(h.format);
            })?;
            unsafe {
                page_put_piece(
                    ed.p[1],
                    ed.p[2].cast(),
                    ed.u[0] as usize,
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
                )?;
            }
            let _ = pg_op(5, 3, |c| {
                c.p[0] = index;
                c.p[1] = ed.p[0];
            })?;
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
        let lr = pg_op(5, 4, |c| {
            c.p[0] = index;
            c.u[0] = h.seg_gen;
            c.u[1] = u64::from(h.hdr);
            c.i[1] = i64::from(lane);
            c.i[2] = i64::from(cur);
            c.u[2] = hs as u64;
            c.u[3] = u64::from(lim);
            c.p[1] = (&raw mut pa).cast();
            c.b[0] = false;
            c.b[1] = crossed;
        })?;
        cur = lr.i[3] as i32;
        crossed = lr.b[1];
        if place {
            first = false;
            i += n_u;
        }
    }
    let loc = unsafe { *crate::r3_bm25_ffi::host_ops::io_ops::r3_host_rel_locator(index) };
    wbuf_open_add(&loc, h.seg_gen, 1, u64::from(dl))?;
    let fin = pg_op(5, 5, |c| c.i[1] = i64::from(cur))?;
    Ok((crossed, fin.u[0] as u32))
}

pub(super) fn wbuf_append(
    index: *mut c_void,
    tid: [u16; 3],
    terms: &[SiftTermFreq],
    dl: u32,
    fdl: &[u16],
) -> Result<bool, SiftError> {
    let mut hint = unsafe { *get_hint(index)? };
    let (buf, lane) = lock_open_tail(index, &mut hint)?;
    let (crossed, tail) = write_doc(index, &hint, lane, buf, tid, terms, dl, fdl)?;
    hint.tail[lane as usize] = tail;
    unsafe { *get_hint(index)? = hint };
    Ok(crossed)
}

pub(crate) use super::wbuf_stage::{
    aminsert, flush_all_stages, free_stages, stage_subxact, staged_any,
};

const HDR_FIELD: usize = 48 + SIFT_WBUF_WIDE_WORDS * 8 + SIFT_MAX_FIELDS * 4 + 4;

pub(crate) fn dispatch_entry(id: i32, c: &mut Bm25PgCall) -> Result<(), SiftError> {
    match id {
        1 => {
            c.u[0] = wbuf_seal(c.p[0], c.b[0])?;
        }
        2 => {
            c.u[0] = wbuf_rotate(c.p[0])?;
        }
        3 => {
            c.u[0] = wbuf_seal_vacuum(c.p[0])?;
        }
        4 => aminsert(c)?,
        5 => {
            let filter = if c.p[3].is_null() {
                None
            } else {
                // SAFETY: caller passes a `SiftWbufPageFilter` function pointer.
                Some(unsafe {
                    core::ptr::read((&raw const c.p[3]).cast::<super::wread::SiftWbufPageFilter>())
                })
            };
            let r = wbuf_open(c.p[0], unsafe { &*c.p[1].cast() }, c.p[2], filter, c.p[4])?;
            c.p[5] = r.cast();
        }
        6 => unsafe { wbuf_close(c.p[0].cast()) },
        7 => wbuf_note_walked(unsafe { &*c.p[0].cast::<RsPgWbufReader>() })?,
        8 => {
            let (nd, dl) = wbuf_totals(unsafe { &*c.p[0].cast::<RsPgWbufReader>() });
            c.u[0] = nd;
            c.u[1] = dl;
        }
        9 => unsafe {
            wbuf_skipped_fields(
                &*c.p[0].cast::<RsPgWbufReader>(),
                c.p[1].cast(),
                c.p[2].cast(),
            );
        },
        10 => {
            c.b[0] = wbuf_next(unsafe { &mut *c.p[0].cast::<RsPgWbufReader>() }, unsafe {
                &mut *c.p[1].cast::<CSiftWbufDoc>()
            })?;
        }
        11 => {
            c.b[0] = wbuf_has_docs(c.p[0], unsafe { &*c.p[1].cast() })?;
        }
        12 => {
            c.i[0] = wbuf_bulkdelete(c.p[0], unsafe { &*c.p[1].cast() }, c.p[2], c.p[3], c.p[4])?;
        }
        13 => {
            c.u[0] = wbuf_verify(c.p[0], unsafe { &*c.p[1].cast() })?;
        }
        14 => {
            wbuf_open_add(unsafe { &*c.p[0].cast() }, c.u[0], c.u[1], c.u[2])?;
        }
        15 => {
            wbuf_open_clear(unsafe { &*c.p[0].cast() }, c.u[0])?;
        }
        16 => {
            if let Some((nd, dl)) = wbuf_open_totals(unsafe { &*c.p[0].cast() }, c.u[0])? {
                c.b[0] = true;
                c.u[1] = nd;
                c.u[2] = dl;
            } else {
                c.b[0] = false;
            }
        }
        17 => wbuf_stamp_summary(c.p[0], unsafe { &*c.p[1].cast() })?,
        18 => {
            let (nd, dl, np) = wbuf_summary(c.p[0], unsafe { &*c.p[1].cast() })?;
            c.u[0] = nd;
            c.u[1] = dl;
            c.u[2] = np;
        }
        19 => unsafe {
            super::wbuf_open::init_open_table_raw(c.p[0].cast(), c.u[0] as usize);
        },
        20 => fill_piece_cb(c)?,
        21 => fill_stage_cb(c)?,
        22 => page_ruled_out_cb(c)?,
        23 => collect_docs_cb(c)?,
        24 => verify_page_cb(c)?,
        25 => flush_all_stages()?,
        26 => {
            c.b[0] = staged_any();
        }
        27 => free_stages(),
        28 => stage_subxact(c.b[0], c.b[1], c.u[0] as u32, c.u[1] as u32),
        _ => {
            return Err(SiftError::Invariant {
                msg: format!("unknown wbuf entry id {id}"),
            });
        }
    }
    Ok(())
}
