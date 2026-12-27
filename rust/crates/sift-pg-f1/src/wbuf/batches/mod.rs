//! Live C-ABI cutover for `src/col/f1/wbuf/batches.c`.

use crate::common::host_out;
use crate::wbuf::core_wbuf::corrupt_index;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::abi::ws::{sift_r3_mcxt_delete, sift_r3_mcxt_switch};
use crate::common::err_from_buf;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::{pg_free, pg_realloc};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::core::xstamp::SiftXWaitC;
use crate::execution_kernels::{sift_cache_delete_context, sift_host_mcxt_register_cb};
use crate::table::col::api::SiftColSchema;
use crate::wbuf::read::{
    wbuf_decode_row_impl, wbuf_keys_plan_impl, wbuf_load_heads_impl, wbuf_open_impl,
    wbuf_open_lazy_impl, wbuf_page_dead_list_impl, wbuf_read_lane_impl, wbuf_reader_keys,
};
use crate::wbuf::{
    INVALID_XID, RawRecC, SIFT_COL_FORMAT_WBUFKEY, SIFT_LANES, SiftCWbufKeysC, SiftCWbufReaderC,
    SiftCWbufTokenC, SiftSegEntryC, SiftWbufSetStatsC, WbufLaneC, XST_ABORTED, XST_COMMITTED,
    XST_NONE, XST_OPEN, allocset_cache_try, block_sb, cache_commit_try, cache_create_context_try,
    cache_register_sets, cbatch_add_try, cbatch_create_try, cbatch_mark_dead_try, cbatch_reset_try,
    gen_context_create_try, key_block, key_from_tid, mcxt_mem_allocated, page_lsn,
    read_wbuf_page_try, rel_locator, rel_needs_wal, wbuf_xst_of, xid_advance, xid_follows,
    xid_follows_or_eq,
};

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
    index: *mut HostRel,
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
pub unsafe extern "C" fn sift_cwbuf_last_set(out: *mut SiftWbufSetStatsC) {
    let val = BCACHE.with(|c| c.borrow().last_set);
    // SAFETY: `out` is valid.
    unsafe { *out = val };
}

/// Direct infallible C-ABI export of `sift_cwbuf_key_reads_reset` (testing builds).
pub extern "C" fn sift_cwbuf_key_reads_reset() {
    BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        c.key_reads = [KeyReads::default(); KEY_READS];
        c.written = [WrittenEntry::default(); WRITTEN_SLOTS];
    });
}

pub(crate) unsafe fn wbuf_note_written_impl(index: *mut HostRel, seg_gen: u64) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut loc = CRelFileLocator::default();
        rel_locator(index.cast(), &mut loc);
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
            let slot = { written_ring_slot() as usize };
            #[cfg(not(feature = "host-pg"))]
            let slot = {
                let s = c.written_ring % WRITTEN_SLOTS;
                c.written_ring = c.written_ring.wrapping_add(1);
                s
            };
            c.written[slot] = w;
        });
    }
}

unsafe fn stamp_same(
    index: *mut HostRel,
    hs: usize,
    page: *mut u8,
    st: &PageStampC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if page_lsn(page) == st.lsn && rel_needs_wal(index.cast()) {
            return Ok(true);
        }
        let dead = wbuf_page_dead_list_impl(
            index,
            hs,
            page,
            0,
            st.used,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )?;
        Ok(dead == st.dead)
    }
}

unsafe fn stamp_dead(
    sl: &StampListC,
    st: &mut PageStampC,
    page: *mut u8,
    from: usize,
    upto: usize,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = wbuf_page_dead_list_impl(
            sl.index,
            sl.hs,
            page,
            from,
            upto,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )?;
        if n == 0 {
            return Ok(());
        }
        let total = (st.dead + n) as usize;
        let bytes = total * size_of::<u32>();
        st.dpos = if st.dpos.is_null() {
            pg_alloc(sl.cx, bytes, 8, false)?.cast()
        } else {
            pg_realloc(st.dpos.cast(), bytes)?.cast()
        };
        let mut keys = vec![0u64; n as usize];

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

        st.dead += n;
        Ok(())
    }
}

unsafe extern "C" fn stamp_page_cb(arg: *mut c_void, blk: u32, page: *mut u8, used: usize) {
    // SAFETY: `arg` is a valid `StampListC*`.
    unsafe {
        let sl = &mut *(arg as *mut StampListC);
        let lsn = page_lsn(page);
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

fn fresh_read(
    r: &mut SiftCWbufReaderC,
    lane: &mut [WbufLaneC; SIFT_LANES],
    stamp: Option<&mut [StampListC; SIFT_LANES]>,
) -> Result<Fresh, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        crate::core::misc_state::wbuf_xst_forget();
        let arena = gen_context_create_try(c"sift col write buffer records".as_ptr())?;
        let mut f = Fresh {
            arena,
            bytes: 0,
            held: Vec::with_capacity(256),
        };
        let located = lane.iter().all(|l| l.blk != INVALID_BLOCK_NUMBER);
        if !located {
            wbuf_load_heads_impl(r)?;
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
                let sl = stamp_ptr.add(l);

                (*sl).index = r.cur.index;
                (*sl).hs = r.hs;
                (*sl).stale = false;

                r.pagefn = Some(stamp_page_cb);
                r.pagearg = sl.cast();
            } else {
                r.pagefn = None;
                r.pagearg = ptr::null_mut();
            }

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
        r.pagefn = None;
        r.pagearg = ptr::null_mut();
        f.held
            .sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.seq.cmp(&b.seq)));
        Ok(f)
    }
}

