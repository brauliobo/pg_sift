//! Live C-ABI cutover for `src/col/f1/wbuf/batches.c`.

use crate::f1::wbuf::core_wbuf::corrupt_index;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::BLCKSZ;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f1::abi::ws::{sift_r3_mcxt_delete, sift_r3_mcxt_switch};
use crate::f1::common::err_from_buf;
use crate::f1::common::pg_alloc_aligned as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::common::pg_realloc;
use crate::f1::core::SiftColBatchC;
use crate::f1::core::batch::SiftColRowC;
use crate::f1::core::xstamp::SiftXWaitC;
use crate::f1::wbuf::read::{
    wbuf_decode_row_impl, wbuf_keys_plan_impl, wbuf_load_heads_impl, wbuf_open_impl,
    wbuf_open_lazy_impl, wbuf_page_dead_list_impl, wbuf_read_lane_impl, wbuf_reader_keys,
};
use crate::f1::wbuf::{
    INVALID_XID, RawRecC, SIFT_COL_FORMAT_WBUFKEY, SIFT_LANES, SiftCWbufKeysC, SiftCWbufReaderC,
    SiftCWbufTokenC, SiftSegEntryC, SiftWbufSetStatsC, WbufLaneC, XST_ABORTED, XST_COMMITTED,
    XST_NONE, XST_OPEN, block_sb, key_block, key_from_tid, r3_b_allocset_cache_try,
    r3_b_cache_commit_try, r3_b_cache_create_context_try, r3_b_cache_register_sets,
    r3_b_cache_tick, r3_b_cbatch_add_try, r3_b_cbatch_create_try, r3_b_cbatch_mark_dead_try,
    r3_b_cbatch_reset_try, r3_b_cwbuf_decoded_note, r3_b_gen_context_create_try,
    r3_b_mcxt_mem_allocated, r3_b_mcxt_set_parent, r3_b_page_lsn, r3_b_read_wbuf_page_try,
    r3_b_rel_locator, r3_b_rel_needs_wal, r3_b_wbuf_xst_forget, r3_b_xwait_note, wbuf_xst_of,
    xid_advance, xid_follows, xid_follows_or_eq,
};
use crate::ffi_guard;
use crate::r3_aex_ffi::{sift_cache_delete_context, sift_host_mcxt_register_cb};

const SET_XOPEN: usize = 16;
const BATCH_SETS: usize = 4;
const KEY_READS: usize = 4;
const WRITTEN_SLOTS: usize = 4;

#[cfg(feature = "host-pg")]
use crate::f1::leaf::b3_wbuf::r3_b_written_ring_slot;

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
    arena: *mut HostMemCtx,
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
    index: *mut c_void,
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
struct KeyRead {
    page_recs: u64,
    read_recs: u64,
    decoded: u64,
}

struct BatchesCache {
    sets_cxt: *mut HostMemCtx,
    sets: [*mut BatchSetC; BATCH_SETS],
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
            sets: [ptr::null_mut(); BATCH_SETS],
            serial: 0,
            last_set: SiftWbufSetStatsC::default(),
            key_reads: [KeyReads::default(); KEY_READS],
            key_reads_clock: 0,
            written: [WrittenEntry::default(); WRITTEN_SLOTS],
            written_ring: 0,
        }
    }
}

thread_local! {
    static BCACHE: RefCell<BatchesCache> = RefCell::new(BatchesCache::default());
}

/// Direct infallible C-ABI export of `sift_cwbuf_last_set` (testing builds).
///
/// # Safety
/// `out` must be a valid writable `SiftWbufSetStats*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_last_set(out: *mut SiftWbufSetStatsC) {
    let val = BCACHE.with(|c| c.borrow().last_set);
    // SAFETY: `out` is valid.
    unsafe { *out = val };
}

/// Direct infallible C-ABI export of `sift_cwbuf_key_reads_reset` (testing builds).
#[unsafe(no_mangle)]
pub extern "C" fn sift_cwbuf_key_reads_reset() {
    BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        c.key_reads = [KeyReads::default(); KEY_READS];
        c.written = [WrittenEntry::default(); WRITTEN_SLOTS];
    });
}

