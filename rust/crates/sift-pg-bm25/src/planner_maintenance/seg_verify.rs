use super::directory::IndexDirectory;
use super::host;
use super::open_segment::TextSegment;
use super::pg_syms::{bm25a_rel_must_exist, pg_try};
use super::sql_open::{open_inspected, with_index};
use super::wbuf_open::read_summary_from_page;
use super::wread::{WbufReader, wbuf_verify};
use crate::analyze::RsAnalyzer;
use crate::bm25::{sift_check_maintain, sift_inspect_expect};
use crate::consts::{SIFT_PT_WBUFHEADER, SIFT_SEG_WBUF_SEALED};
use crate::dispatch::io::seg_maint_budget;
use crate::dispatch::live::index_analyzer_config;
use crate::guard::opt_slice;
use crate::index_access::document::{IndexedRow, KeyColumns};
use crate::index_access::{child_context, in_context, unpack_tid};
use crate::inv_api::tid_to_key;
use crate::seg_abi::{CSiftDocChunk, CSiftSegSink};
use crate::text_index::TextIndex;
use crate::{SiftSegEntry, SiftTermFreq, SiftTermInfo};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostCallInfo, HostRel, HostSnap};
use sift_bm25::highlight::SeenBlocks;
use sift_bm25::varint::term_hash64;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_SB_PAGES;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::pg::{LockMode, OpenRel, PgMemCtx, RelFields};

/// The rows and postings that the index holds, to look for missing ones.
#[derive(Debug)]
struct VerifyBloom {
    bits: Vec<u64>,
    mask: usize,
    seed: u64,
}
impl VerifyBloom {
    fn new(nelems: u64, budget_kb: usize) -> Self {
        let cap_bytes = (budget_kb.max(64) * 1024).min(64 * 1024 * 1024);
        let want_bits = (nelems.max(1).saturating_mul(12)).min((cap_bytes as u64) * 8);
        let words = ((want_bits + 63) / 64).max(64).next_power_of_two() as usize;
        Self { bits: vec![0u64; words], mask: words * 64 - 1, seed: 0x9E37_79B9_7F4A_7C15 }
    }
    #[inline]
    fn hashes(&self, th: u64, key: u64, tf: u8) -> (usize, usize) {
        let mut h1 = th.wrapping_mul(0xBF58_476D_1CE4_E5B9)
            ^ key.wrapping_mul(0x94D0_49BB_1331_11EB)
            ^ (u64::from(tf) << 56)
            ^ self.seed;
        h1 ^= h1 >> 30;
        h1 = h1.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h1 ^= h1 >> 27;
        let h2 = h1.wrapping_mul(0x94D0_49BB_1331_11EB) ^ (h1 >> 31);
        ((h1 as usize) & self.mask, (h2 as usize) & self.mask)
    }
    #[inline]
    fn add(&mut self, th: u64, key: u64, tf: u8) {
        let (a, b) = self.hashes(th, key, tf);
        for k in 0..4usize {
            let bit = a.wrapping_add(k.wrapping_mul(b)) & self.mask;
            self.bits[bit >> 6] |= 1u64 << (bit & 63);
        }
    }
    #[inline]
    fn lacks(&self, th: u64, key: u64, tf: u8) -> bool {
        let (a, b) = self.hashes(th, key, tf);
        for k in 0..4usize {
            let bit = a.wrapping_add(k.wrapping_mul(b)) & self.mask;
            if (self.bits[bit >> 6] & (1u64 << (bit & 63))) == 0 {
                return true;
            }
        }
        false
    }
}
/// What the check of an index has seen so far.
#[derive(Debug)]
pub struct VerifyCtx {
    dir: IndexDirectory,
    seen: Option<SeenBlocks>,
    ndocs: u64,
    sum_dl: u64,
    nelems: u64,
    shared: Vec<[u32; 2]>,
    seg_idx: usize,
}

