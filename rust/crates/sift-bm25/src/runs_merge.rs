//! In-memory inverted buffer (`InvBuf`), spillable sorted runs (`Run`), multi-way merge
//! of runs and live segments (`merge_runs`, `merge_segments`), and tiered merge policy
//! (`MergePolicy`, `merge_tier`, `merge_pick`).
//!
//! Mirrors `src/bm25/inv.c`, `src/bm25/runs/`, and `src/bm25/merge/merge.c`.

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::varint::put_varint;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap};

use sift_host::{Host, SiftError, check_interrupts};

use crate::analyze::{Analyzer, TermFreq, field_dl};
use crate::bitmap::{SiftTid, grp_tids};
use crate::posting::ScoreRef;
use crate::segment::{
    SIFT_SEG_DIRTY, SIFT_SEG_POSITIONS, SegmentReader, SegmentWriter, SiftSegEntry,
};
use crate::stream::{PageSink, Spool};
use crate::varint::{get_varint_u32, get_varint64_n};

pub const SIFT_MERGE_FANIN: usize = 8;
pub const SIFT_MERGE_MAX_SEGMENTS: usize = 32;
pub const SIFT_MERGE_DEAD_PCT: u32 = 25;

/// Posting stored in an in-memory inverted buffer or sorted run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunPosting {
    pub key: SiftTid,
    pub tf: u8,
    pub dl: u16,
    pub pos_record: Option<Vec<u8>>,
}

/// In-memory inverted buffer (`SiftInvBuf`) accumulating documents in strictly ascending
/// `SiftTid` order within a memory budget.
#[derive(Debug)]
pub struct InvBuf {
    budget: usize,
    used_bytes: usize,
    positions: bool,
    nfields: usize,
    docs: Vec<(SiftTid, u16, Vec<u16>)>,
    terms: BTreeMap<Vec<u8>, Vec<RunPosting>>,
    last_key: Option<SiftTid>,
}

