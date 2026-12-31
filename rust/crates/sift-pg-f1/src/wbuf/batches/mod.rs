use crate::common::{err_from_buf, pg_alloc_aligned as pg_alloc, pg_free, pg_realloc};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::core::xstamp::SiftXWaitC;
use crate::execution_kernels::{sift_cache_delete_context, sift_host_mcxt_register_cb};
use crate::table::col::api::SiftColSchema;
use crate::wbuf::core_wbuf::corrupt_index;
use crate::wbuf::read::{
    wbuf_decode_row_impl, wbuf_keys_plan_impl, wbuf_load_heads_impl, wbuf_open_impl, wbuf_open_lazy_impl,
    wbuf_page_dead_list_impl, wbuf_read_lane_impl, wbuf_reader_keys,
};
use crate::wbuf::{
    INVALID_XID, RawRec, SIFT_COL_FORMAT_WBUFKEY, SIFT_LANES, SiftCWbufKeysC, SiftCWbufReaderC, SiftCWbufTokenC,
    SiftSegEntryC, SiftWbufSetStatsC, WbufLaneC, XST_ABORTED, XST_COMMITTED, XST_NONE, XST_OPEN, allocset_cache_try,
    block_sb, cache_commit_try, cache_create_context_try, cache_register_sets, cbatch_add_try, cbatch_create_try,
    cbatch_mark_dead_try, cbatch_reset_try, gen_context_create_try, key_block, key_from_tid, mcxt_mem_allocated,
    page_lsn, read_wbuf_page_try, rel_locator, rel_needs_wal, wbuf_xst_of, xid_advance,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::bytes::PageBytes;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::xid::{xid_follows, xid_follows_or_equals};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_base::zero::FromZeros;
const SET_XOPEN: usize = 16;
const BATCH_SETS: usize = 4;
const KEY_READS: usize = 4;
const WRITTEN_SLOTS: usize = 4;
#[cfg(feature = "host-pg")]
use crate::leaf::write_buffer_hooks::written_ring_slot;
#[derive(Copy, Clone)]
struct Held {
    key: u64,
    tid: CItemPointerData,
    seq: u32,
    len: u32,
    xmin: u32,
    xst: u8,
    payload: *const u8,
}
struct Fresh {
    _arena: Option<PgMemCtx<'static>>,
    bytes: usize,
    held: Vec<Held>,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct PageStampC {
    blk: u32,
    lsn: u64,
    used: usize,
    dead: u32,
    dpos: *mut u32,
}
#[repr(C)]
struct StampListC {
    hs: usize,
    cx: *mut HostMemCtx,
    p: *mut PageStampC,
    n: c_int,
    cap: c_int,
    stale: bool,
}
#[repr(C)]
struct BatchSetC {
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    schema_hash: u32,
    db: u32,
    rel: u32,
    seg_gen: u64,
    serial: u64,
    fills: u32,
    dirver: u32,
    lane: [WbufLaneC; SIFT_LANES],
    stamp: [StampListC; SIFT_LANES],
    n: c_int,
    cap: c_int,
    b: *mut *mut SiftColBatchC,
    refs: c_int,
    kept: bool,
    dups: bool,
    used: u64,
    recbytes: usize,
    xtop: u32,
    xlast: u32,
    xopen: [u32; SET_XOPEN],
    nopen: c_int,
    xbad: bool,
}
sift_pg_base::from_zeros!(BatchSetC);
#[derive(Copy, Clone, Default)]
struct KeyReads {
    db: u32,
    rel: u32,
    seg_gen: u64,
    spent: u64,
    last: u64,
    recs: u64,
    used: u64,
}
#[derive(Copy, Clone, Default, Eq, PartialEq)]
struct WrittenEntry {
    db: u32,
    rel: u32,
    seg_gen: u64,
}
#[derive(Copy, Clone, Default)]
pub(crate) struct KeyRead {
    page_recs: u64,
    read_recs: u64,
    decoded: u64,
}
struct BatchesCache {
    sets_cxt: *mut HostMemCtx,
    sets: [Option<NonNull<BatchSetC>>; BATCH_SETS],
    serial: u64,
    last_set: SiftWbufSetStatsC,
    key_reads: [KeyReads; KEY_READS],
    key_reads_clock: u64,
    written: [WrittenEntry; WRITTEN_SLOTS],
    #[cfg_attr(feature = "host-pg", allow(dead_code))]
    written_ring: usize,
}
impl Default for BatchesCache {
    fn default() -> Self {
        Self {
            sets_cxt: ptr::null_mut(),
            sets: [None; BATCH_SETS],
            serial: 0,
            last_set: SiftWbufSetStatsC::default(),
            key_reads: [KeyReads::default(); KEY_READS],
            key_reads_clock: 0,
            written: [WrittenEntry::default(); WRITTEN_SLOTS],
            written_ring: 0,
        }
    }
}
sift_pg_base::pg_backend_local! {
    static BCACHE: RefCell<BatchesCache> = RefCell::new(BatchesCache::default());
}
pub unsafe fn sift_cwbuf_last_set(out: *mut SiftWbufSetStatsC) {
    unsafe { sift_pg_base::guard::write_opt(out, BCACHE.with(|c| c.borrow().last_set)) };
}
pub fn sift_cwbuf_key_reads_reset() {
    BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        c.key_reads = [KeyReads::default(); KEY_READS];
        c.written = [WrittenEntry::default(); WRITTEN_SLOTS];
    });
}
pub(crate) fn wbuf_note_written_impl(index: &HostRel, seg_gen: u64) {
    let mut loc = CRelFileLocator::default();
    unsafe { rel_locator(index.as_ptr().cast(), &mut loc) };
    let w = WrittenEntry { db: loc.db_oid, rel: loc.rel_number, seg_gen };
    BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        if c.written.contains(&w) {
            return;
        }
        #[cfg(feature = "host-pg")]
        let slot = written_ring_slot() as usize;
        #[cfg(not(feature = "host-pg"))]
        let slot = {
            let s = c.written_ring % WRITTEN_SLOTS;
            c.written_ring = c.written_ring.wrapping_add(1);
            s
        };
        c.written[slot] = w;
    });
}
fn stamp_same(index: &HostRel, hs: usize, page: &PageBytes, st: &PageStampC) -> Result<bool, SiftError> {
    if unsafe { page_lsn(page.as_ptr().cast_mut()) == st.lsn && rel_needs_wal(index.as_ptr().cast()) } {
        return Ok(true);
    }
    Ok(wbuf_page_dead_list_impl(hs, page, 0, st.used, None)? == st.dead)
}
fn stamp_dead(
    sl: &StampListC,
    st: &mut PageStampC,
    page: &PageBytes,
    from: usize,
    upto: usize,
) -> Result<(), SiftError> {
    let n = wbuf_page_dead_list_impl(sl.hs, page, from, upto, None)?;
    if n == 0 {
        return Ok(());
    }
    let total = (st.dead + n) as usize;
    let bytes = total * size_of::<u32>();
    let mut keys = vec![0u64; n as usize];
    let dst = unsafe {
        st.dpos = if st.dpos.is_null() {
            pg_alloc(sl.cx, bytes, 8, false)?.cast()
        } else {
            pg_realloc(st.dpos.cast(), bytes)?.cast()
        };
        crate::guard::opt_slice_mut(st.dpos.add(st.dead as usize), n as usize)
    };
    let _ = wbuf_page_dead_list_impl(sl.hs, page, from, upto, Some((dst, &mut keys)))?;
    st.dead += n;
    Ok(())
}
fn stamp_on_page(index: &HostRel, sl: &mut StampListC, blk: u32, page: &PageBytes, used: usize) {
    unsafe {
        let lsn = page_lsn(page.as_ptr().cast_mut());
        if sl.n > 0 {
            let last = &mut *sl.p.add((sl.n - 1) as usize);
            if last.blk == blk {
                if !stamp_same(index, sl.hs, page, last).unwrap_or(false) {
                    sl.stale = true;
                }
                let _ = stamp_dead(sl, last, page, last.used, used);
                last.lsn = lsn;
                last.used = used;
                return;
            }
        }
        if sl.n == sl.cap {
            let new_cap = if sl.cap > 0 { 2 * sl.cap } else { 16 };
            let bytes = (new_cap as usize) * size_of::<PageStampC>();
            let grown = if sl.p.is_null() { pg_alloc(sl.cx, bytes, 8, true) } else { pg_realloc(sl.p.cast(), bytes) };
            let Ok(ptr_new) = grown else {
                sl.stale = true;
                return;
            };
            sl.p = ptr_new.cast();
            sl.cap = new_cap;
        }
        let slot = &mut *sl.p.add(sl.n as usize);
        *slot = PageStampC { blk, lsn, used, dead: 0, dpos: ptr::null_mut() };
        sl.n += 1;
        if stamp_dead(sl, slot, page, 0, used).is_err() {
            sl.stale = true;
        }
    }
}
fn fresh_read(
    r: &mut SiftCWbufReaderC,
    lane: &mut [WbufLaneC; SIFT_LANES],
    mut stamp: Option<&mut [StampListC; SIFT_LANES]>,
) -> Result<Fresh, SiftError> {
    crate::core::misc_state::wbuf_xst_forget();
    unsafe {
        let arena_raw = gen_context_create_try(c"sift col write buffer records".as_ptr())?;
        let arena = PgMemCtx::from_owned(arena_raw);
        let mut f = Fresh { _arena: arena, bytes: 0, held: Vec::with_capacity(256) };
        if !lane.iter().all(|l| l.blk != INVALID_BLOCK_NUMBER) {
            wbuf_load_heads_impl(r)?;
        }
        let idx_ptr = r.index;
        let index = idx_ptr.as_ref();
        for (l, lane_st) in lane.iter_mut().enumerate() {
            let head = r.it.heads()[l];
            if lane_st.blk == INVALID_BLOCK_NUMBER && head == INVALID_BLOCK_NUMBER {
                continue;
            }
            let mut stamp_cb = stamp.as_deref_mut().map(|arr| {
                let sl = &mut arr[l];
                sl.hs = r.hs;
                sl.stale = false;
                move |blk: u32, page: &PageBytes, used: usize| stamp_on_page(index, sl, blk, page, used)
            });
            let hook = stamp_cb.as_mut().map(|cb| cb as crate::wbuf::read::PageHook<'_>);
            wbuf_read_lane_impl(r, head, lane_st, hook, |_rr, rec| {
                let xst = wbuf_xst_of(rec.xmin);
                if xst == XST_ABORTED {
                    return Ok(());
                }
                let copy = pg_alloc(arena_raw, rec.payload.len().max(1), 1, false)? as *mut u8;
                if !rec.payload.is_empty() {
                    sift_pg_base::guard::copy_opt(rec.payload.as_ptr(), copy, rec.payload.len());
                }
                let seq = f.held.len() as u32;
                f.held.push(Held {
                    key: key_from_tid(rec.tid),
                    tid: rec.tid,
                    seq,
                    len: rec.payload.len() as u32,
                    xmin: rec.xmin,
                    xst,
                    payload: copy,
                });
                f.bytes += rec.payload.len();
                Ok(())
            })?;
        }
        sift_host::sort::sort_by(&mut f.held[..], &mut |a, b| a.key.cmp(&b.key).then_with(|| a.seq.cmp(&b.seq)));
        Ok(f)
    }
}
fn set_find(s: &BatchSetC, sb: u32) -> (usize, bool) {
    unsafe {
        let batches = crate::guard::opt_slice(s.b, s.n.max(0) as usize);
        let n = batches.len();
        if n > 0 {
            let last_sb = (*batches[n - 1]).sb;
            if last_sb <= sb {
                return (n - usize::from(last_sb == sb), last_sb == sb);
            }
        }
        let lo = sift_host::sort::partition_point_usize(0, n, |m| (*batches[m]).sb < sb);
        (lo, lo < n && (*batches[lo]).sb == sb)
    }
}
fn set_note(s: &mut BatchSetC, h: &Held) {
    if s.xbad {
        return;
    }
    if h.xst == XST_NONE {
        s.xbad = true;
        return;
    }
    if h.xmin == s.xlast {
        return;
    }
    s.xlast = h.xmin;
    if h.xst == XST_COMMITTED {
        if s.xtop == INVALID_XID || xid_follows(h.xmin, s.xtop) {
            s.xtop = h.xmin;
        }
    } else if h.xst == XST_OPEN {
        let nopen = s.nopen as usize;
        if s.xopen[..nopen].contains(&h.xmin) {
            return;
        }
        if nopen == SET_XOPEN {
            s.xbad = true;
        } else {
            s.xopen[nopen] = h.xmin;
            s.nopen += 1;
        }
    } else {
        s.xbad = true;
    }
}
fn set_stamp(s: &mut BatchSetC) -> u32 {
    crate::core::misc_state::wbuf_xst_forget();
    while s.nopen > 0 && !s.xbad {
        let x = s.xopen[0];
        let st = unsafe { wbuf_xst_of(x) };
        if st == XST_COMMITTED {
            if s.xtop == INVALID_XID || xid_follows(x, s.xtop) {
                s.xtop = x;
            }
            s.nopen -= 1;
            s.xopen[0] = s.xopen[s.nopen as usize];
        } else if st == XST_OPEN {
            return INVALID_XID;
        } else {
            s.xbad = true;
        }
    }
    if s.xbad || s.xtop == INVALID_XID { INVALID_XID } else { xid_advance(s.xtop) }
}
fn batch_drop_image(b: &mut SiftColBatchC) {
    if b.image.is_null() {
        return;
    }
    unsafe {
        let img = &*b.image;
        pg_free(img.buf);
        pg_free(img.zones);
        pg_free(b.image);
    }
    b.image = ptr::null_mut();
}
fn set_fill(s: &mut BatchSetC, r: &mut SiftCWbufReaderC, f: &Fresh) -> Result<bool, SiftError> {
    s.recbytes += f.bytes;
    let mut row = SiftColRowC::default();
    unsafe {
        for i in 0..f.held.len() {
            let h = &f.held[i];
            if i > 0 && h.key == f.held[i - 1].key {
                s.dups = true;
                continue;
            }
            let sb = block_sb(key_block(h.key));
            let (pos, found) = set_find(s, sb);
            let b: *mut SiftColBatchC = if found {
                let bp = *s.b.add(pos);
                let bref = &*bp;
                if bref.nrows > 0 && h.key <= *bref.keys.add((bref.nrows - 1) as usize) {
                    return Ok(false);
                }
                bp
            } else {
                let bp = cbatch_create_try(s.cx, s.schema)?;
                cbatch_reset_try(bp, sb)?;
                if s.n == s.cap {
                    let new_cap = if s.cap > 0 { 2 * s.cap } else { 8 };
                    let bytes = (new_cap as usize) * size_of::<*mut SiftColBatchC>();
                    s.b = if s.b.is_null() {
                        pg_alloc(s.cx, bytes, 8, false)?.cast()
                    } else {
                        pg_realloc(s.b.cast(), bytes)?.cast()
                    };
                    s.cap = new_cap;
                }
                let tail = (s.n as usize) - pos;
                if tail > 0 {
                    ptr::copy(s.b.add(pos), s.b.add(pos + 1), tail);
                }
                *s.b.add(pos) = bp;
                s.n += 1;
                bp
            };
            batch_drop_image(&mut *b);
            set_note(s, h);
            let rec = RawRec { tid: h.tid, xmin: h.xmin, payload: crate::guard::opt_slice(h.payload, h.len as usize) };
            wbuf_decode_row_impl(r, &rec, &mut row)?;
            cbatch_add_try(b, &row)?;
        }
    }
    Ok(true)
}
fn fresh_stamp(f: &Fresh) -> SiftXWaitC {
    let mut w: SiftXWaitC = FromZeros::new_zeroed();
    w.top = INVALID_XID;
    for h in &f.held {
        let bad = (h.xst != XST_COMMITTED && h.xst != XST_OPEN)
            || (h.xst == XST_OPEN && !unsafe { crate::core::xstamp::sift_xwait_note(&mut w, h.xmin) });
        if bad {
            w.top = INVALID_XID;
            return w;
        }
        if w.top == INVALID_XID || xid_follows(h.xmin, w.top) {
            w.top = h.xmin;
        }
    }
    w
}
fn inserted_since_ref(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    x: u32,
) -> Result<u64, SiftError> {
    let tmp_raw = crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer inserters")?;
    let (_tmp, _old_mcxt, mut r) = unsafe {
        let tmp = PgMemCtx::from_owned(tmp_raw);
        let old = PgMcxtGuard::switch(tmp_raw);
        let r = wbuf_open_impl(index, entry, schema, tmp_raw.as_ref())?;
        (tmp, old, r)
    };
    let mut lane = [WbufLaneC { blk: INVALID_BLOCK_NUMBER, pos: 0 }; SIFT_LANES];
    let f = fresh_read(&mut r, &mut lane, None)?;
    Ok(f.held.iter().filter(|h| h.xst == XST_NONE || h.xmin == INVALID_XID || xid_follows_or_equals(h.xmin, x)).count()
        as u64)
}
pub unsafe fn sift_rs_cwbuf_inserted_since(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    x: u32,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let (idx, eref, sref) = (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            entry.as_ref().ok_or_else(|| SiftError::invalid("null entry"))?,
            schema.as_ref().ok_or_else(|| SiftError::invalid("null schema"))?,
        );
        sift_pg_base::guard::write_opt(out, inserted_since_ref(idx, eref, sref, x)?);
        Ok(())
    }
}
struct BatchesReadOut {
    batches: *mut *mut SiftColBatchC,
    n: c_int,
    stamp: SiftXWaitC,
    scan_stamp: u32,
    kr: KeyRead,
}
fn batches_read(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    keys: Option<&SiftCWbufKeysC>,
    mcxt: Option<&HostMemCtx>,
    want_stamp: bool,
    want_scan_stamp: bool,
) -> Result<BatchesReadOut, SiftError> {
    let tmp_raw = crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer batches")?;
    let (_tmp, _old_mcxt, mut r) = unsafe {
        let tmp = PgMemCtx::from_owned(tmp_raw);
        let old = PgMcxtGuard::switch(tmp_raw);
        let r = wbuf_open_impl(index, entry, schema, tmp_raw.as_ref())?;
        (tmp, old, r)
    };
    if keys.is_some() {
        wbuf_reader_keys(&mut r, keys);
    }
    let mut s: BatchSetC = FromZeros::new_zeroed();
    s.cx = mcxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
    s.schema = schema;
    let mut lane = [WbufLaneC { blk: INVALID_BLOCK_NUMBER, pos: 0 }; SIFT_LANES];
    let f = fresh_read(&mut r, &mut lane, None)?;
    if !set_fill(&mut s, &mut r, &f)? {
        return Err(corrupt_index(format!("A write buffer record of segment {} repeats an address.", entry.r#gen)));
    }
    let stamp = if want_stamp { fresh_stamp(&f) } else { FromZeros::new_zeroed() };
    let scan_stamp = if want_scan_stamp { set_stamp(&mut s) } else { 0 };
    let kr = KeyRead { page_recs: r.page_recs, read_recs: r.read_recs, decoded: f.held.len() as u64 };
    Ok(BatchesReadOut { batches: s.b, n: s.n, stamp, scan_stamp, kr })
}
pub(crate) mod cache;
pub use cache::*;