pub(crate) unsafe fn wbuf_note_written_impl(index: *mut c_void, seg_gen: u64) {
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `index->rd_locator`.
    unsafe { r3_b_rel_locator(index, &mut loc) };
    let w = WrittenEntry {
        db: loc.db_oid,
        rel: loc.rel_number,
        seg_gen,
    };
    BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        if c.written.contains(&w) {
            return;
        }
        #[cfg(feature = "host-pg")]
        let slot = {
            // SAFETY: returns a slot in `0..WRITTEN_SLOTS` via `SIFT_RING_SLOT(written_ring, 4)`.
            unsafe { r3_b_written_ring_slot() as usize }
        };
        #[cfg(not(feature = "host-pg"))]
        let slot = {
            let s = c.written_ring % WRITTEN_SLOTS;
            c.written_ring = c.written_ring.wrapping_add(1);
            s
        };
        c.written[slot] = w;
    });
}

unsafe fn stamp_same(
    index: *mut c_void,
    hs: usize,
    page: *mut u8,
    st: &PageStampC,
) -> Result<bool, SiftError> {
    // SAFETY: reads page LSN and WAL flag.
    if unsafe { r3_b_page_lsn(page) == st.lsn && r3_b_rel_needs_wal(index) } {
        return Ok(true);
    }
    // SAFETY: counts dead records on page.
    let dead = unsafe {
        wbuf_page_dead_list_impl(
            index,
            hs,
            page,
            0,
            st.used,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )?
    };
    Ok(dead == st.dead)
}