fn set_find(s: &BatchSetC, sb: u32) -> (usize, bool) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = s.n as usize;
        if n > 0 {
            let last_sb = (**s.b.add(n - 1)).sb;
            if last_sb <= sb {
                let lo = n - usize::from(last_sb == sb);
                return (lo, last_sb == sb);
            }
        }
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            if (**s.b.add(m)).sb < sb {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        let found = lo < n && (**s.b.add(lo)).sb == sb;
        (lo, found)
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

fn batch_drop_image(b: &mut SiftColBatchC) {
    if b.image.is_null() {
        return;
    }
    // SAFETY: frees image buffers owned by `b`.
    unsafe {
        let img = &*b.image;
        pg_free(img.buf);
        pg_free(img.zones);
        pg_free(b.image);
    }
    b.image = ptr::null_mut();
}

fn set_fill(s: &mut BatchSetC, r: &mut SiftCWbufReaderC, f: &Fresh) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        s.recbytes += f.bytes;
        let mut row: SiftColRowC = core::mem::zeroed();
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
                if bref.nrows > 0 {
                    let last_key = *bref.keys.add((bref.nrows - 1) as usize);
                    if h.key <= last_key {
                        return Ok(false);
                    }
                }
                bp
            } else {
                let bp: *mut SiftColBatchC = host_out(ptr::null_mut(), |output, err| {
                    cbatch_create_try(s.cx, s.schema, output, err)
                })?;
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
            let rec = RawRecC {
                tid: h.tid,
                deleted: false,
                xmin: h.xmin,
                payload: h.payload,
                len: h.len as usize,
            };
            wbuf_decode_row_impl(r, &rec, &mut row)?;
            host_result!(cbatch_add_try(b, &row))?;
        }
        Ok(true)
    }
}

fn fresh_stamp(f: &Fresh, w: &mut SiftXWaitC) {
    // SAFETY: zero-init `SiftXWaitC`.
    *w = unsafe { core::mem::zeroed() };
    w.top = INVALID_XID;
    for h in &f.held {
        // SAFETY: `w` is valid.
        let bad = (h.xst != XST_COMMITTED && h.xst != XST_OPEN)
            || (h.xst == XST_OPEN
                && !unsafe { crate::core::xstamp::sift_xwait_note(w as *mut SiftXWaitC, h.xmin) });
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
pub unsafe fn sift_rs_cwbuf_inserted_since(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    x: u32,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let tmp =
            crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer inserters")?;
        let old = sift_r3_mcxt_switch(tmp);
        let res = (|| -> Result<u64, SiftError> {
            let r = wbuf_open_impl(index, &*entry, schema, tmp)?;
            let mut lane = [WbufLaneC {
                blk: INVALID_BLOCK_NUMBER,
                pos: 0,
            }; SIFT_LANES];
            let f = fresh_read(&mut *r, &mut lane, None)?;
            let mut since: u64 = 0;
            for h in &f.held {
                if h.xst == XST_NONE || h.xmin == INVALID_XID || xid_follows_or_eq(h.xmin, x) {
                    since += 1;
                }
            }
            Ok(since)
        })();

        sift_r3_mcxt_switch(old);
        sift_r3_mcxt_delete(tmp);

        let since = res?;
        *out = since;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn batches_read(
    index: *mut HostRel,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    keys: *const SiftCWbufKeysC,
    mcxt: *mut HostMemCtx,
    n_out: &mut c_int,
    stamp: *mut SiftXWaitC,
    scan_stamp: *mut u32,
    kr: &mut KeyRead,
) -> Result<*mut *mut SiftColBatchC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let tmp =
            crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer batches")?;
        let old = sift_r3_mcxt_switch(tmp);
        let res = (|| -> Result<(*mut *mut SiftColBatchC, c_int), SiftError> {
            let r = wbuf_open_impl(index, entry, schema, tmp)?;
            if !keys.is_null() {
                wbuf_reader_keys(r, keys);
            }
            let mut s: BatchSetC = core::mem::zeroed();
            s.cx = mcxt;
            s.schema = schema;
            let mut lane = [WbufLaneC {
                blk: INVALID_BLOCK_NUMBER,
                pos: 0,
            }; SIFT_LANES];
            let f = fresh_read(&mut *r, &mut lane, None)?;
            if !set_fill(&mut s, &mut *r, &f)? {
                return Err(corrupt_index(format!(
                    "A write buffer record of segment {} repeats an address.",
                    entry.r#gen
                )));
            }
            if !stamp.is_null() {
                fresh_stamp(&f, &mut *stamp);
            }
            if !scan_stamp.is_null() {
                *scan_stamp = set_stamp(&mut s);
            }

            *kr = KeyRead {
                page_recs: (*r).page_recs,
                read_recs: (*r).read_recs,
                decoded: f.held.len() as u64,
            };

            Ok((s.b, s.n))
        })();

        sift_r3_mcxt_switch(old);
        sift_r3_mcxt_delete(tmp);

        let (b, n) = res?;
        *n_out = n;
        Ok(b)
    }
}

pub(crate) mod cache;
pub use cache::*;
