#![forbid(unsafe_code)]

//! Inverted-buffer engine.
//!
//! Manages open-addressed term resolution, rehashing, memory-admission planning,
//! capacity pre-planning, slice-pool posting encoding/decoding, prefix8 sorting,
//! and sorted-run spill framing without `unsafe` code.

use core::cmp::Ordering;
use sift_abi::varint::put_varint;
use sift_abi::varint::varint_len;
use sift_abi::varint::zigzag;

use crate::{SIFT_FIELD_BASE, SIFT_MAX_DL};

/// Log2 of one slice-pool block size (64 KiB).
pub(crate) const INV_POOL_SHIFT: u32 = 16;
/// Byte size of one slice-pool block (64 KiB).
pub const INV_POOL_BLOCK: usize = 1 << INV_POOL_SHIFT;
/// Number of slice-chain growth levels.
pub(crate) const INV_NLEVELS: usize = 8;
/// Byte sizes for slice-chain levels 0..7.
pub(crate) const INV_SLICE_SIZE: [u32; INV_NLEVELS] = [16, 32, 64, 128, 256, 512, 1024, 2048];
/// Sentinel bit in `SiftTermFreq.ref` marking an unseen term slot.
pub(crate) const INV_NEW_TERM: u32 = 1 << 31;
/// Postings per decode/spill chunk.
pub(crate) const INV_CHUNK: usize = 64;
/// PostgreSQL/portable page size used in budget formulas.
pub(crate) const INV_BLCKSZ: usize = 8192;
/// Default run IO buffer cap.
pub(crate) const INV_IO_BUF: usize = 65536;
/// Worst-case dictionary entry bytes (excluding term text).
pub(crate) const INV_DICT_ENTRY_BYTES: usize = 32;
/// Worst-case posting blob bytes (excluding positions).
pub(crate) const INV_BLOB_POSTING_BYTES: u64 = 8;
/// Minimum postings cap used in `maxdf_full`.
pub(crate) const INV_MIN_RUN_POSTINGS: u64 = 64;

/// C-ABI mirror of `InvTerm` in `src/bm25/bridge/inv.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct InvTerm {
    pub head: u64,
    pub cur: u64,
    pub end: u64,
    pub hash: u32,
    pub term_off: u32,
    pub df: u32,
    pub last: u32,
    pub len: u16,
    pub level: u8,
    pub haspos: bool,
}

/// C-ABI mirror of `SortTerm` in `src/bm25/bridge/inv.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SortTerm {
    pub prefix: u64,
    pub idx: u32,
}

/// Borrowed view of one incoming document term for safe Rust processing.
#[derive(Debug)]
pub struct InvTermInput<'a> {
    pub term: &'a [u8],
    pub hash: u32,
    pub tf: u8,
    pub pos: Option<&'a [u8]>,
    pub r#ref: u32,
}

/// Exact capacity requirements for adding one document without allocating inside Rust.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct InvGrowPlan {
    pub need_maxdocs: u32,
    pub need_mask: u32,
    pub need_maxterms: u32,
    pub need_tcap: usize,
    pub need_nblocks: u64,
    pub need_maxblocks: u64,
    pub status: i32,
}

/// Status codes returned in `InvGrowPlan::status` and `inv_add_doc`.
pub const INV_OK: i32 = 0;
pub(crate) const INV_ERR_INVARIANT_ORDER: i32 = 1;
pub(crate) const INV_ERR_TERM_ADDR_OVERFLOW: i32 = 2;
pub(crate) const INV_ERR_POOL_EXHAUSTED: i32 = 3;
pub(crate) const INV_ERR_INVARIANT_POS: i32 = 4;

/// Mutable cursor iterating postings of one `InvTerm` in the slice pool.
#[derive(Copy, Clone, Debug, Default)]
pub struct InvTermCursor {
    pub cur: u64,
    pub end: u64,
    pub ord: u32,
    pub left: u32,
    pub level: u8,
    pub haspos: bool,
}

impl InvTermCursor {
    /// Initializes a cursor at the head of `term`.
    #[must_use]
    pub const fn new(term: &InvTerm) -> Self {
        Self {
            cur: term.head,
            end: term.head + (INV_SLICE_SIZE[0] as u64) - 8,
            ord: 0,
            left: term.df,
            level: 0,
            haspos: term.haspos,
        }
    }
}

#[inline]
const fn doc_key(d: u64) -> u64 {
    d >> 16
}

#[inline]
const fn doc_dl(d: u64) -> u16 {
    d as u16
}

