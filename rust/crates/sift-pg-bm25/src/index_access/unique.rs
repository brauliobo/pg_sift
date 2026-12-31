use crate::SiftSegEntry;
use crate::analyze_doc::unique_term;
use crate::dispatch::live::index_analyzer_config;
use crate::guard::opt_slice;
use crate::index_access::build::progress::{unique_end_rs, unique_lock_tid_rs, unique_raise_dup_rs, unique_wait_rs};
use crate::index_access::byte_sort::{ByteSort, Reads};
use crate::index_access::document::KeyColumns;
use crate::index_access::host::system::{
    Bm25aDirMeta, Bm25aProbeRowOut, bm25a_mcxt_delete, bm25a_mcxt_mem_allocated, bm25a_mcxt_reset,
    bm25a_mcxt_set_parent, bm25a_mem_sample, bm25a_unique_dir_entries, bm25a_unique_dir_read_try,
    bm25a_unique_fetch_begin_try, bm25a_unique_fetch_end, bm25a_unique_fetch_row_values_try,
    bm25a_unique_probe_row_try, bm25a_unique_prober_open_try, bm25a_unique_seg_close, bm25a_unique_seg_open_try,
    bm25a_work_mem_kb,
};
use crate::index_access::safe_requests::count_visit;
use crate::index_access::{
    check_interrupts, child_context, guarded_call, pack_tid, unpack_tid, with_current, with_mcxt,
};
use crate::planner_maintenance::wread::WbufReader;
use crate::seg_abi::CSiftSegment;
use crate::text_index::TextIndex;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::mig_heavy::unique::{Probe, UniqueHost, probe_locked};
use sift_bm25::varint::term_hash;
use sift_host::SiftError;
use sift_pg_base::pg::{IndexScan, McxtOps, McxtRef, PgError, PgMemCtx};
use sift_pg_base::sys::pg::SK_ISNULL;
use std::collections::HashSet;
/// # Safety
/// `seg` must be a live open segment whose buffers stay valid in `cx`.
unsafe fn scan_seg_candidates(
    seg: *mut CSiftSegment,
    term: &[u8; SIFT_UNIQUE_TERM_BYTES],
    cx: McxtRef<'_>,
    found: &mut Vec<u64>,
) -> Result<(), SiftError> {
    let mut info: crate::SiftTermInfo = sift_pg_base::zero::FromZeros::new_zeroed();
    // SAFETY: `seg` is a live open segment and `term` holds `SIFT_UNIQUE_TERM_BYTES` bytes.
    let hit = guarded_call(|| unsafe {
        crate::seg_live_api::sift_seg_lookup(seg, term.as_ptr().cast(), SIFT_UNIQUE_TERM_BYTES as c_int, &mut info)
    })?;
    if !hit {
        return Ok(());
    }
    // SAFETY: `seg` is open and `cx` outlives the posting cursor.
    let (cur, mut sb) = guarded_call(|| unsafe {
        let sr = &raw mut (*seg).sr;
        let pc = crate::posting_api::sift_post_open(sr, &info, cx.as_ptr());
        (crate::posting_api::sift_post_cursor(pc), (*(*seg).hdr).sb_lo)
    })?;
    loop {
        // SAFETY: `cur` is a live posting cursor in `cx`.
        let g = guarded_call(|| unsafe { (*cur).seek.map_or(ptr::null(), |f| f(cur, sb)) })?;
        let Some(gr) = (unsafe { g.as_ref() }) else {
            break;
        };
        let gid = gr.gid;
        let gw = gr.w as usize;
        let total_pages: usize = gr.pages.iter().map(|w| w.count_ones() as usize).sum();
        // SAFETY: `gr.off` holds `total_pages` packed rows of `gw` bytes each while the page is pinned.
        let off_bytes = unsafe { opt_slice(gr.off, total_pages.saturating_mul(gw)) };
        let mut row_off = 0usize;
        for (w, &word) in gr.pages.iter().enumerate() {
            let mut pages = word;
            while pages != 0 {
                let page = w * 64 + (pages.trailing_zeros() as usize);
                pages &= pages - 1;
                let mut mask = [0u64; sift_abi::format::SIFT_OFFMASK_WORDS];
                let row = off_bytes.get(row_off..row_off + gw).unwrap_or_default();
                row_off += gw;
                for (j, word_out) in mask.iter_mut().enumerate() {
                    if let Some(chunk) = row.get(j * 8..) {
                        *word_out = sift_abi::bytes::word_at_le(chunk);
                    }
                }
                // SAFETY: `seg` is open and `mask` has `SIFT_OFFMASK_WORDS` words.
                guarded_call(|| unsafe {
                    crate::seg_live_api::sift_seg_live_mask(seg, gid, page as c_int, mask.as_mut_ptr());
                })?;
                let base = (u64::from(gid) * (1u64 << sift_bm25::SIFT_SB_SHIFT) + page as u64) << 16;
                for (j, &mw) in mask.iter().enumerate() {
                    let mut m = mw;
                    while m != 0 {
                        let off = (j * 64 + (m.trailing_zeros() as usize) + 1) as u64;
                        found.push(base | off);
                        m &= m - 1;
                    }
                }
            }
        }
        // SAFETY: `seg` is open; release its pinned buffer before checking interrupts.
        unsafe { crate::bm25::sift_sr_unlock((&raw mut (*seg).sr).cast()) };
        check_interrupts()?;
        sb = gid + 1;
    }
    Ok(())
}
fn scan_wbuf_candidates(
    index: &TextIndex,
    entry: &SiftSegEntry,
    term: &[u8; SIFT_UNIQUE_TERM_BYTES],
    hash: u32,
    found: &mut Vec<u64>,
) -> Result<(), SiftError> {
    let mut docs = WbufReader::open(index, entry, false)?;
    while let Some(doc) = docs.next_in(&mut |bloom| bloom.has(hash))? {
        check_interrupts()?;
        if !doc.deleted && doc.has_term(hash, term) {
            found.push(doc.key);
        }
    }
    Ok(())
}
use crate::consts::{INDEX_MAX_KEYS, SIFT_UNIQUE_TERM_BYTES};
use sift_pg_base::abi::engine::{UNIQUE_CHECK_EXISTING, UNIQUE_CHECK_YES};
const VISIT_UNIQUE_SEEN_GENS: c_int = 1;
const VISIT_UNIQUE_CANDIDATES: c_int = 2;
#[inline]
fn key_lock_tid(key: u64) -> (u32, u16) {
    ((key >> 16) as u32, ((key % u64::from(u16::MAX)) + 1) as u16)
}
struct CachedSeg {
    seg: *mut CSiftSegment,
    mcxt: NonNull<sift_abi::HostMemCtx>,
}
pub(crate) struct Prober {
    index: *mut sift_abi::HostRel,
    heap: *mut sift_abi::HostRel,
    info: *mut sift_abi::PgIndexInfo,
    estate: *mut sift_abi::PgExecutorState,
    slot: *mut sift_abi::HostSlot,
    fetch: *mut c_void,
    predicate: *mut c_void,
    segcx: Option<NonNull<sift_abi::HostMemCtx>>,
    dir_version: u32,
    held: usize,
    segs: Vec<Option<CachedSeg>>,
    segs_valid: bool,
}
impl Prober {
    fn index(&self) -> &sift_abi::HostRel {
        // SAFETY: `Prober::open` requires `self.index` to stay open for `self`.
        unsafe { &*self.index }
    }
    fn heap(&self) -> &sift_abi::HostRel {
        // SAFETY: `Prober::open` requires `self.heap` to stay open for `self`.
        unsafe { &*self.heap }
    }
    /// # Safety
    /// `heap` and `index` must remain open for `self`, and `segcx` must be null or a dedicated child context.
    unsafe fn open(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        segcx: *mut sift_abi::HostMemCtx,
    ) -> Result<Self, SiftError> {
        // SAFETY: caller holds `heap` and `index` open for `self`.
        let (heap_ref, index_ref) = unsafe { (&*heap, &*index) };
        let (info, estate, slot, fetch, predicate) =
            bm25a_unique_prober_open_try(heap_ref, index_ref, !segcx.is_null())?;
        Ok(Self {
            index,
            heap,
            info,
            estate,
            slot,
            fetch,
            predicate,
            segcx: NonNull::new(segcx),
            dir_version: 0,
            held: 0,
            segs: Vec::new(),
            segs_valid: false,
        })
    }
    /// # Safety
    /// `values` and `isnull` must hold entries for every key column of `self.index`.
    unsafe fn probe_row(
        &mut self,
        blk: u32,
        off: u16,
        values: *const u64,
        isnull: *const bool,
    ) -> Result<Bm25aProbeRowOut, SiftError> {
        // SAFETY: `self` owns live executor handles and caller provides valid key arrays.
        unsafe {
            bm25a_unique_probe_row_try(
                self.index,
                self.info,
                self.estate,
                self.slot,
                self.fetch,
                self.predicate,
                blk,
                off,
                values,
                isnull,
            )
        }
    }
}
impl Drop for Prober {
    fn drop(&mut self) {
        if !self.estate.is_null() {
            // SAFETY: `self` owns these executor handles until closed once here.
            unsafe { unique_end_rs(self.fetch, self.slot, self.estate) };
            (self.fetch, self.slot, self.estate) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        }
    }
}
struct DirSnapshotInfo {
    version: u32,
    imm_gens: HashSet<u64>,
}
fn scan_candidates(
    p: &mut Prober,
    key: u64,
    layout: u32,
    all: bool,
    seen: Option<&DirSnapshotInfo>,
    cx: McxtRef<'_>,
) -> Result<(Vec<u64>, DirSnapshotInfo), SiftError> {
    count_visit(VISIT_UNIQUE_CANDIDATES);
    let term = unique_term(key);
    let hash = term_hash(&term);
    let mut meta = Bm25aDirMeta::default();
    let dir = bm25a_unique_dir_read_try(p.index(), layout, &mut meta)?;
    let mut segcx = child_context(cx, c"sift unique key probe")?;
    // SAFETY: `dir` was returned by `bm25a_unique_dir_read_try` in `cx`.
    let entries = unsafe { bm25a_unique_dir_entries(dir) };
    let nsegs = (meta.nsegs.max(0) as usize).min(entries.len());
    let budget = (bm25a_work_mem_kb().max(0) as usize) * 1024;
    if seen.is_some_and(|s| s.version != meta.version) {
        count_visit(VISIT_UNIQUE_SEEN_GENS);
    }
    if let Some(scx) = p.segcx
        && (!p.segs_valid || p.dir_version != meta.version)
    {
        // SAFETY: `p.segcx` is a live dedicated child context owned by the prober's statement context.
        unsafe {
            bm25a_mcxt_reset(scx.as_ptr());
            p.held = bm25a_mcxt_mem_allocated(scx.as_ptr(), false);
        }
        p.segs.clear();
        p.segs_valid = nsegs.max(1) * core::mem::size_of::<*mut c_void>() <= budget;
        if p.segs_valid {
            p.segs.resize_with(nsegs, || None);
        }
        p.dir_version = meta.version;
    }
    let (mut found, mut cur_gens) = (Vec::new(), HashSet::new());
    // SAFETY: `p.index` is an open text index for the lifetime of `p`.
    let text_index = unsafe { TextIndex::from_raw(p.index) };
    for (i, e) in entries[..nsegs].iter().enumerate() {
        if e.kind == SIFT_SEG_IMMUTABLE {
            cur_gens.insert(e.seg_gen);
            if seen.is_some_and(|s| s.version == meta.version || s.imm_gens.contains(&e.seg_gen)) {
                continue;
            }
            let (seg, dedicated) = if p.segs_valid
                && let Some(cs) = p.segs.get_mut(i).and_then(Option::take)
            {
                // SAFETY: cached segment's context stays live under `p.segcx`.
                p.held = p.held.saturating_sub(unsafe { bm25a_mcxt_mem_allocated(cs.mcxt.as_ptr(), false) });
                (cs.seg, Some(cs.mcxt))
            } else {
                let once = !(p.segs_valid && p.held < budget);
                let (s, mc) = bm25a_unique_seg_open_try(p.index(), e, once, segcx.mcxt())?;
                (s.cast(), (!once).then(|| NonNull::new(mc)).flatten())
            };
            // SAFETY: `seg` is a live open segment and `segcx` stays alive for the scan.
            let scan_res = unsafe {
                let res = scan_seg_candidates(seg, &term, segcx.mcxt(), &mut found);
                bm25a_unique_seg_close(seg.cast());
                res
            };
            if let Some(mc) = dedicated {
                // SAFETY: `mc` is a dedicated segment reader context opened above.
                unsafe {
                    let bytes = bm25a_mcxt_mem_allocated(mc.as_ptr(), false);
                    if scan_res.is_ok()
                        && p.held + bytes <= budget
                        && i < p.segs.len()
                        && let Some(parent) = p.segcx
                    {
                        bm25a_mcxt_set_parent(mc.as_ptr(), parent.as_ptr());
                        p.segs[i] = Some(CachedSeg { seg, mcxt: mc });
                        p.held += bytes;
                    } else {
                        bm25a_mcxt_delete(mc.as_ptr());
                    }
                }
            }
            scan_res?;
        } else if all || seen.is_some() {
            scan_wbuf_candidates(text_index, e, &term, hash, &mut found)?;
        }
        segcx.reset()?;
    }
    Ok((found, DirSnapshotInfo { version: meta.version, imm_gens: cur_gens }))
}
struct LockedProbeHost<'a, 'cx> {
    p: &'a mut Prober,
    values: *const u64,
    isnull: *const bool,
    self_key: u64,
    lock_blk: u32,
    lock_off: u16,
    key: u64,
    attempt_cx: PgMemCtx<'cx>,
    layout: u32,
    imm_seen: Option<DirSnapshotInfo>,
    found: Vec<u64>,
    xwait: u32,
    at_blk: u32,
    at_off: u16,
    token: u32,
}
impl UniqueHost for LockedProbeHost<'_, '_> {
    fn begin_attempt(&mut self) -> Result<(), SiftError> {
        self.attempt_cx.reset()?;
        check_interrupts()?;
        self.xwait = 0;
        self.token = 0;
        self.imm_seen = None;
        self.found.clear();
        Ok(())
    }
    fn candidates(&mut self, under_lock: bool) -> Result<usize, SiftError> {
        let seen = if under_lock { self.imm_seen.as_ref() } else { None };
        let cx = self.attempt_cx.mcxt();
        let (cands, snap) = cx.switch(|| scan_candidates(self.p, self.key, self.layout, false, seen, cx))?;
        if !under_lock {
            self.imm_seen = Some(snap);
        }
        self.found = cands;
        Ok(self.found.len())
    }
    fn probe(&mut self, candidate: usize) -> Result<Probe, SiftError> {
        let cand_key = self.found[candidate];
        if cand_key == self.self_key {
            return Ok(Probe::Free);
        }
        let (blk, off) = unpack_tid(cand_key);
        let before = self.xwait;
        // SAFETY: `self.values` and `self.isnull` hold entries for every key column of `self.p.index`.
        let out = self.attempt_cx.mcxt().switch(|| unsafe { self.p.probe_row(blk, off, self.values, self.isnull) })?;
        if out.status == 2 {
            self.xwait = out.xwait;
            self.token = out.token;
            if self.xwait != before {
                self.at_blk = blk;
                self.at_off = off;
            }
            return Ok(Probe::Wait);
        }
        if out.status == 1 {
            return Ok(Probe::Duplicate);
        }
        Ok(Probe::Free)
    }
    fn lock(&mut self) -> Result<(), SiftError> {
        unique_lock_tid_rs(self.p.index(), self.lock_blk, self.lock_off, false)
    }
    fn unlock(&mut self) -> Result<(), SiftError> {
        unique_lock_tid_rs(self.p.index(), self.lock_blk, self.lock_off, true)
    }
    fn wait(&mut self) -> Result<(), SiftError> {
        unique_wait_rs(self.p.heap(), self.xwait, self.token, self.at_blk, self.at_off)
    }
}
/// # Safety
/// `values` and `isnull` must hold entries for every key column of `p.index`.
#[allow(clippy::too_many_arguments)]
unsafe fn unique_check_impl(
    p: &mut Prober,
    values: *const u64,
    isnull: *const bool,
    self_blk: u32,
    self_off: u16,
    check: c_int,
    key: u64,
    layout: u32,
) -> Result<bool, SiftError> {
    let (lock_blk, lock_off) = key_lock_tid(key);
    p.fetch = bm25a_unique_fetch_begin_try(p.heap())?;
    let probe_res = with_current(|parent| {
        let attempt_cx = child_context(parent, c"sift unique attempt")?;
        let mut host = LockedProbeHost {
            p,
            values,
            isnull,
            self_key: pack_tid(self_blk, self_off),
            lock_blk,
            lock_off,
            key,
            attempt_cx,
            layout,
            imm_seen: None,
            found: Vec::new(),
            xwait: 0,
            at_blk: 0,
            at_off: 0,
            token: 0,
        };
        probe_locked(&mut host)
    });
    // SAFETY: `p.fetch` was opened above.
    unsafe { bm25a_unique_fetch_end(p.slot, p.fetch) };
    p.fetch = ptr::null_mut();
    let duplicated = probe_res?;
    if check == UNIQUE_CHECK_EXISTING {
        unique_lock_tid_rs(p.index(), lock_blk, lock_off, true)?;
    }
    if duplicated && (check == UNIQUE_CHECK_YES || check == UNIQUE_CHECK_EXISTING) {
        // SAFETY: `values` and `isnull` hold entries for every key column of `p.index`.
        unsafe { unique_raise_dup_rs(p.heap(), p.index(), values, isnull, false) }?;
    }
    Ok(!duplicated)
}
/// The rows of the table that hold the unique key of `scan`.
pub(crate) fn rows_with_key(scan: &IndexScan<'_>) -> Result<Vec<u64>, PgError> {
    let (index_ref, heap) = (scan.index()?, scan.heap()?.as_ptr());
    let index = index_ref.as_ptr();
    let mut values = [0u64; INDEX_MAX_KEYS];
    let mut isnull = [false; INDEX_MAX_KEYS];
    for key in scan.keys() {
        let column = (key.sk_attno - 1).max(0) as usize;
        if column < INDEX_MAX_KEYS {
            values[column] = key.sk_argument as u64;
            isnull[column] = key.sk_flags & SK_ISNULL != 0;
        }
    }
    with_current(|cur_cx| {
        let keys = KeyColumns::open(index_ref, cur_cx)?;
        // SAFETY: the scan passes values for the key columns of `index`.
        let key = unsafe { keys.row(values.as_ptr().cast(), isnull.as_ptr()) }.unique_key()?;
        let Some(key) = key else {
            return Ok(Vec::new());
        };
        // SAFETY: `index` and `heap` are open for the scan.
        let (cfg, mut p) = unsafe { (index_analyzer_config(index)?, Prober::open(heap, index, ptr::null_mut())?) };
        let (cands, _) = scan_candidates(&mut p, key, cfg.hash, true, None, cur_cx)?;
        let mut twins = Vec::new();
        for cand in cands {
            let (blk, off) = unpack_tid(cand);
            // SAFETY: `values` and `isnull` have `INDEX_MAX_KEYS` entries.
            let out = unsafe { p.probe_row(blk, off, values.as_ptr(), isnull.as_ptr()) }?;
            if out.status != 0 {
                twins.push(cand);
            }
        }
        Ok(twins)
    })
}
/// The keys of a build in their order, in which rows with equal keys follow each other.
pub(crate) struct UniqueBuilder<'a> {
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    sort: ByteSort<'a>,
}
const KEY_BYTES: usize = size_of::<u64>();
impl<'a> UniqueBuilder<'a> {
    pub(crate) fn begin(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        cx: McxtRef<'a>,
        budget: usize,
    ) -> Result<Self, SiftError> {
        let work_kb = if budget <= 256 << 10 { 64 } else { (budget / 1024) as i32 };
        Ok(Self { heap, index, sort: ByteSort::begin(work_kb, Reads::Once, cx)? })
    }
    pub(crate) fn add(&mut self, blk: u32, off: u16, key: u64) -> Result<(), SiftError> {
        let mut row = [0; 2 * KEY_BYTES];
        row[..KEY_BYTES].copy_from_slice(&key.to_be_bytes());
        row[KEY_BYTES..].copy_from_slice(&pack_tid(blk, off).to_be_bytes());
        Ok(self.sort.put(&row)?)
    }
    pub(crate) fn finish(self) -> Result<(), SiftError> {
        // SAFETY: `self.heap` and `self.index` remain open for the build.
        let (mut p, row) = unsafe {
            let (h, i, n) = (self.heap, self.index, ptr::null_mut());
            (Prober::open(h, i, n)?, Prober::open(h, i, n)?)
        };
        bm25a_mem_sample();
        let mut sort = self.sort.finish()?;
        bm25a_mem_sample();
        let (mut same, mut last) = (Vec::<u64>::new(), None);
        let (mut values, mut isnull) = ([0u64; INDEX_MAX_KEYS], [false; INDEX_MAX_KEYS]);
        while let Some((key, tid)) = sort.next()?.and_then(<[u8]>::split_first_chunk::<KEY_BYTES>) {
            let (key, tid) = (Some(*key), tid.iter().fold(0, |tid, &byte| tid << 8 | u64::from(byte)));
            check_interrupts()?;
            if key != last {
                same.clear();
                last = key;
            } else {
                let (blk, off) = unpack_tid(tid);
                // SAFETY: `row` owns live executor handles and `values`/`isnull` hold `INDEX_MAX_KEYS` slots.
                let fetched = unsafe {
                    bm25a_unique_fetch_row_values_try(
                        row.info,
                        row.estate,
                        row.slot,
                        row.fetch,
                        blk,
                        off,
                        values.as_mut_ptr(),
                        isnull.as_mut_ptr(),
                    )
                }?;
                if fetched {
                    for &twin in &same {
                        let (blk, off) = unpack_tid(twin);
                        // SAFETY: `values` and `isnull` hold `INDEX_MAX_KEYS` entries.
                        if unsafe { p.probe_row(blk, off, values.as_ptr(), isnull.as_ptr()) }?.status != 0 {
                            // SAFETY: `values` and `isnull` hold values fetched from `row`.
                            unsafe {
                                unique_raise_dup_rs(p.heap(), p.index(), values.as_ptr(), isnull.as_ptr(), true)
                            }?;
                        }
                    }
                }
            }
            same.push(tid);
        }
        Ok(())
    }
}
/* ---- Direct C-linkage entrypoints (non-dlsym) ---- */
impl Prober {
    /// Makes the prober that the inserts of a statement share, which `cx` owns.
    ///
    /// # Safety
    /// Both relations must stay open until `cx` is reset or deleted.
    pub(crate) unsafe fn begin(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        cx: *mut sift_abi::HostMemCtx,
    ) -> Result<*mut Self, SiftError> {
        with_mcxt(cx, || {
            let segcx = super::create_child_mcxt(cx, c"sift unique segments", true)?;
            // SAFETY: caller guarantees `heap`, `index`, and `cx` remain live.
            let prober = unsafe { Self::open(heap, index, segcx) }?;
            let cleanup = super::create_child_mcxt(cx, c"sift unique probe cleanup", false)?;
            // SAFETY: the context is new, and goes before the ones that the prober uses.
            Ok(unsafe { sift_pg_base::pg::mcxt::pg_own_box(cleanup, prober) }?.0)
        })
    }

    /// Tells if no other row has the unique `key` of the row at `tid`, or raises for a duplicate.
    ///
    /// # Safety
    /// `values` and `nulls` must hold the columns of the index.
    pub(crate) unsafe fn check(
        &mut self,
        values: *const u64,
        nulls: *const bool,
        tid: u64,
        check: c_int,
        key: u64,
        layout: u32,
    ) -> Result<bool, SiftError> {
        let (block, offset) = unpack_tid(tid);
        // SAFETY: caller guarantees `values` and `nulls` hold all key columns.
        unsafe { unique_check_impl(self, values, nulls, block, offset, check, key, layout) }
    }
}

/// Gives back the lock on `key` that a check took.
///
/// # Safety
/// `index` must be open.
pub(crate) unsafe fn release_key(index: *mut sift_abi::HostRel, key: u64) -> Result<(), SiftError> {
    let (block, offset) = key_lock_tid(key);
    // SAFETY: the caller holds the index open.
    unique_lock_tid_rs(unsafe { &*index }, block, offset, true)
}