impl InvBuf {
    pub fn new(budget: usize, positions: bool, nfields: usize) -> Self {
        Self {
            budget,
            used_bytes: 0,
            positions,
            nfields,
            docs: Vec::new(),
            terms: BTreeMap::new(),
            last_key: None,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.budget > 0 && self.used_bytes >= self.budget
    }

    #[inline]
    pub fn ndocs(&self) -> usize {
        self.docs.len()
    }

    /// Analyzes `text` with `analyzer` and appends the document to the buffer.
    /// Returns `true` when the buffer has reached its memory budget and should flush/spill.
    pub fn add_text(
        &mut self,
        key: SiftTid,
        analyzer: &Analyzer,
        text: &[u8],
    ) -> Result<bool, SiftError> {
        let (terms, dl) = analyzer.analyze_doc(text);
        self.add_analyzed(key, &terms, dl)
    }

    /// Appends an already-analyzed document to the buffer (`sift_inv_add`).
    pub fn add_analyzed(
        &mut self,
        key: SiftTid,
        terms: &[TermFreq],
        dl: u16,
    ) -> Result<bool, SiftError> {
        if let Some(prev) = self.last_key
            && key <= prev
        {
            return Err(SiftError::Invariant {
                msg: "InvBuf documents must arrive in strictly ascending key order".to_owned(),
            });
        }
        let fdl = if self.nfields > 0 {
            field_dl(terms, self.nfields)
        } else {
            Vec::new()
        };
        self.docs.push((key, dl, fdl));
        self.used_bytes += 16 + self.nfields * 2;
        self.last_key = Some(key);

        for tf_entry in terms {
            let pos_record = if self.positions && !tf_entry.pos.is_empty() {
                self.used_bytes += tf_entry.pos.len();
                Some(tf_entry.pos.clone())
            } else {
                None
            };
            let list = self.terms.entry(tf_entry.term.clone()).or_insert_with(|| {
                self.used_bytes += tf_entry.term.len() + 32;
                Vec::new()
            });
            list.push(RunPosting {
                key,
                tf: tf_entry.tf,
                dl,
                pos_record,
            });
            self.used_bytes += 16;
        }
        Ok(self.is_full())
    }

    /// Writes the buffer directly into an immutable segment and resets the buffer (`sift_inv_write`).
    pub fn write_segment<S: PageSink>(
        &mut self,
        sink: &mut S,
        seg_gen: u64,
        score_ref: ScoreRef,
        fmt: u8,
        grouped_min_df: Option<usize>,
    ) -> Result<SiftSegEntry, SiftError> {
        let mut sw = SegmentWriter::begin_format(sink, seg_gen, score_ref, self.positions, fmt);
        if let Some(min_df) = grouped_min_df {
            sw.set_grouped_min_df(min_df);
        }
        if self.nfields > 0 {
            sw.set_fields(self.nfields)?;
        }
        for (key, dl, fdl) in &self.docs {
            let f_opt = (self.nfields > 0).then_some(fdl.as_slice());
            sw.add_doc(*key, *dl, f_opt)?;
        }
        sw.finish_docs()?;
        for (term, postings) in &self.terms {
            let pw = sw.begin_term(term)?;
            for p in postings {
                pw.add(p.key, p.tf, p.dl, p.pos_record.as_deref())?;
            }
            sw.end_term()?;
        }
        let entry = sw.finish()?;
        self.reset();
        Ok(entry)
    }

    /// Spills the buffer into a sorted [`Run`] (backed by a bounded-memory [`Spool`]) and resets.
    pub fn spill(&mut self, spool_budget: usize) -> Result<Run, SiftError> {
        let mut spool = Spool::with_budget(spool_budget);
        let mut buf = Vec::with_capacity(4096);

        // Header: ndocs, nterms, nfields, positions flag
        put_varint(&mut buf, self.docs.len() as u64);
        put_varint(&mut buf, self.terms.len() as u64);
        put_varint(&mut buf, self.nfields as u64);
        buf.push(u8::from(self.positions));

        // Docs
        let mut sum_dl = 0u64;
        for (key, dl, fdl) in &self.docs {
            put_varint(&mut buf, *key);
            put_varint(&mut buf, u64::from(*dl));
            sum_dl += u64::from(*dl);
            for &v in fdl {
                put_varint(&mut buf, u64::from(v));
            }
            if buf.len() >= 8192 {
                spool.write(&buf)?;
                buf.clear();
            }
        }

        // Terms (already sorted in BTreeMap order!)
        for (term, postings) in &self.terms {
            put_varint(&mut buf, term.len() as u64);
            buf.extend_from_slice(term);
            put_varint(&mut buf, postings.len() as u64);
            for p in postings {
                put_varint(&mut buf, p.key);
                buf.push(p.tf);
                put_varint(&mut buf, u64::from(p.dl));
                if let Some(ref pos) = p.pos_record {
                    put_varint(&mut buf, pos.len() as u64);
                    buf.extend_from_slice(pos);
                } else {
                    put_varint(&mut buf, 0);
                }
            }
            if buf.len() >= 8192 {
                spool.write(&buf)?;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            spool.write(&buf)?;
        }

        let run = Run {
            spool,
            ndocs: self.docs.len() as u64,
            sum_dl,
            nfields: self.nfields,
            positions: self.positions,
        };
        self.reset();
        Ok(run)
    }

    pub fn reset(&mut self) {
        self.docs.clear();
        self.terms.clear();
        self.used_bytes = 0;
        self.last_key = None;
    }
}

/// Spillable sorted run (`SiftRun`) serialized in a [`Spool`].
#[derive(Debug)]
pub struct Run {
    spool: Spool,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub nfields: usize,
    pub positions: bool,
}

impl Run {
    pub fn is_spilled(&self) -> bool {
        self.spool.is_spilled()
    }

    fn decode(&mut self) -> Result<DecodedRun, SiftError> {
        let data = self.spool.read_all()?;
        let mut p = 0usize;
        let read_v64 = |pos: &mut usize| -> Result<u64, SiftError> {
            let (v, u) = get_varint64_n(&data[*pos..]).ok_or_else(|| SiftError::CorruptData {
                msg: "truncated varint in sorted run".to_owned(),
                detail: String::new(),
            })?;
            *pos += u;
            Ok(v)
        };
        let read_v32 = |pos: &mut usize| -> Result<u32, SiftError> {
            let (v, u) = get_varint_u32(&data[*pos..]).ok_or_else(|| SiftError::CorruptData {
                msg: "truncated u32 varint in sorted run".to_owned(),
                detail: String::new(),
            })?;
            *pos += u;
            Ok(v)
        };

        let ndocs = read_v64(&mut p)? as usize;
        let nterms = read_v64(&mut p)? as usize;
        let nfields = read_v64(&mut p)? as usize;
        let positions = data.get(p).copied().unwrap_or(0) != 0;
        p += 1;

        let mut docs = Vec::with_capacity(ndocs);
        for _ in 0..ndocs {
            let key = read_v64(&mut p)?;
            let dl = read_v32(&mut p)? as u16;
            let mut fdl = Vec::with_capacity(nfields);
            for _ in 0..nfields {
                fdl.push(read_v32(&mut p)? as u16);
            }
            docs.push((key, dl, fdl));
        }

        let mut terms = Vec::with_capacity(nterms);
        for _ in 0..nterms {
            let tlen = read_v64(&mut p)? as usize;
            let term = data[p..p + tlen].to_vec();
            p += tlen;
            let df = read_v64(&mut p)? as usize;
            let mut postings = Vec::with_capacity(df);
            for _ in 0..df {
                let key = read_v64(&mut p)?;
                let tf = data[p];
                p += 1;
                let dl = read_v32(&mut p)? as u16;
                let plen = read_v64(&mut p)? as usize;
                let pos_record = if plen > 0 {
                    let rec = data[p..p + plen].to_vec();
                    p += plen;
                    Some(rec)
                } else {
                    None
                };
                postings.push(RunPosting {
                    key,
                    tf,
                    dl,
                    pos_record,
                });
            }
            terms.push((term, postings));
        }
        Ok(DecodedRun {
            docs,
            terms,
            nfields,
            positions,
        })
    }
}

struct DecodedRun {
    docs: Vec<(SiftTid, u16, Vec<u16>)>,
    terms: Vec<(Vec<u8>, Vec<RunPosting>)>,
    nfields: usize,
    positions: bool,
}

#[derive(Eq, PartialEq)]
struct TermHeapItem {
    term: Vec<u8>,
    run_idx: usize,
    term_idx: usize,
}

impl Ord for TermHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .term
            .cmp(&self.term)
            .then_with(|| other.run_idx.cmp(&self.run_idx))
    }
}
impl PartialOrd for TermHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[allow(clippy::too_many_arguments)]
fn begin_merged_segment<'a, S: PageSink>(
    sink: &'a mut S,
    seg_gen: u64,
    score_ref: ScoreRef,
    positions: bool,
    fmt: u8,
    grouped_min_df: Option<usize>,
    nfields: usize,
    all_docs: &mut [(SiftTid, u16, Vec<u16>)],
) -> Result<SegmentWriter<'a, S>, SiftError> {
    all_docs.sort_by_key(|(k, _, _)| *k);
    let mut sw = SegmentWriter::begin_format(sink, seg_gen, score_ref, positions, fmt);
    if let Some(min_df) = grouped_min_df {
        sw.set_grouped_min_df(min_df);
    }
    if nfields > 0 {
        sw.set_fields(nfields)?;
    }
    for (key, dl, fdl) in all_docs.iter() {
        let f_opt = (nfields > 0).then_some(fdl.as_slice());
        sw.add_doc(*key, *dl, f_opt)?;
    }
    sw.finish_docs()?;
    Ok(sw)
}