fn compute_shared_ranges(segs: &[SiftSegEntry]) -> Vec<[u32; 2]> {
    let mut imms: Vec<[u32; 2]> =
        segs.iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).map(|e| [e.sb_lo, e.sb_hi]).collect();
    imms.sort_unstable();
    let mut out: Vec<[u32; 2]> = Vec::new();
    let mut hi_seen: Option<u32> = None;
    for [lo, hi] in imms {
        if let Some(prev_hi) = hi_seen {
            if lo <= prev_hi {
                let ov_hi = hi.min(prev_hi);
                if let Some(last) = out.last_mut()
                    && lo <= last[1].saturating_add(1)
                {
                    last[1] = last[1].max(ov_hi);
                } else {
                    out.push([lo, ov_hi]);
                }
            }
            hi_seen = Some(prev_hi.max(hi));
        } else {
            hi_seen = Some(hi);
        }
    }
    out
}
fn has_page(docs: &CSiftDocChunk, page: usize) -> bool {
    (docs.pagemask[page / 64] >> (page % 64)) & 1 != 0
}

const fn heap_block(docs: &CSiftDocChunk, page: usize) -> u32 {
    docs.sb * SIFT_SB_PAGES as u32 + page as u32
}

fn verify_disjoint_pair(a: &mut TextSegment<'_>, b: &mut TextSegment<'_>) -> Result<(), SiftError> {
    let mut sb = a.header().sb_lo.max(b.header().sb_lo);
    let hi = a.header().sb_hi.min(b.header().sb_hi);
    while sb <= hi {
        let Some(docs) = a.docs_from(sb)?.filter(|docs| docs.sb <= hi) else { break };
        if let Some(others) = b.docs_from(docs.sb)?.filter(|others| others.sb == docs.sb) {
            for page in (0..SIFT_SB_PAGES).filter(|&page| has_page(&docs, page) && has_page(&others, page)) {
                let (rows, other_rows) = (a.live_rows(&docs, page)?, b.live_rows(&others, page)?);
                if rows.iter().zip(other_rows).any(|(row, other)| row & other != 0) {
                    return Err(SiftError::corrupt_index(format!(
                        "Segments {} and {} both hold a doc on heap block {}.",
                        a.entry().seg_gen,
                        b.entry().seg_gen,
                        heap_block(&docs, page)
                    )));
                }
            }
        }
        sb = docs.sb + 1;
    }
    Ok(())
}

impl VerifyCtx {
    /// Checks the options of the index.
    ///
    /// # Safety
    /// `snap` must be a live snapshot of `index`.
    pub(super) unsafe fn begin(index: &TextIndex, snap: *const CSiftDirSnapshot) -> Result<Self, SiftError> {
        // SAFETY: the index is open.
        let config = unsafe { index_analyzer_config(index.as_ptr()) }?;
        host::check_options(index, snap, config.tsconfig.as_ptr(), u64::from(config.hash))?;
        // SAFETY: the caller's.
        let dir = unsafe { IndexDirectory::copy_of(snap) };
        let shared = compute_shared_ranges(&dir.segs);
        Ok(Self { dir, seen: None, ndocs: 0, sum_dl: 0, nelems: 0, shared, seg_idx: 0 })
    }

    pub(super) fn segment(&mut self, index: &TextIndex, entry: &SiftSegEntry) -> Result<(), SiftError> {
        let at = self.seg_idx;
        self.seg_idx += 1;
        if entry.kind != SIFT_SEG_IMMUTABLE {
            self.nelems += wbuf_verify(index, entry)?;
            return Ok(());
        }
        self.ndocs += entry.ndocs;
        self.sum_dl += entry.sum_dl;
        in_context(c"sift verify segment", false, |cx| {
            let mut seg = TextSegment::open(index, entry, cx, true)?;
            let score = self.dir.score_ref();
            let stats = in_context(c"sift verify walk", false, |_| seg.measure(&score, true))?;
            self.nelems += stats.postings + entry.ndocs;
            if self.clashes(&mut seg)? { self.name_clash(index, at, &mut seg) } else { Ok(()) }
        })
    }