unsafe fn stamp_dead(
    sl: &StampListC,
    st: &mut PageStampC,
    page: *mut u8,
    from: usize,
    upto: usize,
) -> Result<(), SiftError> {
    // SAFETY: counts dead records in `[from, upto)`.
    let n = unsafe {
        wbuf_page_dead_list_impl(
            sl.index,
            sl.hs,
            page,
            from,
            upto,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )?
    };
    if n == 0 {
        return Ok(());
    }
    let total = (st.dead + n) as usize;
    let bytes = total * size_of::<u32>();
    // SAFETY: grows `st.dpos` in `sl.cx`.
    st.dpos = if st.dpos.is_null() {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`.
        unsafe { pg_alloc(sl.cx, bytes, 8, false)? }.cast()
    } else {
        // SAFETY: `st.dpos` is a valid PG allocation.
        unsafe { pg_realloc(st.dpos.cast(), bytes)? }.cast()
    };
    let mut keys = vec![0u64; n as usize];
    // SAFETY: collects dead positions into `st.dpos + st.dead`.
    unsafe {
        let _ = wbuf_page_dead_list_impl(
            sl.index,
            sl.hs,
            page,
            from,
            upto,
            st.dpos.add(st.dead as usize),
            keys.as_mut_ptr(),
            n,
        )?;
    }
    st.dead += n;
    Ok(())
}

unsafe extern "C" fn stamp_page_cb(arg: *mut c_void, blk: u32, page: *mut u8, used: usize) {
    // SAFETY: `arg` is a valid `StampListC*`.
    unsafe {
        let sl = &mut *(arg as *mut StampListC);
        let lsn = r3_b_page_lsn(page);
        if sl.n > 0 {
            let last = &mut *sl.p.add((sl.n - 1) as usize);
            if last.blk == blk {
                if !stamp_same(sl.index, sl.hs, page, last).unwrap_or(false) {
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
            let grown = if sl.p.is_null() {
                pg_alloc(sl.cx, bytes, 8, true)
            } else {
                pg_realloc(sl.p.cast(), bytes)
            };
            let Ok(ptr_new) = grown else {
                sl.stale = true;
                return;
            };
            sl.p = ptr_new.cast();
            sl.cap = new_cap;
        }
        let slot = &mut *sl.p.add(sl.n as usize);
        *slot = PageStampC {
            blk,
            lsn,
            used,
            dead: 0,
            dpos: ptr::null_mut(),
        };
        sl.n += 1;
        if stamp_dead(sl, slot, page, 0, used).is_err() {
            sl.stale = true;
        }
    }
}

unsafe fn fresh_read(
    r: &mut SiftCWbufReaderC,
    lane: &mut [WbufLaneC; SIFT_LANES],
    stamp: Option<&mut [StampListC; SIFT_LANES]>,
) -> Result<Fresh, SiftError> {
    // SAFETY: clears per-read xid cache.
    unsafe { r3_b_wbuf_xst_forget() };
    let mut arena: *mut HostMemCtx = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates GenerationContext in CurrentMemoryContext.
        unsafe {
            r3_b_gen_context_create_try(c"sift col write buffer records".as_ptr(), &mut arena, eb)
        }
    })?;
    let mut f = Fresh {
        arena,
        bytes: 0,
        held: Vec::with_capacity(256),
    };
    let located = lane.iter().all(|l| l.blk != INVALID_BLOCK_NUMBER);
    if !located {
        // SAFETY: loads lane heads.
        unsafe { wbuf_load_heads_impl(r)? };
    }
    let stamp_ptr = match stamp {
        Some(s) => s.as_mut_ptr(),
        None => ptr::null_mut(),
    };
    for (l, lane_st) in lane.iter_mut().enumerate() {
        let head = r.it.head[l];
        if lane_st.blk == INVALID_BLOCK_NUMBER && head == INVALID_BLOCK_NUMBER {
            continue;
        }
        if !stamp_ptr.is_null() {
            // SAFETY: `l < SIFT_LANES`.
            let sl = unsafe { stamp_ptr.add(l) };
            // SAFETY: initializes stamp list metadata for lane `l`.
            unsafe {
                (*sl).index = r.cur.index;
                (*sl).hs = r.hs;
                (*sl).stale = false;
            }
            r.pagefn = Some(stamp_page_cb);
            r.pagearg = sl.cast();
        } else {
            r.pagefn = None;
            r.pagearg = ptr::null_mut();
        }
        // SAFETY: reads live records from lane `l`.
        unsafe {
            wbuf_read_lane_impl(r, head, lane_st, |_rr, rec| {
                let xst = wbuf_xst_of(rec.xmin);
                if xst == XST_ABORTED {
                    return Ok(());
                }
                let copy = pg_alloc(f.arena, rec.len.max(1), 1, false)? as *mut u8;
                if rec.len > 0 {
                    ptr::copy_nonoverlapping(rec.payload, copy, rec.len);
                }
                let seq = f.held.len() as u32;
                f.held.push(Held {
                    key: key_from_tid(rec.tid),
                    tid: rec.tid,
                    seq,
                    len: rec.len as u32,
                    xmin: rec.xmin,
                    xst,
                    payload: copy,
                });
                f.bytes += rec.len;
                Ok(())
            })?;
        }
    }
    r.pagefn = None;
    r.pagearg = ptr::null_mut();
    f.held
        .sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.seq.cmp(&b.seq)));
    Ok(f)
}

unsafe fn set_find(s: &BatchSetC, sb: u32) -> (usize, bool) {
    let n = s.n as usize;
    if n > 0 {
        // SAFETY: `s.b[n - 1]` is valid.
        let last_sb = unsafe { (**s.b.add(n - 1)).sb };
        if last_sb <= sb {
            let lo = n - usize::from(last_sb == sb);
            return (lo, last_sb == sb);
        }
    }
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        // SAFETY: `m < n`.
        if unsafe { (**s.b.add(m)).sb } < sb {
            lo = m + 1;
        } else {
            hi = m;
        }
    }
    // SAFETY: if `lo < n`, `s.b[lo]` is valid.
    let found = lo < n && unsafe { (**s.b.add(lo)).sb } == sb;
    (lo, found)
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

unsafe fn set_stamp(s: &mut BatchSetC) -> u32 {
    // SAFETY: clears xid cache before checking open xids.
    unsafe { r3_b_wbuf_xst_forget() };
    let i = 0usize;
    while i < (s.nopen as usize) && !s.xbad {
        let x = s.xopen[i];
        // SAFETY: queries xid status.
        let st = unsafe { wbuf_xst_of(x) };
        if st == XST_COMMITTED {
            if s.xtop == INVALID_XID || xid_follows(x, s.xtop) {
                s.xtop = x;
            }
            s.nopen -= 1;
            s.xopen[i] = s.xopen[s.nopen as usize];
        } else if st == XST_OPEN {
            return INVALID_XID;
        } else {
            s.xbad = true;
        }
    }
    if s.xbad || s.xtop == INVALID_XID {
        return INVALID_XID;
    }
    xid_advance(s.xtop)
}

unsafe fn batch_drop_image(b: &mut SiftColBatchC) {
    if b.image.is_null() {
        return;
    }
    // SAFETY: frees image buffers owned by `b`.
    unsafe {
        let img = &*b.image;
        pg_free(img.buf.cast());
        pg_free(img.zones.cast());
        pg_free(b.image.cast());
    }
    b.image = ptr::null_mut();
}

unsafe fn set_fill(
    s: &mut BatchSetC,
    r: &mut SiftCWbufReaderC,
    f: &Fresh,
) -> Result<bool, SiftError> {
    s.recbytes += f.bytes;
    // SAFETY: zero-init `SiftColRowC`.
    let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
    for i in 0..f.held.len() {
        let h = &f.held[i];
        if i > 0 && h.key == f.held[i - 1].key {
            s.dups = true;
            continue;
        }
        let sb = block_sb(key_block(h.key));
        // SAFETY: searches `s.b[]`.
        let (pos, found) = unsafe { set_find(s, sb) };
        let b: *mut SiftColBatchC = if found {
            // SAFETY: `pos < s.n`.
            let bp = unsafe { *s.b.add(pos) };
            // SAFETY: `bp` is valid.
            let bref = unsafe { &*bp };
            if bref.nrows > 0 {
                // SAFETY: `bref.keys` holds `bref.nrows` entries.
                let last_key = unsafe { *bref.keys.add((bref.nrows - 1) as usize) };
                if h.key <= last_key {
                    return Ok(false);
                }
            }
            bp
        } else {
            let mut bp: *mut SiftColBatchC = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: creates batch in `s.cx`.
                unsafe { r3_b_cbatch_create_try(s.cx, s.schema, &mut bp, eb) }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: resets batch for `sb`.
                unsafe { r3_b_cbatch_reset_try(bp, sb, eb) }
            })?;
            if s.n == s.cap {
                let new_cap = if s.cap > 0 { 2 * s.cap } else { 8 };
                let bytes = (new_cap as usize) * size_of::<*mut SiftColBatchC>();
                // SAFETY: allocates or regrows `s.b` in `s.cx`.
                s.b = if s.b.is_null() {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`.
                    unsafe { pg_alloc(s.cx, bytes, 8, false)? }.cast()
                } else {
                    // SAFETY: `s.b` is a valid PG allocation.
                    unsafe { pg_realloc(s.b.cast(), bytes)? }.cast()
                };
                s.cap = new_cap;
            }
            let tail = (s.n as usize) - pos;
            if tail > 0 {
                // SAFETY: shifts `s.b[pos..s.n]` right by 1.
                unsafe { ptr::copy(s.b.add(pos), s.b.add(pos + 1), tail) };
            }
            // SAFETY: inserts `bp` at `pos`.
            unsafe { *s.b.add(pos) = bp };
            s.n += 1;
            bp
        };
        // SAFETY: `b` is non-null.
        unsafe { batch_drop_image(&mut *b) };
        set_note(s, h);
        let rec = RawRecC {
            tid: h.tid,
            deleted: false,
            xmin: h.xmin,
            payload: h.payload,
            len: h.len as usize,
        };
        // SAFETY: decodes row payload.
        unsafe { wbuf_decode_row_impl(r, &rec, &mut row)? };
        crate::guard::host_try(|eb| {
            // SAFETY: appends row to batch via `SIFT_HOST_TRY`.
            unsafe { r3_b_cbatch_add_try(b, &row, eb) }
        })?;
    }
    Ok(true)
}