/// Multi-way k-way merges `runs` into a single immutable segment (`sift_runs_write`).
pub fn merge_runs<S: PageSink>(
    runs: &mut [Run],
    sink: &mut S,
    seg_gen: u64,
    score_ref: ScoreRef,
    fmt: u8,
    grouped_min_df: Option<usize>,
) -> Result<SiftSegEntry, SiftError> {
    let mut decoded = Vec::with_capacity(runs.len());
    for r in runs.iter_mut() {
        decoded.push(r.decode()?);
    }
    let nfields = decoded.iter().map(|d| d.nfields).max().unwrap_or(0);
    let positions = !decoded.is_empty() && decoded.iter().all(|d| d.positions);

    let mut all_docs: Vec<(SiftTid, u16, Vec<u16>)> = Vec::new();
    for d in &decoded {
        all_docs.extend(d.docs.iter().cloned());
    }
    let mut sw = begin_merged_segment(
        sink,
        seg_gen,
        score_ref,
        positions,
        fmt,
        grouped_min_df,
        nfields,
        &mut all_docs,
    )?;

    // K-way merge over sorted term lists
    let mut heap = BinaryHeap::new();
    for (ri, d) in decoded.iter().enumerate() {
        if let Some((term, _)) = d.terms.first() {
            heap.push(TermHeapItem {
                term: term.clone(),
                run_idx: ri,
                term_idx: 0,
            });
        }
    }

    while let Some(top) = heap.pop() {
        let cur_term = top.term;
        let mut merged_postings = Vec::new();
        let mut sources = vec![(top.run_idx, top.term_idx)];
        while let Some(peek) = heap.peek() {
            if peek.term == cur_term {
                if let Some(same) = heap.pop() {
                    sources.push((same.run_idx, same.term_idx));
                }
            } else {
                break;
            }
        }
        for (ri, ti) in sources {
            merged_postings.extend(decoded[ri].terms[ti].1.iter().cloned());
            let next_ti = ti + 1;
            if next_ti < decoded[ri].terms.len() {
                heap.push(TermHeapItem {
                    term: decoded[ri].terms[next_ti].0.clone(),
                    run_idx: ri,
                    term_idx: next_ti,
                });
            }
        }
        merged_postings.sort_by_key(|p| p.key);
        if !merged_postings.is_empty() {
            let pw = sw.begin_term(&cur_term)?;
            for p in &merged_postings {
                let pos_opt = if positions {
                    p.pos_record.as_deref()
                } else {
                    None
                };
                pw.add(p.key, p.tf, p.dl, pos_opt)?;
            }
            sw.end_term()?;
        }
    }

    sw.finish()
}