    /// Whether a live row of the segment is in an earlier one too. Tells it late or not at all when memory is short.
    fn clashes(&mut self, seg: &mut TextSegment<'_>) -> Result<bool, SiftError> {
        let (first, last) = (seg.header().sb_lo, seg.header().sb_hi);
        for &[lo, hi] in &self.shared {
            let seen = self.seen.get_or_insert_with(|| SeenBlocks::new(seg_maint_budget() / 2));
            let (mut sb, hi) = (lo.max(first), hi.min(last));
            while sb <= hi {
                let Some(docs) = seg.docs_from(sb)?.filter(|docs| docs.sb <= hi) else { break };
                for page in (0..SIFT_SB_PAGES).filter(|&page| has_page(&docs, page)) {
                    let live = seg.live_rows(&docs, page)?;
                    if live.iter().any(|&rows| rows != 0) && seen.merge_block(heap_block(&docs, page), &live) {
                        return Ok(true);
                    }
                }
                sb = docs.sb + 1;
            }
        }
        Ok(false)
    }

    /// Finds the earlier segment that holds a row of `seg` too.
    fn name_clash(&self, index: &TextIndex, at: usize, seg: &mut TextSegment<'_>) -> Result<(), SiftError> {
        let (lo, hi) = (seg.entry().sb_lo, seg.entry().sb_hi);
        let meets = |other: &&SiftSegEntry| other.kind == SIFT_SEG_IMMUTABLE && other.sb_hi >= lo && hi >= other.sb_lo;
        self.dir.segs.iter().take(at).filter(meets).try_for_each(|other| {
            in_context(c"sift verify earlier", false, |cx| {
                verify_disjoint_pair(&mut TextSegment::open(index, other, cx, true)?, seg)
            })
        })
    }

    pub(super) fn totals(&self) -> Result<(), SiftError> {
        let (docs, length) = (self.dir.meta.ndocs, self.dir.meta.sum_dl);
        if (self.ndocs, self.sum_dl) == (docs, length) {
            return Ok(());
        }
        Err(SiftError::corrupt_index(format!(
            "Metapage totals {docs} docs and {length} tokens, segments {} and {}.",
            self.ndocs, self.sum_dl
        )))
    }

    /// Looks up each live row of the table in what the index holds.
    pub(super) fn heap(&self, index: &TextIndex, snapshot: &HostSnap) -> Result<(), SiftError> {
        // SAFETY: the index is open.
        let config = unsafe { index_analyzer_config(index.as_ptr()) }?;
        let mut held = HeldRows {
            bf: VerifyBloom::new(self.nelems, seg_maint_budget() / 1024),
            th: 0,
            analyzer: RsAnalyzer::open(config)?,
        };
        for entry in &self.dir.segs {
            if entry.kind == SIFT_SEG_IMMUTABLE {
                held.add_segment(index, entry)?;
            } else {
                held.add_buffer(index, entry, config.prefix_len != 0)?;
            }
        }
        verify_heap(index, snapshot, held)
    }
}

/// The rows and postings that the index holds.
#[derive(Debug)]
struct HeldRows {
    bf: VerifyBloom,
    th: u64,
    analyzer: RsAnalyzer,
}

impl HeldRows {
    fn add_segment(&mut self, index: &TextIndex, entry: &SiftSegEntry) -> Result<(), SiftError> {
        let sink = CSiftSegSink {
            docs: Some(held_docs),
            term: Some(held_term),
            postings: Some(held_postings),
            field_posting_dl: false,
        };
        in_context(c"sift verify heap seg", false, |cx| {
            let mut seg = TextSegment::open(index, entry, cx, false)?;
            // SAFETY: the functions of the sink take this state.
            unsafe { seg.stream(seg_maint_budget() / 2, &sink, ptr::from_mut(self).cast()) }
        })
    }