#[inline]
fn posting_dl(first_byte: u8, nf: usize, docs: &[u64], fdl: &[u16], ord: u32) -> u16 {
    if nf > 0 && first_byte >= SIFT_FIELD_BASE && (first_byte - SIFT_FIELD_BASE) < nf as u8 {
        fdl[(ord as usize) * nf + usize::from(first_byte - SIFT_FIELD_BASE)]
    } else {
        doc_dl(docs[ord as usize])
    }
}

#[inline]
fn pool_alloc_step(nblocks: &mut u64, pool_next: &mut u64, size: u32) -> u64 {
    let block_mask = (INV_POOL_BLOCK as u64) - 1;
    if (*pool_next >> INV_POOL_SHIFT) >= *nblocks
        || (*pool_next & block_mask) + u64::from(size) > INV_POOL_BLOCK as u64
    {
        *nblocks += 1;
        *pool_next = (*nblocks - 1) << INV_POOL_SHIFT;
    }
    let a = *pool_next;
    *pool_next += u64::from(size);
    a
}

#[inline]
fn slice_put_byte(
    blocks: &mut [&mut [u8]],
    nblocks: &mut u64,
    pool_next: &mut u64,
    t: &mut InvTerm,
    v: u8,
) {
    if t.cur == t.end {
        let lvl = (usize::from(t.level) + 1).min(INV_NLEVELS - 1);
        let a = pool_alloc_step(nblocks, pool_next, INV_SLICE_SIZE[lvl]);
        let end_blk = (t.end >> INV_POOL_SHIFT) as usize;
        let end_off = (t.end as usize) & (INV_POOL_BLOCK - 1);
        blocks[end_blk][end_off..end_off + 8].copy_from_slice(&a.to_le_bytes());
        t.cur = a;
        t.end = a + u64::from(INV_SLICE_SIZE[lvl]) - 8;
        t.level = lvl as u8;
    }
    let blk = (t.cur >> INV_POOL_SHIFT) as usize;
    let off = (t.cur as usize) & (INV_POOL_BLOCK - 1);
    blocks[blk][off] = v;
    t.cur += 1;
}

#[inline]
fn slice_get_byte(blocks: &[&[u8]], c: &mut InvTermCursor) -> u8 {
    if c.cur == c.end {
        let lvl = (usize::from(c.level) + 1).min(INV_NLEVELS - 1);
        c.level = lvl as u8;
        let end_blk = (c.end >> INV_POOL_SHIFT) as usize;
        let end_off = (c.end as usize) & (INV_POOL_BLOCK - 1);
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&blocks[end_blk][end_off..end_off + 8]);
        c.cur = u64::from_le_bytes(raw);
        c.end = c.cur + u64::from(INV_SLICE_SIZE[lvl]) - 8;
    }
    let blk = (c.cur >> INV_POOL_SHIFT) as usize;
    let off = (c.cur as usize) & (INV_POOL_BLOCK - 1);
    let v = blocks[blk][off];
    c.cur += 1;
    v
}

#[inline]
fn slice_read_varint_copy(blocks: &[&[u8]], c: &mut InvTermCursor, out: &mut Vec<u8>) -> u32 {
    let mut x = 0u32;
    let mut s = 0u32;
    loop {
        let b = slice_get_byte(blocks, c);
        out.push(b);
        x |= u32::from(b & 0x7f) << s;
        if (b & 0x80) == 0 {
            return x;
        }
        s += 7;
    }
}

#[inline]
fn slice_copy_pos_record(blocks: &[&[u8]], c: &mut InvTermCursor, out: &mut Vec<u8>) {
    if (slice_read_varint_copy(blocks, c, out) & 1) != 0 {
        let n = slice_read_varint_copy(blocks, c, out);
        for _ in 0..=n {
            let _ = slice_read_varint_copy(blocks, c, out);
        }
    }
}

#[inline]
fn slice_read_posting(blocks: &[&[u8]], c: &mut InvTermCursor) -> (u32, u8) {
    let mut v = 0u64;
    let mut s = 0u32;
    loop {
        let b = slice_get_byte(blocks, c);
        v |= u64::from(b & 0x7f) << s;
        if (b & 0x80) == 0 {
            break;
        }
        s += 7;
    }
    c.ord += (v >> 1) as u32;
    let tf = if (v & 1) != 0 {
        slice_get_byte(blocks, c)
    } else {
        1
    };
    (c.ord, tf)
}

