use crate::bm25::bm25::LaneSkip;
use crate::core::batch::SiftColRowC;
use crate::lane::ops::{sift_lane_next, sift_lane_open};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::pending::wbuf_flush_for_read_impl;
use crate::wbuf::ref_fetch::wbuf_ref_values_impl;
use crate::wbuf::{
    COLV_NULL, COLV_OVERFLOW, COLV_TAG_SHIFT, INVALID_XID, PageCursor, RawRec, SIFT_COL_FORMAT_KINDS,
    SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_MAX_VALUE, SIFT_COLR_CONT, SIFT_COLR_DELETED, SIFT_COLR_REF, SIFT_COLR_XMIN,
    SIFT_LANES, SIFT_PAGE_DATA_OFFSET, SIFT_WBUFPAGE_SPANS, SiftCWbufKeysC, SiftCWbufReaderC, SiftSegEntryC, WbufLaneC,
    col_page_head, col_tag_valid, def_has_kinds, get_varint_slice, key_from_tid, lane_page_head, unzigzag,
    wbuf_page_misses,
};
use core::ops::Range;
use core::ptr;
use sift_abi::bytes::PageBytes;
use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLTAG_MAX,
    SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_page::page::page_used;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(crate) type PageHook<'a> = &'a mut dyn FnMut(u32, &PageBytes, usize);