    fn add_buffer(&mut self, index: &TextIndex, entry: &SiftSegEntry, prefixes: bool) -> Result<(), SiftError> {
        let mut docs = WbufReader::open(index, entry, false)?;
        while let Some(doc) = docs.next()? {
            if doc.deleted {
                continue;
            }
            self.bf.add(0, doc.key, 0);
            if !prefixes {
                doc.terms().for_each(|t| self.bf.add(term_hash64(t.term), doc.key, t.tf));
                continue;
            }
            let mut terms: Vec<_> = doc.terms().map(|t| SiftTermFreq::new(t.term, t.hash, t.tf, &[])).collect();
            for word in self.analyzer.expand_prefixes(&mut terms)? {
                self.bf.add(term_hash64(word.term()), doc.key, word.tf);
            }
            self.analyzer.reset();
        }
        Ok(())
    }

    /// Fails for a row of the table that the index lacks.
    fn check(&mut self, key: u64, text: &[u8]) -> Result<(), SiftError> {
        let (block, offset) = unpack_tid(key);
        if self.bf.lacks(0, key, 0) {
            return Err(SiftError::corrupt_index(format!(
                "Live heap tuple ({block},{offset}) is absent from the index."
            )));
        }
        if let Some(document) = self.analyzer.document(text, None)?
            && let Some(word) = document.terms.iter().find(|word| self.bf.lacks(term_hash64(word.term()), key, word.tf))
        {
            return Err(SiftError::corrupt_index(format!(
                "Term \"{}\" (tf {}) of heap tuple ({block},{offset}) is absent from the index.",
                String::from_utf8_lossy(word.term()),
                word.tf
            )));
        }
        self.analyzer.reset();
        Ok(())
    }
}

unsafe extern "C" fn held_docs(held: *mut c_void, keys: *const u64, _dl: *const u16, _fdl: *const u16, n: c_int) {
    // SAFETY: `add_segment` passes the state, and the stream `n` rows.
    let (held, keys) = unsafe { (&mut *held.cast::<HeldRows>(), opt_slice(keys, n.max(0) as usize)) };
    keys.iter().for_each(|&key| held.bf.add(0, key, 0));
}

unsafe extern "C" fn held_term(held: *mut c_void, term: *const u8, len: c_int, _info: *const SiftTermInfo) {
    // SAFETY: as in `held_docs`; the term has `len` bytes.
    let (held, term) = unsafe { (&mut *held.cast::<HeldRows>(), opt_slice(term, len.max(0) as usize)) };
    held.th = term_hash64(term);
}

unsafe extern "C" fn held_postings(
    held: *mut c_void,
    keys: *const u64,
    tfs: *const u8,
    _dl: *const u16,
    _pos: *const u8,
    _plen: *const u32,
    n: c_int,
) {
    sift_pg_base::ffi_catch_keep!((), {
        // SAFETY: as in `held_docs`; each row has a frequency.
        let (held, keys, tfs) = unsafe {
            let n = n.max(0) as usize;
            (&mut *held.cast::<HeldRows>(), opt_slice(keys, n), opt_slice(tfs, n))
        };
        keys.iter().zip(tfs).for_each(|(&key, &tf)| held.bf.add(held.th, key, tf));
    })
}

struct HeapCheck<'a> {
    keys: KeyColumns<'a>,
    row: PgMemCtx<'a>,
    held: HeldRows,
}

impl HeapCheck<'_> {
    fn check(&mut self, key: u64, row: IndexedRow<'_>) -> Result<(), SiftError> {
        self.row.reset()?;
        match row.document(self.row.mcxt())? {
            Some(document) => self.held.check(key, document.bytes()),
            None => Ok(()),
        }
    }
}