/// Resolves every incoming term against open-addressed `slots[..=mask]`, setting
/// `terms[i].ref` to `tidx` (existing) or `INV_NEW_TERM | free_slot` (fresh).
/// Returns the number of fresh terms.
pub fn resolve_terms(
    slots: &[u64],
    mask: u32,
    inv_terms: &[InvTerm],
    tbytes: &[u8],
    terms: &mut [InvTermInput<'_>],
) -> u32 {
    let mut fresh = 0u32;
    for tf in terms.iter_mut() {
        let mut h = tf.hash & mask;
        let mut found: Option<u32> = None;
        loop {
            let s = slots[h as usize];
            if s == 0 {
                break;
            }
            let tidx = (s as u32) - 1;
            let it = &inv_terms[tidx as usize];
            if it.hash == tf.hash && usize::from(it.len) == tf.term.len() {
                let start = it.term_off as usize;
                let end = start + usize::from(it.len);
                if &tbytes[start..end] == tf.term {
                    found = Some(tidx);
                    break;
                }
            }
            h = (h + 1) & mask;
        }
        if let Some(tidx) = found {
            tf.r#ref = tidx;
        } else {
            tf.r#ref = INV_NEW_TERM | h;
            fresh += 1;
        }
    }
    fresh
}

/// Rehashes `old_slots` into zeroed `new_slots` with mask `new_mask`.
pub(crate) fn rehash_slots(old_slots: &[u64], new_slots: &mut [u64], new_mask: u32) {
    for &entry in old_slots {
        if entry == 0 {
            continue;
        }
        let mut h = ((entry >> 32) as u32) & new_mask;
        while new_slots[h as usize] != 0 {
            h = (h + 1) & new_mask;
        }
        new_slots[h as usize] = entry;
    }
}

#[inline]
fn grow_plan_cost(mut old: usize, need: usize, elem_bytes: usize, small_overhead: usize) -> usize {
    let mut cost = 0usize;
    while old < need {
        cost = cost.saturating_add(
            old.saturating_mul(2)
                .saturating_mul(elem_bytes)
                .saturating_add(small_overhead),
        );
        old = old.saturating_mul(2);
    }
    cost
}

/// Parameters for `admit_doc` cost evaluation.
#[derive(Copy, Clone, Debug)]
pub(crate) struct InvAdmitParams {
    pub ndocs: u32,
    pub maxdocs: u32,
    pub doc_bytes: usize,
    pub inv_nterms: u32,
    pub maxterms: u32,
    pub mask: u32,
    pub tlen: usize,
    pub tcap: usize,
    pub nblocks: u64,
    pub maxblocks: u64,
    pub pool_next: u64,
    pub pool_max: u32,
    pub positions: bool,
    pub small_overhead: usize,
    pub available: usize,
}

/// Evaluates `sift_inv_admit` cost model (also resolving `terms`).
pub(crate) fn admit_doc(
    slots: &[u64],
    inv_terms: &[InvTerm],
    tbytes: &[u8],
    terms: &mut [InvTermInput<'_>],
    p: &InvAdmitParams,
) -> bool {
    let fresh = resolve_terms(slots, p.mask, inv_terms, tbytes, terms);
    let distinct = (p.inv_nterms + fresh) as usize;
    let mut pool_block = p.nblocks.max(1) - 1;
    let mut pool_used = if p.nblocks > 0 {
        (p.pool_next - ((p.nblocks - 1) << INV_POOL_SHIFT)) as u32
    } else {
        0u32
    };
    let mut termbytes = p.tlen;

    let pool_plan = |blk: &mut u64, used: &mut u32, sz: u32| {
        if (*used as usize) + (sz as usize) > INV_POOL_BLOCK {
            *blk += 1;
            *used = 0;
        }
        *used += sz;
    };

    for tf in terms.iter() {
        let is_fresh = (tf.r#ref & INV_NEW_TERM) != 0;
        if is_fresh {
            termbytes += tf.term.len();
        }
        let t_opt = if is_fresh {
            None
        } else {
            Some(&inv_terms[tf.r#ref as usize])
        };
        let mut level = t_opt.map_or(0usize, |t| usize::from(t.level));
        let mut room = t_opt.map_or(INV_SLICE_SIZE[0] - 8, |t| (t.end - t.cur) as u32);
        let last = t_opt.map_or(0u32, |t| t.last);
        let bits = u64::from(p.ndocs - last) << 1;
        let poslen = if p.positions {
            tf.pos.map_or(0u64, |b| b.len() as u64)
        } else {
            0
        };
        let mut bytes = (varint_len(bits) as u64) + u64::from(tf.tf > 1) + poslen;
        if t_opt.is_none() {
            pool_plan(&mut pool_block, &mut pool_used, INV_SLICE_SIZE[0]);
        }
        while bytes > u64::from(room) {
            bytes -= u64::from(room);
            level = (level + 1).min(INV_NLEVELS - 1);
            pool_plan(&mut pool_block, &mut pool_used, INV_SLICE_SIZE[level]);
            room = INV_SLICE_SIZE[level] - 8;
        }
    }

    let mut cost = 0usize;
    if pool_used != 0 && pool_block + 1 > p.nblocks {
        let blocks = pool_block + 1;
        if p.ndocs != 0 && blocks > u64::from(p.pool_max) {
            return false;
        }
        cost = cost.saturating_add(
            ((blocks - p.nblocks) as usize).saturating_mul(INV_POOL_BLOCK + p.small_overhead),
        );
        cost = cost.saturating_add(grow_plan_cost(
            p.maxblocks as usize,
            blocks as usize,
            core::mem::size_of::<usize>(),
            p.small_overhead,
        ));
    }
    if p.ndocs == p.maxdocs {
        cost = cost.saturating_add(
            (p.maxdocs as usize)
                .saturating_mul(2)
                .saturating_mul(p.doc_bytes)
                .saturating_add(4 * p.small_overhead),
        );
    }
    cost = cost.saturating_add(grow_plan_cost(
        p.maxterms as usize,
        distinct,
        core::mem::size_of::<InvTerm>(),
        p.small_overhead,
    ));
    cost = cost.saturating_add(grow_plan_cost(
        (p.mask as usize) + 1,
        distinct * 2 + 1,
        core::mem::size_of::<u64>(),
        p.small_overhead,
    ));
    cost = cost.saturating_add(grow_plan_cost(p.tcap, termbytes, 1, p.small_overhead));
    cost <= p.available
}

/// State snapshot used by `plan_add_doc`.
#[derive(Copy, Clone, Debug)]
pub struct InvPlanState {
    pub key: u64,
    pub last_doc_key: u64,
    pub dl: u32,
    pub ndocs: u32,
    pub maxdocs: u32,
    pub nterms: u32,
    pub maxterms: u32,
    pub mask: u32,
    pub tlen: usize,
    pub tcap: usize,
    pub nblocks: u64,
    pub maxblocks: u64,
    pub pool_next: u64,
    pub pool_max: u32,
    pub positions: bool,
}

/// Pre-computes exact buffer capacities needed before `add_doc` runs so C can
/// perform all `MemoryContext` allocations + `inv_reserve` checks upfront.
#[must_use]
pub fn plan_add_doc(
    s: &InvPlanState,
    inv_terms: &[InvTerm],
    terms: &[InvTermInput<'_>],
) -> InvGrowPlan {
    let mut out = InvGrowPlan {
        need_maxdocs: s.maxdocs,
        need_mask: s.mask,
        need_maxterms: s.maxterms,
        need_tcap: s.tcap,
        need_nblocks: s.nblocks,
        need_maxblocks: s.maxblocks,
        status: INV_OK,
    };
    if (s.ndocs > 0 && s.key <= s.last_doc_key) || (terms.is_empty() != (s.dl == 0)) {
        out.status = INV_ERR_INVARIANT_ORDER;
        return out;
    }
    if s.ndocs == s.maxdocs {
        out.need_maxdocs = s.maxdocs.saturating_mul(2);
    }

    let mut fresh = 0u32;
    let mut fresh_bytes = 0usize;
    for tf in terms {
        if (tf.r#ref & INV_NEW_TERM) != 0 {
            fresh += 1;
            fresh_bytes = fresh_bytes.saturating_add(tf.term.len());
        }
    }
    let total_terms = s.nterms + fresh;
    while total_terms.saturating_mul(2) > out.need_mask {
        out.need_mask = out.need_mask.saturating_mul(2).saturating_add(1);
    }
    while total_terms > out.need_maxterms {
        out.need_maxterms = out.need_maxterms.saturating_mul(2);
    }
    let need_tlen = s.tlen.saturating_add(fresh_bytes);
    if need_tlen > u32::MAX as usize {
        out.status = INV_ERR_TERM_ADDR_OVERFLOW;
        return out;
    }
    while out.need_tcap < need_tlen {
        out.need_tcap = out.need_tcap.saturating_mul(2).min(u32::MAX as usize);
    }

    // Simulate exact pool_alloc sequence: first term_new slices, then posting slices.
    let mut sim_blocks = s.nblocks;
    let mut sim_next = s.pool_next;
    let mut sim_cur = Vec::with_capacity(terms.len());
    let mut sim_end = Vec::with_capacity(terms.len());
    let mut sim_lvl = Vec::with_capacity(terms.len());
    let mut sim_last = Vec::with_capacity(terms.len());

    for tf in terms {
        if (tf.r#ref & INV_NEW_TERM) != 0 {
            let head = pool_alloc_step(&mut sim_blocks, &mut sim_next, INV_SLICE_SIZE[0]);
            sim_cur.push(head);
            sim_end.push(head + u64::from(INV_SLICE_SIZE[0]) - 8);
            sim_lvl.push(0usize);
            sim_last.push(0u32);
        } else {
            let it = &inv_terms[tf.r#ref as usize];
            sim_cur.push(it.cur);
            sim_end.push(it.end);
            sim_lvl.push(usize::from(it.level));
            sim_last.push(it.last);
        }
    }

    for (i, tf) in terms.iter().enumerate() {
        let mut bytes = varint_len(u64::from(s.ndocs - sim_last[i]) << 1) + usize::from(tf.tf > 1);
        let haspos = s.positions && tf.pos.is_some();
        if (tf.r#ref & INV_NEW_TERM) == 0 {
            let it = &inv_terms[tf.r#ref as usize];
            if it.df > 0 && it.haspos != haspos {
                out.status = INV_ERR_INVARIANT_POS;
                return out;
            }
        }
        if haspos {
            bytes += tf.pos.map_or(0, <[u8]>::len);
        }
        let mut room = (sim_end[i] - sim_cur[i]) as usize;
        let mut lvl = sim_lvl[i];
        while bytes > room {
            bytes -= room;
            lvl = (lvl + 1).min(INV_NLEVELS - 1);
            let _ = pool_alloc_step(&mut sim_blocks, &mut sim_next, INV_SLICE_SIZE[lvl]);
            room = (INV_SLICE_SIZE[lvl] as usize) - 8;
        }
    }

    if sim_blocks > u64::from(s.pool_max) && s.ndocs >= 1 {
        out.status = INV_ERR_POOL_EXHAUSTED;
        return out;
    }
    out.need_nblocks = sim_blocks;
    while out.need_maxblocks < sim_blocks {
        out.need_maxblocks = out.need_maxblocks.saturating_mul(2);
    }
    out
}

/// Mutable state passed into `add_doc_exec`.
#[derive(Debug)]
pub struct InvExecState<'a> {
    pub docs: &'a mut [u64],
    pub ndocs: &'a mut u32,
    pub sum_dl: &'a mut u64,
    pub pos_bytes: &'a mut u64,
    pub terms: &'a mut [InvTerm],
    pub nterms: &'a mut u32,
    pub slots: &'a mut [u64],
    pub mask: u32,
    pub tbytes: &'a mut [u8],
    pub tlen: &'a mut usize,
    pub blocks: &'a mut [&'a mut [u8]],
    pub used_blocks: &'a mut u64,
    pub pool_next: &'a mut u64,
    pub term_full: &'a mut bool,
    pub maxdf_full: u32,
    pub positions: bool,
}

/// Executes document insertion into pre-sized inverted-buffer buffers.
pub fn add_doc_exec(
    st: &mut InvExecState<'_>,
    key: u64,
    dl: u32,
    rehash_happened: bool,
    incoming: &mut [InvTermInput<'_>],
) -> i32 {
    let ord = *st.ndocs;
    let clamped_dl = dl.min(u32::from(SIFT_MAX_DL));
    st.docs[ord as usize] = (key << 16) | u64::from(clamped_dl);
    *st.sum_dl += u64::from(clamped_dl);
    *st.ndocs += 1;

    if rehash_happened {
        let cur_terms = &st.terms[..(*st.nterms as usize)];
        let cur_tbytes = &st.tbytes[..*st.tlen];
        let _ = resolve_terms(st.slots, st.mask, cur_terms, cur_tbytes, incoming);
    }

    for tf in incoming.iter_mut() {
        if (tf.r#ref & INV_NEW_TERM) != 0 {
            let mut h = tf.r#ref & !INV_NEW_TERM;
            let idx = *st.nterms as usize;
            let off = *st.tlen;
            let tlen = tf.term.len();
            st.tbytes[off..off + tlen].copy_from_slice(tf.term);
            *st.tlen += tlen;
            let head = pool_alloc_step(st.used_blocks, st.pool_next, INV_SLICE_SIZE[0]);
            st.terms[idx] = InvTerm {
                head,
                cur: head,
                end: head + u64::from(INV_SLICE_SIZE[0]) - 8,
                hash: tf.hash,
                term_off: off as u32,
                df: 0,
                last: 0,
                len: tlen as u16,
                level: 0,
                haspos: false,
            };
            while st.slots[h as usize] != 0 {
                h = (h + 1) & st.mask;
            }
            *st.nterms += 1;
            st.slots[h as usize] = (u64::from(tf.hash) << 32) | u64::from(*st.nterms);
            tf.r#ref = idx as u32;
        }
    }

    for tf in incoming.iter() {
        let t = &mut st.terms[tf.r#ref as usize];
        let mut v = (u64::from(ord - t.last) << 1) | u64::from(tf.tf > 1);
        while v >= 0x80 {
            slice_put_byte(st.blocks, st.used_blocks, st.pool_next, t, (v as u8) | 0x80);
            v >>= 7;
        }
        slice_put_byte(st.blocks, st.used_blocks, st.pool_next, t, v as u8);
        if tf.tf > 1 {
            slice_put_byte(st.blocks, st.used_blocks, st.pool_next, t, tf.tf);
        }
        let haspos = st.positions && tf.pos.is_some();
        if t.df == 0 {
            t.haspos = haspos;
        } else if t.haspos != haspos {
            return INV_ERR_INVARIANT_POS;
        }
        if t.haspos
            && let Some(pb) = tf.pos
        {
            *st.pos_bytes += pb.len() as u64;
            for &b in pb {
                slice_put_byte(st.blocks, st.used_blocks, st.pool_next, t, b);
            }
        }
        t.last = ord;
        t.df += 1;
        if t.df >= st.maxdf_full {
            *st.term_full = true;
        }
    }
    INV_OK
}

/// Fills and sorts `out[..inv_terms.len()]` in exact lexicographical byte order.
pub fn sort_terms(inv_terms: &[InvTerm], tbytes: &[u8], out: &mut [SortTerm]) {
    for (i, t) in inv_terms.iter().enumerate() {
        let len = usize::from(t.len);
        let start = t.term_off as usize;
        let tb = &tbytes[start..start + len];
        let mut pre = 0u64;
        for &b in tb.iter().take(8) {
            pre = (pre << 8) | u64::from(b);
        }
        if len < 8 {
            pre <<= (8 - len) * 8;
        }
        out[i] = SortTerm {
            prefix: pre,
            idx: i as u32,
        };
    }
    sift_host::sort::sort_by(&mut out[..], &mut |a, b| {
        if a.prefix != b.prefix {
            return a.prefix.cmp(&b.prefix);
        }
        let ta = &inv_terms[a.idx as usize];
        let tb = &inv_terms[b.idx as usize];
        let sa = &tbytes[ta.term_off as usize..ta.term_off as usize + usize::from(ta.len)];
        let sb = &tbytes[tb.term_off as usize..tb.term_off as usize + usize::from(tb.len)];
        match sa.cmp(sb) {
            Ordering::Less => Ordering::Less,
            Ordering::Equal => Ordering::Equal,
            Ordering::Greater => Ordering::Greater,
        }
    });
}

#[derive(Debug)]
pub struct ReadTermChunkArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub blocks: &'a0 [&'a1 [u8]],
    pub docs: &'a2 [u64],
    pub fdl: &'a3 [u16],
    pub nf: usize,
    pub first_byte: u8,
    pub cursor: &'a4 mut InvTermCursor,
    pub keys_out: &'a5 mut [u64],
    pub tf_out: &'a6 mut [u8],
    pub dl_out: &'a7 mut [u16],
    pub pos_out: &'a8 mut Vec<u8>,
    pub plen_out: &'a9 mut [u32],
}
/// Decodes up to `INV_CHUNK` postings of a term for `sift_inv_write_tracked`.
pub fn read_term_chunk(
    ReadTermChunkArgs {
        blocks,
        docs,
        fdl,
        nf,
        first_byte,
        cursor,
        keys_out,
        tf_out,
        dl_out,
        pos_out,
        plen_out,
    }: ReadTermChunkArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> usize {
    let n = (cursor.left as usize)
        .min(INV_CHUNK)
        .min(keys_out.len())
        .min(tf_out.len())
        .min(dl_out.len());
    pos_out.clear();
    for i in 0..n {
        let (ord, tf) = slice_read_posting(blocks, cursor);
        if cursor.haspos {
            let start = pos_out.len();
            slice_copy_pos_record(blocks, cursor, pos_out);
            plen_out[i] = (pos_out.len() - start) as u32;
        }
        keys_out[i] = doc_key(docs[ord as usize]);
        tf_out[i] = tf;
        dl_out[i] = posting_dl(first_byte, nf, docs, fdl, ord);
    }
    cursor.left -= n as u32;
    n
}

#[derive(Debug)]
pub struct EncodeSpillDocsChunkArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub docs: &'a0 [u64],
    pub start_doc: usize,
    pub max_docs: usize,
    pub prev_key: &'a1 mut u64,
    pub positions: bool,
    pub nf: usize,
    pub attr_layout: u16,
    pub fdl: &'a2 [u16],
    pub attrs: &'a3 [i64],
    pub nulls: &'a4 [u8],
    pub sum_fdl: &'a5 mut [u64],
    pub out: &'a6 mut Vec<u8>,
}
/// Encodes up to `max_docs` documents starting at `start_doc` into `out`.
/// When `start_doc == 0`, writes the 4-varint run header first.
pub fn encode_spill_docs_chunk(
    EncodeSpillDocsChunkArgs {
        docs,
        start_doc,
        max_docs,
        prev_key,
        positions,
        nf,
        attr_layout,
        fdl,
        attrs,
        nulls,
        sum_fdl,
        out,
    }: EncodeSpillDocsChunkArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> usize {
    out.clear();
    let ndocs = docs.len();
    let nattrs = usize::from(attr_layout & 0xff);
    let intlike = (attr_layout >> 8) as u8;
    if start_doc == 0 {
        put_varint(out, ndocs as u64);
        put_varint(out, u64::from(positions));
        put_varint(out, nf as u64);
        put_varint(out, u64::from(attr_layout));
    }
    let end = ndocs.min(start_doc.saturating_add(max_docs));
    for i in start_doc..end {
        let d = docs[i];
        let k = doc_key(d);
        put_varint(out, k - *prev_key);
        put_varint(out, u64::from(doc_dl(d)));
        for f in 0..nf {
            let dl = fdl[i * nf + f];
            sum_fdl[f] += u64::from(dl);
            put_varint(out, u64::from(dl));
        }
        if attr_layout != 0 {
            let nm = nulls[i];
            let mut present = intlike & !nm;
            put_varint(out, u64::from(nm));
            while present != 0 {
                let col = present.trailing_zeros() as usize;
                put_varint(out, zigzag(attrs[i * nattrs + col]));
                present &= present - 1;
            }
        }
        *prev_key = k;
    }
    end - start_doc
}

/// Encodes the spill header of one term into `out`.
pub(crate) fn encode_spill_term_header(term: &[u8], df: u32, haspos: bool, out: &mut Vec<u8>) {
    out.clear();
    put_varint(out, term.len() as u64);
    out.extend_from_slice(term);
    put_varint(out, u64::from(df));
    put_varint(out, u64::from(haspos));
}

#[derive(Debug)]
pub struct EncodeSpillTermChunkArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub blocks: &'a0 [&'a1 [u8]],
    pub docs: &'a2 [u64],
    pub fdl: &'a3 [u16],
    pub nf: usize,
    pub first_byte: u8,
    pub cursor: &'a4 mut InvTermCursor,
    pub prev_key: &'a5 mut u64,
    pub max_postings: usize,
    pub out: &'a6 mut Vec<u8>,
}
/// Encodes up to `max_postings` postings of a term into `out` for run spilling,
/// updating `prev_key` and returning `(encoded_count, pos_bytes_written)`.
pub fn encode_spill_term_chunk(
    EncodeSpillTermChunkArgs {
        blocks,
        docs,
        fdl,
        nf,
        first_byte,
        cursor,
        prev_key,
        max_postings,
        out,
    }: EncodeSpillTermChunkArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> (usize, u64) {
    out.clear();
    let n = (cursor.left as usize).min(max_postings);
    let mut posbytes = 0u64;
    for _ in 0..n {
        let (ord, tf) = slice_read_posting(blocks, cursor);
        let d = docs[ord as usize];
        let k = doc_key(d);
        put_varint(out, ((k - *prev_key) << 1) | u64::from(tf > 1));
        if tf > 1 {
            out.push(tf);
        }
        put_varint(out, u64::from(posting_dl(first_byte, nf, docs, fdl, ord)));
        if cursor.haspos {
            let at = out.len();
            slice_copy_pos_record(blocks, cursor, out);
            posbytes += (out.len() - at) as u64;
        }
        *prev_key = k;
    }
    cursor.left -= n as u32;
    (n, posbytes)
}

/// Computes `sift_inv_write_fits`.
#[must_use]
pub(crate) const fn write_fits(
    pos_bytes: u64,
    ndocs: u32,
    doc_bytes: usize,
    nterms: u32,
    tlen: usize,
    available: usize,
) -> bool {
    let positions = pos_bytes.saturating_mul(8);
    let docs = (ndocs as u64).saturating_mul((doc_bytes + 12) as u64);
    let dict = (nterms as u64)
        .saturating_mul((core::mem::size_of::<SortTerm>() + INV_DICT_ENTRY_BYTES) as u64)
        .saturating_add(tlen as u64);
    positions
        .saturating_add(docs)
        .saturating_add(dict)
        .saturating_add((16 * INV_BLCKSZ) as u64)
        <= available as u64
}

/// Computes `sift_inv_build_space`.
#[must_use]
pub const fn build_space(fields: i32, nattr_cols: i32) -> usize {
    let slots = 256usize;
    let docs = slots * (8 + (fields as usize) * 2 + (nattr_cols as usize) * 8 + 1);
    let dict = slots * (core::mem::size_of::<InvTerm>() + 16) + INV_BLCKSZ;
    let chunks = INV_POOL_BLOCK + 5 * INV_BLCKSZ;
    docs + dict + chunks
}

/// Computes `sift_inv_spill_space`.
#[must_use]
pub(crate) const fn spill_space(budget: usize, nterms: u32) -> usize {
    let b16 = budget / 16;
    let max_b = if b16 > INV_BLCKSZ { b16 } else { INV_BLCKSZ };
    let io = if max_b < INV_IO_BUF {
        max_b
    } else {
        INV_IO_BUF
    };
    2 * io + (nterms as usize) * 16 + 5 * INV_BLCKSZ
}

/// Computes `maxdf_full` for a segment postings budget and max blob size.
#[must_use]
pub(crate) const fn maxdf_full(seg_postings: u64, blob_max: u64) -> u32 {
    let half = seg_postings / 2;
    let a = if half > INV_MIN_RUN_POSTINGS {
        half
    } else {
        INV_MIN_RUN_POSTINGS
    };
    let b = blob_max / (4 * INV_BLOB_POSTING_BYTES);
    let m1 = if a < b { a } else { b };
    let m2 = if m1 < (i32::MAX as u64) {
        m1
    } else {
        i32::MAX as u64
    };
    if m2 < 1 { 1 } else { m2 as u32 }
}

/// Computes `inv_doc_bytes`.
#[must_use]
pub(crate) const fn doc_bytes(nf: i32, attr_layout: u16) -> usize {
    let nattrs = (attr_layout & 0xff) as usize;
    8 + (nf as usize) * 2 + if attr_layout != 0 { 1 + nattrs * 8 } else { 0 }
}

pub(crate) struct IsFullArgs {
    pub(crate) build_limit: usize,
    pub(crate) fill: usize,
    pub(crate) ndocs: u32,
    pub(crate) maxdocs: u32,
    pub(crate) dbytes: usize,
    pub(crate) nterms: u32,
    pub(crate) maxterms: u32,
    pub(crate) mask: u32,
    pub(crate) tlen: usize,
    pub(crate) tcap: usize,
    pub(crate) nblocks: u64,
    pub(crate) pool_room: u32,
    pub(crate) pool_max: u32,
    pub(crate) run_docs_limit: u32,
    pub(crate) term_full: bool,
    pub(crate) dict_max: u64,
}
/// Evaluates `inv_full` condition.
#[must_use]
pub(crate) const fn is_full(
    IsFullArgs {
        build_limit,
        fill,
        ndocs,
        maxdocs,
        dbytes,
        nterms,
        maxterms,
        mask,
        tlen,
        tcap,
        nblocks,
        pool_room,
        pool_max,
        run_docs_limit,
        term_full,
        dict_max,
    }: IsFullArgs,
) -> bool {
    let mem = (maxdocs as usize) * dbytes
        + (maxterms as usize) * core::mem::size_of::<InvTerm>()
        + ((mask as usize) + 1) * 8
        + tcap
        + (nblocks as usize) * INV_POOL_BLOCK;
    let next_docs = if build_limit != 0 && ndocs == maxdocs {
        (maxdocs as usize) * dbytes
    } else {
        0
    };
    mem + next_docs >= fill
        || nblocks + (pool_room as u64) >= (pool_max as u64)
        || ndocs >= run_docs_limit
        || term_full
        || (tlen as u64) + (nterms as u64) * (INV_DICT_ENTRY_BYTES as u64) >= dict_max / 4
}