/// Multi-way merges the live documents and live postings of `segments` into a fresh
/// compacted segment (`sift_segs_write`), dropping all deleted documents and dead terms!
pub fn merge_segments<H: Host, S: PageSink>(
    segments: &mut [SegmentReader<'_, H>],
    sink: &mut S,
    seg_gen: u64,
    score_ref: ScoreRef,
    fmt: u8,
    grouped_min_df: Option<usize>,
) -> Result<Option<SiftSegEntry>, SiftError> {
    if segments.is_empty() {
        return Ok(None);
    }
    let nfields = segments
        .iter()
        .map(SegmentReader::nfields)
        .max()
        .unwrap_or(0);
    let positions = segments
        .iter()
        .all(|s| (s.entry.flags & SIFT_SEG_POSITIONS) != 0);

    // 1. Collect all live docs per segment and build doc-length lookup map
    let mut all_docs: Vec<(SiftTid, u16, Vec<u16>)> = Vec::new();
    let mut seg_live_maps: Vec<HashMap<SiftTid, u16>> = Vec::with_capacity(segments.len());

    for seg in segments.iter_mut() {
        check_interrupts(seg.sr.host())?;
        let docs = seg.collect_live_docs()?;
        let mut map = HashMap::with_capacity(docs.len());
        for &(k, dl, _) in &docs {
            map.insert(k, dl);
        }
        seg_live_maps.push(map);
        all_docs.extend(docs);
    }
    if all_docs.is_empty() {
        return Ok(None);
    }
    let mut sw = begin_merged_segment(
        sink,
        seg_gen,
        score_ref,
        positions,
        fmt,
        grouped_min_df,
        nfields,
        &mut all_docs,
    )?;

    // 2. Collect live postings across all input segments in dictionary order
    let mut merged_terms: BTreeMap<Vec<u8>, Vec<RunPosting>> = BTreeMap::new();
    for (si, seg) in segments.iter_mut().enumerate() {
        let live_map = &seg_live_maps[si];
        if live_map.is_empty() {
            continue;
        }
        let mut seg_terms = Vec::new();
        seg.dict.scan(&mut seg.sr, None, None, |term, info| {
            seg_terms.push((term.to_vec(), info.clone()));
            Ok(true)
        })?;
        for (term, info) in seg_terms {
            check_interrupts(seg.sr.host())?;
            let mut pc = seg.open_postings(&info, false)?;
            let bounds = pc.bounds();
            let has_pos = positions && pc.has_positions();
            let mut gi = 0usize;
            while let Some(grp) = pc.next_group()?.cloned() {
                let mut tids = Vec::new();
                grp_tids(&grp, None, &mut tids);
                let tfs = pc.decode_group_tfs(gi, grp.base as usize, tids.len())?;
                for (idx, &k) in tids.iter().enumerate() {
                    let Some(&dl) = live_map.get(&k) else {
                        continue;
                    };
                    let pos_rec = if has_pos {
                        Some(pc.position_record(grp.base + idx as u32)?)
                    } else {
                        None
                    };
                    merged_terms
                        .entry(term.clone())
                        .or_default()
                        .push(RunPosting {
                            key: k,
                            tf: tfs[idx],
                            dl,
                            pos_record: pos_rec,
                        });
                }
                if gi + 1 < bounds.len() {
                    gi += 1;
                }
            }
        }
    }

    for (term, mut postings) in merged_terms {
        postings.sort_by_key(|p| p.key);
        let pw = sw.begin_term(&term)?;
        for p in &postings {
            pw.add(p.key, p.tf, p.dl, p.pos_record.as_deref())?;
        }
        sw.end_term()?;
    }

    Ok(Some(sw.finish()?))
}

// ---- Tiered Merge Policy (src/bm25/merge/merge.c) ----

/// Tiered merge policy matching `SiftMergePolicy` in `src/bm25/merge/merge.h`.
#[derive(Copy, Clone, Debug)]
pub struct MergePolicy {
    pub tier_base: u64,
    pub fanin: usize,
    pub dead_pct: u32,
    pub max_merge_bytes: u64,
}

impl Default for MergePolicy {
    fn default() -> Self {
        Self {
            tier_base: 4 * 1024 * 1024,
            fanin: SIFT_MERGE_FANIN,
            dead_pct: SIFT_MERGE_DEAD_PCT,
            max_merge_bytes: 0,
        }
    }
}

/// Computes the size tier of a segment (`sift_merge_tier`).
pub const fn merge_tier(bytes: u64, floor_bytes: u64, fanin: usize) -> u32 {
    let denom = if floor_bytes == 0 { 1 } else { floor_bytes };
    let f = if fanin < 2 { 2 } else { fanin as u64 };
    let mut r = bytes / denom;
    let mut t = 0u32;
    while r >= f {
        r /= f;
        t += 1;
    }
    t
}

/// True if all entries belong to the same size tier (`sift_merge_same_tier`).
pub fn merge_same_tier(policy: &MergePolicy, entries: &[SiftSegEntry]) -> bool {
    let Some(first) = entries.first() else {
        return true;
    };
    let t0 = merge_tier(first.bytes, policy.tier_base, policy.fanin);
    entries[1..]
        .iter()
        .all(|e| merge_tier(e.bytes, policy.tier_base, policy.fanin) == t0)
}

/// Counts immutable segments that cannot pair with any other segment under `max_merge_bytes`
/// (`sift_merge_irreducible`).
pub fn merge_irreducible(entries: &[SiftSegEntry], max_merge_bytes: u64) -> usize {
    if max_merge_bytes == 0 {
        return 0;
    }
    let mut min0 = u64::MAX;
    let mut min1 = u64::MAX;
    let mut nimm = 0usize;
    for e in entries {
        if e.kind != SIFT_SEG_IMMUTABLE {
            continue;
        }
        nimm += 1;
        if e.bytes <= min0 {
            min1 = min0;
            min0 = e.bytes;
        } else if e.bytes < min1 {
            min1 = e.bytes;
        }
    }
    if nimm < 2 {
        return 0;
    }
    if min0 > max_merge_bytes || min1 > max_merge_bytes - min0 {
        return nimm;
    }
    entries
        .iter()
        .filter(|e| e.kind == SIFT_SEG_IMMUTABLE && e.bytes > max_merge_bytes - min0)
        .count()
}

/// Picks segments to merge under the tiered policy (`sift_merge_pick`).
pub fn merge_pick(
    policy: &MergePolicy,
    entries: &[SiftSegEntry],
    live_docs: &[u64],
    force: bool,
) -> Vec<SiftSegEntry> {
    let fanin = policy.fanin.max(2);
    let dead_pct = if policy.dead_pct == 0 {
        SIFT_MERGE_DEAD_PCT
    } else {
        policy.dead_pct
    };
    let mut imm: Vec<(usize, SiftSegEntry)> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == SIFT_SEG_IMMUTABLE)
        .map(|(i, &e)| (i, e))
        .collect();
    if imm.is_empty() {
        return Vec::new();
    }
    if force {
        if imm.len() == 1 {
            let (_, e) = imm[0];
            if (e.flags & SIFT_SEG_DIRTY) != 0 {
                return vec![e];
            }
            return Vec::new();
        }
        return imm.into_iter().map(|(_, e)| e).collect();
    }
    imm.sort_by_key(|&(_, e)| e.bytes);

    // 1. Check for a tier with >= fanin segments
    let mut i = 0usize;
    while i < imm.len() {
        let t = merge_tier(imm[i].1.bytes, policy.tier_base, fanin);
        let mut j = i + 1;
        while j < imm.len() && merge_tier(imm[j].1.bytes, policy.tier_base, fanin) == t {
            j += 1;
        }
        if j - i >= fanin {
            let take = (j - i).min(2 * fanin);
            return imm[i..i + take].iter().map(|&(_, e)| e).collect();
        }
        i = j;
    }

    // 2. Too many directory entries: merge smallest `fanin`
    let max_entries = SIFT_MERGE_MAX_SEGMENTS.max(2 * fanin);
    if entries.len() > max_entries && imm.len() >= fanin {
        return imm[..fanin].iter().map(|&(_, e)| e).collect();
    }

    // 3. Lone segment with >= dead_pct% dead docs
    for (orig_i, e) in imm {
        if (e.flags & SIFT_SEG_DIRTY) == 0 {
            continue;
        }
        let live = live_docs.get(orig_i).copied().unwrap_or(e.ndocs);
        if live * 100 <= e.ndocs * u64::from(100 - dead_pct) {
            return vec![e];
        }
    }
    Vec::new()
}