unsafe fn fresh_stamp(f: &Fresh, w: &mut SiftXWaitC) {
    // SAFETY: zero-init `SiftXWaitC`.
    *w = unsafe { core::mem::zeroed() };
    w.top = INVALID_XID;
    for h in &f.held {
        // SAFETY: `w` is valid.
        let bad = (h.xst != XST_COMMITTED && h.xst != XST_OPEN)
            || (h.xst == XST_OPEN
                && !unsafe { r3_b_xwait_note((w as *mut SiftXWaitC).cast(), h.xmin) });
        if bad {
            w.top = INVALID_XID;
            return;
        }
        if w.top == INVALID_XID || xid_follows(h.xmin, w.top) {
            w.top = h.xmin;
        }
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_inserted_since`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_inserted_since(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    x: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let tmp = crate::f1::common::allocset_create(
            ptr::null_mut(),
            c"sift col write buffer inserters",
        )?;
        // SAFETY: switches into `tmp` and always restores/deletes.
        let old = unsafe { sift_r3_mcxt_switch(tmp) };
        let res = (|| -> Result<u64, SiftError> {
            // SAFETY: opens reader in `tmp`.
            let r = unsafe { wbuf_open_impl(index, &*entry, schema, tmp)? };
            let mut lane = [WbufLaneC {
                blk: INVALID_BLOCK_NUMBER,
                pos: 0,
            }; SIFT_LANES];
            // SAFETY: reads all live records.
            let f = unsafe { fresh_read(&mut *r, &mut lane, None)? };
            let mut since: u64 = 0;
            for h in &f.held {
                if h.xst == XST_NONE || h.xmin == INVALID_XID || xid_follows_or_eq(h.xmin, x) {
                    since += 1;
                }
            }
            Ok(since)
        })();
        // SAFETY: restores context and deletes `tmp`.
        unsafe {
            sift_r3_mcxt_switch(old);
            sift_r3_mcxt_delete(tmp);
        }
        let since = res?;
        // SAFETY: `out` is valid.
        unsafe { *out = since };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
unsafe fn batches_read(
    index: *mut c_void,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    keys: *const SiftCWbufKeysC,
    mcxt: *mut HostMemCtx,
    n_out: &mut c_int,
    stamp: *mut SiftXWaitC,
    scan_stamp: *mut u32,
    kr: &mut KeyRead,
) -> Result<*mut *mut SiftColBatchC, SiftError> {
    let tmp =
        crate::f1::common::allocset_create(ptr::null_mut(), c"sift col write buffer batches")?;
    // SAFETY: switches into `tmp` and always restores/deletes.
    let old = unsafe { sift_r3_mcxt_switch(tmp) };
    let res = (|| -> Result<(*mut *mut SiftColBatchC, c_int), SiftError> {
        // SAFETY: opens reader in `tmp`.
        let r = unsafe { wbuf_open_impl(index, entry, schema, tmp)? };
        if !keys.is_null() {
            // SAFETY: sets key range filter on `r`.
            unsafe { wbuf_reader_keys(r, keys) };
        }
        // SAFETY: zero-init `BatchSetC`.
        let mut s: BatchSetC = unsafe { core::mem::zeroed() };
        s.cx = mcxt;
        s.schema = schema;
        let mut lane = [WbufLaneC {
            blk: INVALID_BLOCK_NUMBER,
            pos: 0,
        }; SIFT_LANES];
        // SAFETY: reads records.
        let f = unsafe { fresh_read(&mut *r, &mut lane, None)? };
        // SAFETY: fills batches into `mcxt`.
        if !unsafe { set_fill(&mut s, &mut *r, &f)? } {
            return Err(corrupt_index(format!(
                "A write buffer record of segment {} repeats an address.",
                entry.seg_gen
            )));
        }
        if !stamp.is_null() {
            // SAFETY: `stamp` is valid.
            unsafe { fresh_stamp(&f, &mut *stamp) };
        }
        if !scan_stamp.is_null() {
            // SAFETY: `scan_stamp` is valid.
            unsafe { *scan_stamp = set_stamp(&mut s) };
        }
        // SAFETY: `r` is valid.
        unsafe {
            *kr = KeyRead {
                page_recs: (*r).page_recs,
                read_recs: (*r).read_recs,
                decoded: f.held.len() as u64,
            };
        }
        Ok((s.b, s.n))
    })();
    // SAFETY: restores context and deletes `tmp`.
    unsafe {
        sift_r3_mcxt_switch(old);
        sift_r3_mcxt_delete(tmp);
    }
    let (b, n) = res?;
    *n_out = n;
    Ok(b)
}

pub(crate) mod cache;
pub use cache::*;