fn table_of(index: &TextIndex) -> Result<OpenRel, SiftError> {
    let table = index.indexed_table().ok_or_else(|| SiftError::invariant("an index without a table"))?;
    Ok(OpenRel::open(table, LockMode::ACCESS_SHARE)?)
}

fn verify_heap(index: &TextIndex, snapshot: &HostSnap, held: HeldRows) -> Result<(), SiftError> {
    in_context(c"sift verify heap", false, |cx| {
        // SAFETY: the index is open, and the context lives until the check has ended.
        let keys = unsafe { KeyColumns::open(index.as_ptr(), cx) }?;
        let row = child_context(cx, c"sift verify heap row")?;
        let mut check = HeapCheck { keys, row, held };
        let heap = table_of(index)?;
        // SAFETY: `check_row` takes `check` as its state.
        unsafe { host::heap_check(index, &heap, snapshot, check_row, ptr::from_mut(&mut check).cast()) }
    })
}

unsafe extern "C" fn check_row(
    index: *mut HostRel,
    tid: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    alive: bool,
    state: *mut c_void,
) {
    if alive {
        crate::index_access::pg_call(index, || {
            // SAFETY: the scan passes the state of `verify_heap` and a value for each column of the index.
            unsafe {
                let check = &mut *state.cast::<HeapCheck<'_>>();
                let row = check.keys.row(values, isnull);
                check.check(tid_to_key(tid.cast()), row)
            }
        });
    }
}

/// Checks everything that the index stores; with `heap` also that it holds each row of its table.
///
/// # Safety
/// `check` must be null or the running check of `sift.check`.
pub(super) unsafe fn verify_index(check: *mut c_void, oid: u32, heap: bool) -> Result<(), SiftError> {
    // SAFETY: the functions take no other pointers than names.
    pg_try(|| unsafe {
        sift_inspect_expect(bm25a_rel_must_exist(oid), c"sift".as_ptr(), ptr::null());
        sift_check_maintain(oid);
    })?;
    let index = open_inspected(oid, None)?;
    // SAFETY: the function takes no pointers.
    pg_try(|| unsafe { sift_check_maintain(oid) })?;
    let mut seen: Option<VerifyCtx> = None;
    // SAFETY: the caller's; the index is open and the state lives as long as the call.
    unsafe { host::verify(check, &index, (&raw mut seen).cast(), heap) }
}

pub(super) fn verify(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let args = host::verify_args(call)?;
    if args.columnar {
        return Ok(Some(args.result));
    }
    // SAFETY: there is no other check.
    unsafe { verify_index(ptr::null_mut(), args.oid as u32, args.heap) }?;
    Ok(Some(0))
}

/// Takes the totals out of the first sealed write buffer, as an older version left it.
pub(super) fn test_legacy_summary(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    with_index(call, Some("test_wbuf_legacy_summary"), |index, dir| {
        let sealed = dir.segs.iter().find(|entry| entry.kind == SIFT_SEG_WBUF_SEALED);
        sealed.map_or(Ok(false), |entry| clear_summary(index, entry))
    })
    .map(|cleared| Some(u64::from(cleared)))
}

fn clear_summary(index: &TextIndex, entry: &SiftSegEntry) -> Result<bool, SiftError> {
    let page = host::read_lane(index, u64::from(entry.header_blk), i64::from(sift_abi::SIFT_BUF_LOCK_EXCLUSIVE))?;
    let is_header = page.valid && page.page_type == u64::from(SIFT_PT_WBUFHEADER) && page.generation == entry.seg_gen;
    // SAFETY: the page is locked.
    let summary = is_header.then(|| unsafe { read_summary_from_page(page.data.cast(), page.used as usize) }).flatten();
    if let Some(mut summary) = summary {
        summary.flags = 0;
        host::write_summary(index, (&raw mut summary).cast(), page.buffer, false)?;
    }
    super::write_buffer::unlock(page.buffer)?;
    Ok(summary.is_some())
}
