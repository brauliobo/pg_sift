use crate::common::err_from_buf;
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
    page_lsn, read_wbuf_page_try, rel_needs_wal, wbuf_xst_of, xid_advance,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::bytes::PageBytes;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::xid::{xid_follows, xid_follows_or_equals};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::free_opt;
use sift_pg_base::pg::PgVec;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard, PgMemCtx};
use sift_pg_base::zero::FromZeros;
const SET_XOPEN: usize = 16;
const BATCH_SETS: usize = 4;
const KEY_READS: usize = 4;
const WRITTEN_SLOTS: usize = 4;
#[cfg(feature = "host-pg")]
use crate::leaf::write_buffer_hooks::written_ring_slot;
#[derive(Copy, Clone)]
struct Held<'a> {
    key: u64,
    tid: CItemPointerData,
    seq: u32,
    xmin: u32,
    xst: u8,
    payload: &'a [u8],
}
struct Fresh<'a> {
    bytes: usize,
    held: Vec<Held<'a>>,
}
struct PageStamp<'a> {
    blk: u32,
    lsn: u64,
    used: usize,
    dpos: PgVec<'a, u32>,
}
struct StampList<'a> {
    hs: usize,
    cx: McxtRef<'a>,
    pages: PgVec<'a, PageStamp<'a>>,
    stale: bool,
}
type Batches = Vec<NonNull<SiftColBatchC>>;
struct BatchSet<'a> {
    cx: McxtRef<'a>,
    schema: NonNull<SiftColSchema>,
    schema_hash: u32,
    db: u32,
    rel: u32,
    seg_gen: u64,
    serial: u64,
    fills: u32,
    dirver: u32,
    lane: [WbufLaneC; SIFT_LANES],
    stamp: [StampList<'a>; SIFT_LANES],
    batches: PgVec<'a, NonNull<SiftColBatchC>>,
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
impl<'a> BatchSet<'a> {
    fn new(cx: McxtRef<'a>, schema: &SiftColSchema) -> Self {
        Self {
            cx,
            schema: NonNull::from(schema),
            schema_hash: schema.hash,
            db: 0,
            rel: 0,
            seg_gen: 0,
            serial: 0,
            fills: 0,
            dirver: 0,
            lane: [WbufLaneC { blk: INVALID_BLOCK_NUMBER, pos: 0 }; SIFT_LANES],
            stamp: core::array::from_fn(|_| StampList { hs: 0, cx, pages: PgVec::new_in(cx), stale: false }),
            batches: PgVec::new_in(cx),
            refs: 0,
            kept: false,
            dups: false,
            used: 0,
            recbytes: 0,
            xtop: 0,
            xlast: 0,
            xopen: [0; SET_XOPEN],
            nopen: 0,
            xbad: false,
        }
    }
}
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
    sets_cxt: Option<sift_pg_base::pg::McxtRef<'static>>,
    sets: [Option<NonNull<BatchSet<'static>>>; BATCH_SETS],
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
            sets_cxt: None,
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
pub fn sift_cwbuf_last_set() -> SiftWbufSetStatsC {
    BCACHE.with(|c| c.borrow().last_set)
}
pub fn sift_cwbuf_key_reads_reset() {
    BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        c.key_reads = [KeyReads::default(); KEY_READS];
        c.written = [WrittenEntry::default(); WRITTEN_SLOTS];
    });
}
pub(crate) fn wbuf_note_written_impl(index: &HostRel, seg_gen: u64) {
    let loc = index.locator();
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
fn stamp_same(index: &HostRel, hs: usize, page: &PageBytes, st: &PageStamp<'_>) -> Result<bool, SiftError> {
    if page_lsn(page) == st.lsn && rel_needs_wal(index) {
        return Ok(true);
    }
    Ok(wbuf_page_dead_list_impl(hs, page, 0, st.used, None)? as usize == st.dpos.len())
}
fn stamp_on_page(
    index: &HostRel,
    sl: &mut StampList<'_>,
    blk: u32,
    page: &PageBytes,
    used: usize,
) -> Result<(), SiftError> {
    let lsn = page_lsn(page);
    let st = if let Some(last) = sl.pages.last_mut().filter(|last| last.blk == blk) {
        sl.stale |= !stamp_same(index, sl.hs, page, last)?;
        last
    } else {
        let i = sl.pages.len();
        sl.pages.push(PageStamp { blk, lsn, used: 0, dpos: PgVec::new_in(sl.cx) })?;
        &mut sl.pages[i]
    };
    let n = wbuf_page_dead_list_impl(sl.hs, page, st.used, used, None)? as usize;
    if n > 0 {
        let start = st.dpos.len();
        st.dpos.resize(start + n, 0)?;
        wbuf_page_dead_list_impl(sl.hs, page, st.used, used, Some((&mut st.dpos[start..], &mut vec![0; n])))?;
    }
    st.lsn = lsn;
    st.used = used;
    Ok(())
}
fn fresh_read<'a>(
    arena: McxtRef<'a>,
    r: &mut SiftCWbufReaderC,
    lane: &mut [WbufLaneC; SIFT_LANES],
    mut stamp: Option<&mut [StampList<'_>; SIFT_LANES]>,
) -> Result<Fresh<'a>, SiftError> {
    crate::core::misc_state::wbuf_xst_forget();
    unsafe {
        let mut f = Fresh { bytes: 0, held: Vec::with_capacity(256) };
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
                let seq = f.held.len() as u32;
                f.held.push(Held {
                    key: key_from_tid(rec.tid),
                    tid: rec.tid,
                    seq,
                    xmin: rec.xmin,
                    xst,
                    payload: arena.alloc_slice(rec.payload)?,
                });
                f.bytes += rec.payload.len();
                Ok(())
            })?;
        }
        sift_host::sort::sort_by(&mut f.held[..], &mut |a, b| a.key.cmp(&b.key).then_with(|| a.seq.cmp(&b.seq)));
        Ok(f)
    }
}
fn set_find(s: &BatchSet<'_>, sb: u32) -> (usize, bool) {
    unsafe {
        let batches = &s.batches;
        let pos = batches.partition_point(|b| b.as_ref().sb < sb);
        (pos, batches.get(pos).is_some_and(|b| b.as_ref().sb == sb))
    }
}
fn set_note(s: &mut BatchSet<'_>, h: &Held<'_>) {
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
fn set_stamp(s: &mut BatchSet<'_>) -> u32 {
    crate::core::misc_state::wbuf_xst_forget();
    while s.nopen > 0 && !s.xbad {
        let x = s.xopen[0];
        let st = wbuf_xst_of(x);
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
    let image = b.image.take();
    if image.is_null() {
        return;
    }
    unsafe {
        let img = &*image;
        free_opt(img.buf);
        free_opt(img.zones);
        free_opt(image);
    }
}
fn set_fill(s: &mut BatchSet<'_>, r: &mut SiftCWbufReaderC, f: &Fresh<'_>) -> Result<bool, SiftError> {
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
            if found {
                let b = s.batches[pos].as_ref();
                if b.nrows > 0 && h.key <= crate::guard::opt_slice(b.keys, b.nrows as usize)[(b.nrows - 1) as usize] {
                    return Ok(false);
                }
            } else {
                let batch = cbatch_create_try(s.cx, s.schema.as_ref())?;
                cbatch_reset_try(batch, sb)?;
                s.batches.push(NonNull::from(batch))?;
                s.batches[pos..].rotate_right(1);
            }
            set_note(s, h);
            let b = s.batches[pos].as_mut();
            batch_drop_image(b);
            let rec = RawRec { tid: h.tid, xmin: h.xmin, payload: h.payload };
            wbuf_decode_row_impl(r, &rec, &mut row)?;
            cbatch_add_try(b, &row)?;
        }
    }
    Ok(true)
}
fn fresh_stamp(f: &Fresh<'_>) -> SiftXWaitC {
    let mut w: SiftXWaitC = FromZeros::new_zeroed();
    w.top = INVALID_XID;
    for h in &f.held {
        let bad = (h.xst != XST_COMMITTED && h.xst != XST_OPEN)
            || (h.xst == XST_OPEN && !crate::core::xstamp::sift_xwait_note(&mut w, h.xmin));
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
    let tmp_raw = crate::common::allocset_create(None, c"sift col write buffer inserters")?.into_raw();
    let (_tmp, _old_mcxt, mut r) = unsafe {
        let tmp = PgMemCtx::from_owned(tmp_raw);
        let old = PgMcxtGuard::switch(tmp_raw);
        let r = wbuf_open_impl(index, entry, schema, tmp_raw.as_ref())?;
        (tmp, old, r)
    };
    let mut lane = [WbufLaneC { blk: INVALID_BLOCK_NUMBER, pos: 0 }; SIFT_LANES];
    let arena = gen_context_create_try()?;
    let f = fresh_read(arena.mcxt(), &mut r, &mut lane, None)?;
    Ok(f.held.iter().filter(|h| h.xst == XST_NONE || h.xmin == INVALID_XID || xid_follows_or_equals(h.xmin, x)).count()
        as u64)
}
pub fn sift_rs_cwbuf_inserted_since(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    x: u32,
) -> Result<u64, SiftError> {
    inserted_since_ref(index, entry, schema, x)
}
struct BatchesReadOut {
    batches: Batches,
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
    let (destination, _tmp, _old_mcxt, mut r) = unsafe {
        let destination = McxtRef::from_raw(mcxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr));
        let tmp_raw = crate::common::allocset_create(None, c"sift col write buffer batches")?.into_raw();
        let tmp = PgMemCtx::from_owned(tmp_raw);
        let old = PgMcxtGuard::switch(tmp_raw);
        let r = wbuf_open_impl(index, entry, schema, tmp_raw.as_ref())?;
        (destination, tmp, old, r)
    };
    if keys.is_some() {
        wbuf_reader_keys(&mut r, keys);
    }
    let mut s = BatchSet::new(destination, schema);
    let mut lane = [WbufLaneC { blk: INVALID_BLOCK_NUMBER, pos: 0 }; SIFT_LANES];
    let arena = gen_context_create_try()?;
    let f = fresh_read(arena.mcxt(), &mut r, &mut lane, None)?;
    if !set_fill(&mut s, &mut r, &f)? {
        return Err(corrupt_index(format!("A write buffer record of segment {} repeats an address.", entry.r#gen)));
    }
    let stamp = if want_stamp { fresh_stamp(&f) } else { FromZeros::new_zeroed() };
    let scan_stamp = if want_scan_stamp { set_stamp(&mut s) } else { 0 };
    let kr = KeyRead { page_recs: r.page_recs, read_recs: r.read_recs, decoded: f.held.len() as u64 };
    Ok(BatchesReadOut { batches: s.batches.into_vec(), stamp, scan_stamp, kr })
}
pub(crate) mod cache;
pub use cache::*;