pub(crate) enum PayloadLoc {
    Page(Range<usize>),
    Joined,
    Ref(Range<usize>),
}
pub(crate) struct DecodedMeta {
    pub(crate) tid: CItemPointerData,
    pub(crate) deleted: bool,
    pub(crate) xmin: u32,
    pub(crate) loc: PayloadLoc,
}
pub(crate) fn wbuf_open_lazy_impl(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    mcxt: Option<&HostMemCtx>,
) -> Result<Box<SiftCWbufReaderC>, SiftError> {
    wbuf_flush_for_read_impl(index)?;
    Ok(SiftCWbufReaderC::new_boxed(index, *entry, schema, mcxt))
}
pub(crate) fn wbuf_load_heads_impl(r: &mut SiftCWbufReaderC) -> Result<(), SiftError> {
    // SAFETY: the relation stays open while the reader exists, and the two entries share layout.
    r.it = unsafe { sift_lane_open(r.index().as_ptr(), &*(&raw const r.entry).cast()) }?;
    Ok(())
}
pub(crate) fn wbuf_open_impl(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    mcxt: Option<&HostMemCtx>,
) -> Result<Box<SiftCWbufReaderC>, SiftError> {
    let mut r = wbuf_open_lazy_impl(index, entry, schema, mcxt)?;
    wbuf_load_heads_impl(&mut r)?;
    Ok(r)
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_cwbuf_open(
    index: *mut HostRel,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    out: &mut *mut SiftCWbufReaderC,
) -> Result<(), SiftError> {
    unsafe {
        *out = Box::into_raw(wbuf_open_impl(&*index, entry, &*schema, mcxt.as_ref())?);
        Ok(())
    }
}
pub unsafe fn sift_cwbuf_close(r: *mut SiftCWbufReaderC) {
    unsafe { sift_pg_base::guard::drop_raw_box(r) };
}
pub(crate) fn wbuf_reader_keys(rr: &mut SiftCWbufReaderC, keys: Option<&SiftCWbufKeysC>) {
    if u16::from(rr.entry.format) < SIFT_COL_FORMAT_WBUFKEY as u16 {
        return;
    }
    rr.keys = keys.copied();
}
pub(crate) fn wbuf_keys_plan_impl(r: &mut SiftCWbufReaderC) -> Result<(), SiftError> {
    for l in 0..SIFT_LANES {
        let head = r.it.heads()[l];
        if head == INVALID_BLOCK_NUMBER {
            continue;
        }
        r.it.follow(head);
        r.prev_spans = false;
        while next_lane_page(r)? {}
    }
    Ok(())
}
fn next_lane_page(r: &mut SiftCWbufReaderC) -> Result<bool, SiftError> {
    let (keys, prev_spans, page_recs, read_recs) = (r.keys, &mut r.prev_spans, &mut r.page_recs, &mut r.read_recs);
    let mut misses = |page: &PageBytes| {
        let h = col_page_head(page);
        let spans = (h.lane.flags & SIFT_WBUFPAGE_SPANS) != 0;
        let skip = !spans && !*prev_spans && keys.is_some_and(|k| wbuf_page_misses(&h, &k));
        *prev_spans = spans;
        *page_recs += u64::from(h.lane.nrecs);
        *read_recs += if skip { 0 } else { u64::from(h.lane.nrecs) };
        Ok(skip)
    };
    let skip: Option<LaneSkip<'_>> = keys.as_ref().map(|_| &mut misses as LaneSkip<'_>);
    let idx_ptr = r.index.as_ptr();
    let read = unsafe { sift_lane_next(idx_ptr, r.entry.r#gen, &mut r.it, &mut r.page, r.hs, skip) }?;
    r.skipped = read == Some(true);
    Ok(read.is_some())
}
fn advance_page(r: &mut SiftCWbufReaderC, on_page: &mut Option<PageHook<'_>>) -> Result<bool, SiftError> {
    if !next_lane_page(r)? {
        return Ok(false);
    }
    r.pos = 0;
    r.used = page_used(&*r.page).saturating_sub(r.hs);
    r.pflags = lane_page_head(&r.page).flags;
    if r.skipped {
        r.used = 0;
        return Ok(true);
    }
    r.refready = false;
    if let Some(cb) = on_page.as_deref_mut() {
        cb(r.it.block(), &r.page, r.used);
    }
    Ok(true)
}
pub(crate) fn wbuf_page_dead_list_impl(
    hs: usize,
    page: &PageBytes,
    from: usize,
    upto: usize,
    mut out: Option<(&mut [u32], &mut [u64])>,
) -> Result<u32, SiftError> {
    let mut c = PageCursor::new(page, hs);
    c.pos = from;
    let mut n = 0usize;
    while c.pos < c.used() && c.pos < upto {
        let (h, _, at) = c.next_rec()?;
        if (h.flags & SIFT_COLR_DELETED) != 0 {
            if let Some((pos, key)) = out.as_mut()
                && n < pos.len().min(key.len())
            {
                pos[n] = at as u32;
                key[n] = key_from_tid(h.tid);
            }
            n += 1;
        }
    }
    Ok(n as u32)
}
impl SiftCWbufReaderC {
    pub(crate) fn damage(&self, detail: String) -> SiftError {
        let name = crate::store::store::rel_name(self.index());
        crate::common::corrupt_index_err(format!("sift index \"{name}\" is corrupted"), detail)
    }
    fn payload_slice(&self, loc: &PayloadLoc) -> &[u8] {
        match loc {
            PayloadLoc::Page(rng) => &self.page[rng.clone()],
            PayloadLoc::Joined => &self.joined,
            PayloadLoc::Ref(rng) => {
                if rng.is_empty() {
                    &[]
                } else {
                    unsafe { opt_slice(self.refpay.data.cast::<u8>().add(rng.start), rng.len()) }
                }
            }
        }
    }
}
fn join_pieces(r: &mut SiftCWbufReaderC, on_page: &mut Option<PageHook<'_>>) -> Result<bool, SiftError> {
    while r.pos >= r.used && (r.pflags & SIFT_WBUFPAGE_SPANS) != 0 {
        if !r.it.has_next() {
            return Err(r.damage(format!("A page of write buffer {} spans past the end of its lane.", r.entry.r#gen)));
        }
        let _ = advance_page(r, on_page)?;
        if r.pos >= r.used {
            return Ok(false);
        }
        let mut c = PageCursor::new(&r.page, r.hs);
        c.pos = r.pos;
        let (h, pay, _) = c.next_rec()?;
        if (h.flags & SIFT_COLR_CONT) == 0 {
            return Ok(false);
        }
        r.pos = c.pos;
        r.joined.extend_from_slice(pay);
    }
    Ok(true)
}
fn next_rec(r: &mut SiftCWbufReaderC, on_page: &mut Option<PageHook<'_>>) -> Result<Option<DecodedMeta>, SiftError> {
    loop {
        if r.pos >= r.used {
            if !advance_page(r, on_page)? {
                return Ok(None);
            }
            continue;
        }
        let (pos, h, pay_start, pay_len) = {
            let mut c = PageCursor::new(&r.page, r.hs);
            c.pos = r.pos;
            let (h, pay, at) = c.next_rec()?;
            let start = SIFT_PAGE_DATA_OFFSET + r.hs + at + size_of::<crate::wbuf::SiftColRecHeadC>();
            let len = pay.len();
            r.pos = c.pos;
            (at, h, start, len)
        };
        if (h.flags & SIFT_COLR_CONT) != 0 {
            return Err(r.damage(format!("A continuation record of segment {} has no first piece.", r.entry.r#gen)));
        }
        let deleted = (h.flags & SIFT_COLR_DELETED) != 0;
        let (mut pstart, mut plen, mut xmin) = (pay_start, pay_len, INVALID_XID);
        if (h.flags & SIFT_COLR_XMIN) != 0 {
            if plen < size_of::<u32>() {
                return Err(r.damage(format!(
                    "A record of segment {} has an xmin flag and {plen} payload bytes.",
                    r.entry.r#gen
                )));
            }
            xmin = u32::from_ne_bytes(r.page[pstart..pstart + 4].try_into().unwrap_or([0; 4]));
            pstart += size_of::<u32>();
            plen -= size_of::<u32>();
        }
        if (h.flags & SIFT_COLR_REF) != 0 {
            if deleted {
                continue;
            }
            let Some(rng) = wbuf_ref_values_impl(r, pos)? else {
                continue;
            };
            return Ok(Some(DecodedMeta { tid: h.tid, deleted, xmin, loc: PayloadLoc::Ref(rng) }));
        }
        if r.pos < r.used || (r.pflags & SIFT_WBUFPAGE_SPANS) == 0 {
            return Ok(Some(DecodedMeta { tid: h.tid, deleted, xmin, loc: PayloadLoc::Page(pstart..pstart + plen) }));
        }
        r.joined.clear();
        r.joined.extend_from_slice(&r.page[pstart..pstart + plen]);
        if join_pieces(r, on_page)? {
            return Ok(Some(DecodedMeta { tid: h.tid, deleted, xmin, loc: PayloadLoc::Joined }));
        }
        r.torn = true;
    }
}
pub(crate) fn wbuf_get_value_impl<'a>(
    r: &SiftCWbufReaderC,
    def: &SiftColDef,
    input: &'a [u8],
    v: &mut SiftColValueC,
) -> Result<&'a [u8], SiftError> {
    let Some((&flag, mut cur)) = input.split_first() else {
        return Err(r.damage(format!("A record of write buffer {} ends inside a value.", r.entry.r#gen)));
    };
    *v = FromZeros::new_zeroed();
    v.isnull = (flag & (COLV_NULL | COLV_OVERFLOW)) != 0;
    v.overflow = (flag & COLV_OVERFLOW) != 0;
    v.tag = flag >> COLV_TAG_SHIFT;
    if v.tag > SIFT_COLTAG_MAX || !unsafe { col_tag_valid(v) } {
        return Err(r.damage(format!("A record of write buffer {} has the flag byte 0x{flag:02x}.", r.entry.r#gen)));
    }
    if u16::from(r.entry.format) < SIFT_COL_FORMAT_KINDS
        && unsafe { def_has_kinds(def) }
        && v.tag == SIFT_COLTAG_UNKNOWN
        && !v.overflow
        && (v.isnull || (def.flags & SIFT_COLD_ASTEXT) != 0)
    {
        v.tag = SIFT_COLTAG_UNSURE;
    }
    if v.isnull {
        return Ok(cur);
    }
    if def.kind == SIFT_COLK_GROUP {
        let Some((next, x)) = get_varint_slice(cur) else {
            return Err(r.damage(format!("A record of write buffer {} ends inside a varint.", r.entry.r#gen)));
        };
        v.v = x as usize;
        return Ok(next);
    }
    match def.store {
        SIFT_COLS_INT => {
            let Some((next, x)) = get_varint_slice(cur) else {
                return Err(r.damage(format!("A record of write buffer {} ends inside a varint.", r.entry.r#gen)));
            };
            v.v = unzigzag(x) as usize;
            cur = next;
        }
        SIFT_COLS_F4 | SIFT_COLS_F8 => {
            let need = if def.store == SIFT_COLS_F4 { size_of::<f32>() } else { size_of::<f64>() };
            if cur.len() < need {
                return Err(r.damage(format!("A record of write buffer {} ends inside a value.", r.entry.r#gen)));
            }
            let f = if def.store == SIFT_COLS_F4 {
                f64::from(f32::from_ne_bytes(cur[..4].try_into().unwrap_or([0; 4])))
            } else {
                f64::from_ne_bytes(cur[..8].try_into().unwrap_or([0; 8]))
            };
            v.v = f.to_bits() as usize;
            cur = &cur[need..];
        }
        SIFT_COLS_STR => {
            let Some((next, x)) = get_varint_slice(cur) else {
                return Err(r.damage(format!("A record of write buffer {} ends inside a varint.", r.entry.r#gen)));
            };
            if x > SIFT_COL_MAX_VALUE {
                return Err(
                    r.damage(format!("A record of write buffer {} holds a string of {x} bytes.", r.entry.r#gen))
                );
            }
            let slen = x as usize;
            if next.len() < slen {
                return Err(r.damage(format!("A record of write buffer {} ends inside a value.", r.entry.r#gen)));
            }
            v.len = x as u32;
            v.v = next.as_ptr() as usize;
            cur = &next[slen..];
        }
        _ => {}
    }
    Ok(cur)
}
pub(crate) fn wbuf_decode_row_impl(
    r: &mut SiftCWbufReaderC,
    rec: &RawRec<'_>,
    row: &mut SiftColRowC,
) -> Result<(), SiftError> {
    let (cols, ncols) = unsafe {
        let s = r.schema.as_ref();
        (s.cols(), s.ncols_raw())
    };
    let mut p = rec.payload;
    for (id, def) in cols.iter().enumerate() {
        r.elem[id] = ptr::null_mut();
        if def.parent < 0 {
            let mut val = FromZeros::new_zeroed();
            p = wbuf_get_value_impl(r, def, p, &mut val)?;
            r.val[id] = val;
        }
    }
    let (rem, mut total) = (p.len(), 0u64);
    for def in cols {
        if def.parent >= 0 {
            let pv = &r.val[def.parent as usize];
            let n = if pv.isnull { 0u64 } else { pv.v as u64 };
            if n > rem as u64 {
                return Err(r.damage(format!(
                    "A record of write buffer {} counts {n} elements in {rem} bytes.",
                    r.entry.r#gen
                )));
            }
            total += n;
        }
    }
    if total > rem as u64 {
        return Err(
            r.damage(format!("A record of write buffer {} counts {total} elements in {rem} bytes.", r.entry.r#gen))
        );
    }
    let need = (total as usize).max(1);
    if r.evals.len() < need {
        r.evals.resize(need, FromZeros::new_zeroed());
    }
    let mut off = 0usize;
    let evals_base = r.evals.as_mut_ptr();
    for (id, def) in cols.iter().enumerate() {
        if def.parent >= 0 {
            let pv = &r.val[def.parent as usize];
            let n = if pv.isnull { 0usize } else { pv.v };
            r.elem[id] = unsafe { evals_base.add(off) };
            for j in 0..n {
                let mut ev = FromZeros::new_zeroed();
                p = wbuf_get_value_impl(r, def, p, &mut ev)?;
                r.evals[off + j] = ev;
            }
            off += n;
        }
    }
    if !p.is_empty() {
        return Err(r.damage(format!(
            "A record of write buffer {} has {} bytes past its last value.",
            r.entry.r#gen,
            p.len()
        )));
    }
    row.tid = rec.tid;
    row.ncols = ncols;
    row.val = r.val.as_mut_ptr();
    row.elem = r.elem.as_mut_ptr();
    Ok(())
}
pub(crate) fn cwbuf_next_impl(
    r: &mut SiftCWbufReaderC,
    row: &mut SiftColRowC,
    deleted: &mut bool,
) -> Result<bool, SiftError> {
    let Some(meta) = next_rec(r, &mut None)? else {
        return Ok(false);
    };
    let (ptr, len) = {
        let sl = r.payload_slice(&meta.loc);
        (sl.as_ptr(), sl.len())
    };
    // SAFETY: `ptr..ptr+len` lies in `r.page`, `r.joined`, or `r.refpay`, none of which
    // `wbuf_decode_row_impl` modifies (it writes only to `r.val`, `r.elem`, `r.evals`).
    let payload = unsafe { opt_slice(ptr, len) };
    let rec = RawRec { tid: meta.tid, xmin: meta.xmin, payload };
    wbuf_decode_row_impl(r, &rec, row)?;
    *deleted = meta.deleted;
    Ok(true)
}
#[cfg(feature = "testing")]
pub(crate) fn sift_rs_cwbuf_next(
    r: &mut SiftCWbufReaderC,
    row: &mut SiftColRowC,
    deleted: &mut bool,
    out: &mut bool,
) -> Result<(), SiftError> {
    *out = cwbuf_next_impl(r, row, deleted)?;
    Ok(())
}
pub(crate) fn wbuf_read_lane_impl<F>(
    r: &mut SiftCWbufReaderC,
    head: u32,
    l: &mut WbufLaneC,
    mut on_page: Option<PageHook<'_>>,
    mut on_rec: F,
) -> Result<(), SiftError>
where
    F: FnMut(&SiftCWbufReaderC, &RawRec<'_>) -> Result<(), SiftError>,
{
    let startblk = if l.blk != INVALID_BLOCK_NUMBER { l.blk } else { head };
    let startpos = if l.blk != INVALID_BLOCK_NUMBER { l.pos } else { 0 };
    let (wblk, wpos);
    let mut first = true;
    r.it.follow(startblk);
    r.prev_spans = false;
    loop {
        if first || r.pos >= r.used {
            if !advance_page(r, &mut on_page)? {
                wblk = r.it.block();
                wpos = r.pos;
                break;
            }
            if first {
                r.pos = startpos;
            }
            first = false;
            continue;
        }
        let (rowblk, rowpos) = (r.it.block(), r.pos);
        r.torn = false;
        let Some(meta) = next_rec(r, &mut on_page)? else {
            if r.torn {
                wblk = rowblk;
                wpos = rowpos;
            } else {
                wblk = r.it.block();
                wpos = r.pos;
            }
            break;
        };
        if !meta.deleted {
            let rec = RawRec { tid: meta.tid, xmin: meta.xmin, payload: r.payload_slice(&meta.loc) };
            on_rec(r, &rec)?;
        }
    }
    l.blk = wblk;
    l.pos = wpos;
    Ok(())
}
