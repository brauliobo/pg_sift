//! Format 2.1 (`FST1`) streaming minimal acyclic Finite-State Transducer builder,
//! wire-compatible reader, exact lookup, prefix DFS, parametric UTF-8 Levenshtein
//! automaton (`SQ_FUZZY`), and 256-state bitset Thompson NFA (`SQ_WILDCARD`, `SQ_REGEX`).
//!
//! Matches `src/bm25/dict/{fst.h,fst_int.h,fst.c,fst_nfa.c}` byte-for-byte.

use sift_abi::varint::put_varint;
use sift_host::{Host, SiftError};

use crate::SIFT_MAX_TERM_BYTES;
use crate::dict::nfa::{Nfa, NfaBits};
use crate::stream::StreamReader;
use crate::varint::{fnv1a_64, get_varint64_n};

pub const SIFT_FST_MAGIC: u32 = 0x4653_5431; // "FST1"
pub const SIFT_FST_VERSION: u32 = 1;
pub const SIFT_FST_HEADER_SIZE: usize = 16;

const FST_FLAG_FINAL: u8 = 0x01;
const FST_FLAG_FOUT: u8 = 0x02;
const FST_FLAG_ONE_ARC: u8 = 0x04;
const FST_ARC_OUT: u8 = 0x01;

const FST_REG_BITS: usize = 11;
const FST_REG_SIZE: usize = 1 << FST_REG_BITS;
const FST_REG_MASK: usize = FST_REG_SIZE - 1;
const FST_REG_BUF_MAX: usize = 64 * 1024;
const FST_MAX_DEPTH: usize = SIFT_MAX_TERM_BYTES + 1;

/// 16-byte `SiftFstHeader` preceding the FST payload in Format 2.1+ segments.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FstHeader {
    pub magic: u32,
    pub version: u32,
    pub fst_bytes: u64,
}

impl FstHeader {
    pub fn to_le_bytes(self) -> [u8; SIFT_FST_HEADER_SIZE] {
        let mut out = [0u8; SIFT_FST_HEADER_SIZE];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..8].copy_from_slice(&self.version.to_le_bytes());
        out[8..16].copy_from_slice(&self.fst_bytes.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; SIFT_FST_HEADER_SIZE]) -> Self {
        Self {
            magic: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            version: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
            fst_bytes: u64::from_le_bytes([
                src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
            ]),
        }
    }
}

#[derive(Clone, Debug)]
struct BuildArc {
    label: u8,
    target: u64,
    out: u64,
}

#[derive(Clone, Debug, Default)]
struct BuildNode {
    is_final: bool,
    final_out: u64,
    arcs: Vec<BuildArc>,
}

impl BuildNode {
    fn reset(&mut self) {
        self.is_final = false;
        self.final_out = 0;
        self.arcs.clear();
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct RegSlot {
    hash: u64,
    off: u64,
    canon_off: usize,
    canon_len: usize,
    epoch: u32,
}

/// Streaming Daciuk minimal acyclic FST builder (`SiftFstBuilder`).
///
/// Keys must arrive in strictly ascending byte order.
#[derive(Debug)]
pub struct FstBuilder {
    payload: Vec<u8>,
    written_offset: u64,
    frontier: Vec<BuildNode>,
    prev: Vec<u8>,
    has_terms: bool,
    reg: Vec<RegSlot>,
    reg_buf: Vec<u8>,
    reg_epoch: u32,
}

impl Default for FstBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl FstBuilder {
    pub fn new() -> Self {
        Self {
            payload: Vec::new(),
            written_offset: 0,
            frontier: (0..=FST_MAX_DEPTH).map(|_| BuildNode::default()).collect(),
            prev: Vec::new(),
            has_terms: false,
            reg: vec![RegSlot::default(); FST_REG_SIZE],
            reg_buf: Vec::with_capacity(8 * 1024),
            reg_epoch: 1,
        }
    }

    /// Total payload bytes emitted so far (streamed + buffered).
    #[inline]
    pub fn written_bytes(&self) -> u64 {
        self.written_offset + (self.payload.len() as u64)
    }

    /// Estimated total bytes including 16-byte `FstHeader` and 8-byte `root_off` trailer.
    pub fn estimated_bytes(&self) -> u64 {
        (SIFT_FST_HEADER_SIZE as u64) + self.written_bytes() + 8
    }

    /// Takes currently buffered payload bytes and advances `written_offset` for streaming sinks.
    pub fn take_chunk(&mut self) -> Vec<u8> {
        self.written_offset += self.payload.len() as u64;
        std::mem::take(&mut self.payload)
    }

    /// Returns buffered payload slice length.
    #[inline]
    pub fn buffered_len(&self) -> usize {
        self.payload.len()
    }

    fn compile_node<F: Fn(&[u8]) -> u64>(&mut self, depth: usize, hash_fn: Option<&F>) -> u64 {
        let mut canon = Vec::with_capacity(16 + self.frontier[depth].arcs.len() * 24);
        {
            let nd = &self.frontier[depth];
            let flags = (if nd.is_final { FST_FLAG_FINAL } else { 0 })
                | (if nd.final_out != 0 { FST_FLAG_FOUT } else { 0 });
            canon.push(flags);
            if nd.final_out != 0 {
                put_varint(&mut canon, nd.final_out);
            }
            put_varint(&mut canon, nd.arcs.len() as u64);
            for arc in &nd.arcs {
                canon.push(arc.label);
                put_varint(&mut canon, arc.target);
                put_varint(&mut canon, arc.out);
            }
        }
        let h = if let Some(hf) = hash_fn {
            hf(&canon)
        } else {
            let h_raw = fnv1a_64(&canon);
            if h_raw == 0 { 1 } else { h_raw }
        };
        let slot_idx = (h as usize) & FST_REG_MASK;
        let slot = self.reg[slot_idx];
        if slot.epoch == self.reg_epoch
            && slot.hash == h
            && slot.canon_len == canon.len()
            && self.reg_buf[slot.canon_off..slot.canon_off + slot.canon_len] == canon[..]
        {
            self.frontier[depth].reset();
            return slot.off;
        }

        let off = self.written_bytes();
        if canon.len() <= FST_REG_BUF_MAX {
            if self.reg_buf.len() + canon.len() > FST_REG_BUF_MAX {
                self.reg_buf.clear();
                self.reg_epoch = self.reg_epoch.wrapping_add(1);
                if self.reg_epoch == 0 {
                    for s in &mut self.reg {
                        s.epoch = 0;
                    }
                    self.reg_epoch = 1;
                }
            }
            let canon_off = self.reg_buf.len();
            self.reg_buf.extend_from_slice(&canon);
            self.reg[slot_idx] = RegSlot {
                hash: h,
                off,
                canon_off,
                canon_len: canon.len(),
                epoch: self.reg_epoch,
            };
        }

        {
            let nd = &self.frontier[depth];
            let flags = (if nd.is_final { FST_FLAG_FINAL } else { 0 })
                | (if nd.final_out != 0 { FST_FLAG_FOUT } else { 0 })
                | (if nd.arcs.len() == 1 {
                    FST_FLAG_ONE_ARC
                } else {
                    0
                });
            self.payload.push(flags);
            if nd.final_out != 0 {
                put_varint(&mut self.payload, nd.final_out);
            }
            if nd.arcs.len() != 1 {
                put_varint(&mut self.payload, nd.arcs.len() as u64);
            }
            for arc in &nd.arcs {
                let delta = off - arc.target;
                self.payload.push(arc.label);
                self.payload
                    .push(if arc.out != 0 { FST_ARC_OUT } else { 0 });
                put_varint(&mut self.payload, delta);
                if arc.out != 0 {
                    put_varint(&mut self.payload, arc.out);
                }
            }
        }
        self.frontier[depth].reset();
        off
    }

    /// Inserts `(term, val)` in strictly ascending byte order.
    pub fn add(&mut self, term: &[u8], val: u64) -> Result<(), SiftError> {
        self.add_with_hash::<fn(&[u8]) -> u64>(term, val, None)
    }

    /// Inserts `(term, val)` with an optional custom suffix-registry hash function (for tests).
    pub fn add_with_hash<F: Fn(&[u8]) -> u64>(
        &mut self,
        term: &[u8],
        val: u64,
        hash_fn: Option<&F>,
    ) -> Result<(), SiftError> {
        if term.is_empty() || term.len() > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::InvalidParam {
                msg: format!("FST term length {} out of bounds", term.len()),
            });
        }
        let mut lcp = 0usize;
        if self.has_terms {
            if term <= self.prev.as_slice() {
                return Err(SiftError::Invariant {
                    msg: "FST terms must arrive in strictly ascending byte order".to_owned(),
                });
            }
            while lcp < self.prev.len() && lcp < term.len() && self.prev[lcp] == term[lcp] {
                lcp += 1;
            }
            for i in (lcp + 1..=self.prev.len()).rev() {
                let addr = self.compile_node(i, hash_fn);
                if let Some(last) = self.frontier[i - 1].arcs.last_mut() {
                    last.target = addr;
                }
            }
        }
        for (i, &b) in term.iter().enumerate().skip(lcp) {
            self.frontier[i + 1].reset();
            self.frontier[i].arcs.push(BuildArc {
                label: b,
                target: 0,
                out: 0,
            });
        }
        self.frontier[term.len()].is_final = true;

        let mut rem = val;
        for i in 0..lcp {
            let push = {
                let Some(arc) = self.frontier[i].arcs.last_mut() else {
                    break;
                };
                let common = arc.out.min(rem);
                let push = arc.out - common;
                arc.out = common;
                rem -= common;
                push
            };
            if push > 0 {
                let child = &mut self.frontier[i + 1];
                for ca in &mut child.arcs {
                    ca.out += push;
                }
                if child.is_final {
                    child.final_out += push;
                }
            }
        }
        if lcp == term.len() {
            self.frontier[term.len()].final_out = rem;
        } else if let Some(last) = self.frontier[lcp].arcs.last_mut() {
            last.out = rem;
        }
        self.prev.clear();
        self.prev.extend_from_slice(term);
        self.has_terms = true;
        Ok(())
    }

    /// Seals remaining frontier states and appends the 8-byte `root_off` trailer to `payload`.
    pub fn seal_with_hash<F: Fn(&[u8]) -> u64>(&mut self, hash_fn: Option<&F>) {
        let root_off = if self.has_terms {
            for i in (1..=self.prev.len()).rev() {
                let addr = self.compile_node(i, hash_fn);
                if let Some(last) = self.frontier[i - 1].arcs.last_mut() {
                    last.target = addr;
                }
            }
            self.compile_node(0, hash_fn)
        } else {
            u64::MAX
        };
        self.payload.extend_from_slice(&root_off.to_le_bytes());
    }

    /// Seals the FST and returns the raw FST payload (ending with the 8-byte `root_off`).
    pub fn finish_payload(mut self) -> Vec<u8> {
        self.seal_with_hash::<fn(&[u8]) -> u64>(None);
        self.payload
    }

    /// Seals the FST and returns `(FstHeader, payload)`.
    pub fn finish(self) -> (FstHeader, Vec<u8>) {
        let payload = self.finish_payload();
        let hdr = FstHeader {
            magic: SIFT_FST_MAGIC,
            version: SIFT_FST_VERSION,
            fst_bytes: payload.len() as u64,
        };
        (hdr, payload)
    }
}

#[derive(Copy, Clone, Debug)]
struct StateHdr {
    is_final: bool,
    final_out: u64,
    narcs: u32,
    arcs_off: usize,
}

/// Zero-copy borrowed `FST1` reader over an in-memory slice (`SiftFst`).
#[derive(Copy, Clone, Debug)]
pub struct FstView<'a> {
    body: &'a [u8],
    root_off: u64,
}

impl<'a> FstView<'a> {
    /// Opens and validates an FST from raw payload bytes (including trailing 8-byte `root_off`).
    pub fn open_slice(data: &'a [u8]) -> Result<Self, SiftError> {
        if data.len() < 8 {
            return Err(SiftError::CorruptIndex {
                msg: format!("sift FST payload is truncated ({} bytes)", data.len()),
                detail: String::new(),
            });
        }
        let body_len = data.len() - 8;
        let root_off = u64::from_le_bytes([
            data[body_len],
            data[body_len + 1],
            data[body_len + 2],
            data[body_len + 3],
            data[body_len + 4],
            data[body_len + 5],
            data[body_len + 6],
            data[body_len + 7],
        ]);
        if root_off != u64::MAX && root_off >= body_len as u64 {
            return Err(SiftError::CorruptIndex {
                msg: format!("sift FST root offset {root_off} exceeds payload {body_len}"),
                detail: String::new(),
            });
        }
        Ok(Self {
            body: &data[..body_len],
            root_off,
        })
    }

    /// Constructs a view from already-validated `(body, root_off)` components.
    #[inline]
    pub const fn from_parts(body: &'a [u8], root_off: u64) -> Self {
        Self { body, root_off }
    }

    #[inline]
    pub const fn body_len(&self) -> usize {
        self.body.len()
    }

    #[inline]
    pub const fn root_off(&self) -> u64 {
        self.root_off
    }

    fn read_state(&self, off: u64) -> Option<StateHdr> {
        if off >= self.body.len() as u64 {
            return None;
        }
        let mut pos = off as usize;
        let body = self.body;
        let flags = body[pos];
        pos += 1;
        let is_final = (flags & FST_FLAG_FINAL) != 0;
        let final_out = if (flags & FST_FLAG_FOUT) != 0 {
            let (v, used) = get_varint64_n(&body[pos..])?;
            pos += used;
            v
        } else {
            0
        };
        let narcs = if (flags & FST_FLAG_ONE_ARC) != 0 {
            1
        } else {
            let (v, used) = get_varint64_n(&body[pos..])?;
            if v > 256 {
                return None;
            }
            pos += used;
            v as u32
        };
        Some(StateHdr {
            is_final,
            final_out,
            narcs,
            arcs_off: pos,
        })
    }

    fn next_arc(&self, state_off: u64, pos: usize) -> Option<(u8, u64, u64, usize)> {
        let body = self.body;
        if body.len().saturating_sub(pos) < 2 {
            return None;
        }
        let label = body[pos];
        let af = body[pos + 1];
        let mut p = pos + 2;
        let (delta, used) = get_varint64_n(&body[p..])?;
        if delta == 0 || delta > state_off {
            return None;
        }
        p += used;
        let target = state_off - delta;
        let out = if (af & FST_ARC_OUT) != 0 {
            let (v, u2) = get_varint64_n(&body[p..])?;
            p += u2;
            v
        } else {
            0
        };
        Some((label, target, out, p))
    }

    fn follow_prefix(&self, start_off: u64, pfx: &[u8]) -> Option<(u64, u64)> {
        let mut off = start_off;
        let mut acc = 0u64;
        for &b in pfx {
            let st = self.read_state(off)?;
            let mut p = st.arcs_off;
            let mut found = false;
            for _ in 0..st.narcs {
                let (lbl, tgt, out, next_p) = self.next_arc(off, p)?;
                p = next_p;
                if lbl == b {
                    off = tgt;
                    acc += out;
                    found = true;
                    break;
                }
                if lbl > b {
                    return None;
                }
            }
            if !found {
                return None;
            }
        }
        Some((off, acc))
    }

    /// Exact term lookup (`sift_fst_lookup`).
    pub fn lookup(&self, term: &[u8]) -> Option<u64> {
        if self.root_off == u64::MAX {
            return None;
        }
        let (off, acc) = self.follow_prefix(self.root_off, term)?;
        let st = self.read_state(off)?;
        if !st.is_final {
            return None;
        }
        Some(acc + st.final_out)
    }

    fn walk_arcs(
        &self,
        off: u64,
        skip_ctrl: bool,
        em: &mut FstEmit<'_>,
        on_final: impl FnOnce(u64, &mut FstEmit<'_>),
        mut on_arc: impl FnMut(u8, u64, u64, &mut FstEmit<'_>),
    ) {
        let Some(st) = self.read_state(off) else {
            return;
        };
        if st.is_final {
            on_final(st.final_out, em);
        }
        let mut p = st.arcs_off;
        for _ in 0..st.narcs {
            if em.stop {
                return;
            }
            let Some((lbl, tgt, out, next_p)) = self.next_arc(off, p) else {
                return;
            };
            p = next_p;
            if skip_ctrl && lbl < b' ' {
                continue;
            }
            on_arc(lbl, tgt, out, em);
        }
    }

    fn dfs_all(&self, off: u64, acc: u64, skip_ctrl: bool, em: &mut FstEmit<'_>) {
        if em.stop {
            return;
        }
        self.walk_arcs(
            off,
            skip_ctrl,
            em,
            |final_out, em| em.emit(acc + final_out),
            |_lbl, tgt, out, em| self.dfs_all(tgt, acc + out, false, em),
        );
    }

    /// Visits distinct block IDs in ascending order matching `prefix` (optional `field` byte).
    pub fn scan_prefix(&self, prefix: &[u8], field: Option<u8>, cb: &mut dyn FnMut(u64) -> bool) {
        if self.root_off == u64::MAX {
            return;
        }
        let mut off = self.root_off;
        let mut acc = 0u64;
        if let Some(fb) = field {
            let Some((no, na)) = self.follow_prefix(off, &[fb]) else {
                return;
            };
            off = no;
            acc += na;
        }
        let mut em = FstEmit::new(cb);
        if prefix.is_empty() {
            self.dfs_all(off, acc, true, &mut em);
        } else if let Some((no, na)) = self.follow_prefix(off, prefix) {
            self.dfs_all(no, acc + na, false, &mut em);
        }
    }

    /// Visits distinct block IDs matching fuzzy `(head, tail_codepoints, max_edits)` via the
    /// parametric UTF-8 Levenshtein automaton (`fst_dfs_lev`).
    pub fn scan_fuzzy_u32(
        &self,
        head: &[u8],
        tail: &[u32],
        max_edits: u8,
        field: Option<u8>,
        cb: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        if self.root_off == u64::MAX {
            return true;
        }
        if tail.len() > SIFT_MAX_TERM_BYTES {
            return false;
        }
        let mut off = self.root_off;
        let mut acc = 0u64;
        if let Some(fb) = field {
            let Some((no, na)) = self.follow_prefix(off, &[fb]) else {
                return true;
            };
            off = no;
            acc += na;
        }
        if !head.is_empty() {
            let Some((no, na)) = self.follow_prefix(off, head) else {
                return true;
            };
            off = no;
            acc += na;
        }
        let mut row = [0u8; SIFT_MAX_TERM_BYTES + 2];
        for (j, slot) in row.iter_mut().enumerate().take(tail.len() + 1) {
            *slot = j.min(usize::from(max_edits) + 1) as u8;
        }
        let mut em = FstEmit::new(cb);
        self.dfs_lev(
            off,
            acc,
            &row[..=tail.len()],
            tail,
            max_edits,
            0,
            0,
            0,
            &mut em,
        );
        true
    }

    /// Visits distinct block IDs matching fuzzy `(head, tail_chars, max_edits)`.
    pub fn scan_fuzzy(
        &self,
        head: &[u8],
        tail: &[char],
        max_edits: u8,
        field: Option<u8>,
        cb: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        let mut u32_tail = [0u32; SIFT_MAX_TERM_BYTES];
        if tail.len() > SIFT_MAX_TERM_BYTES {
            return false;
        }
        for (dst, &ch) in u32_tail.iter_mut().zip(tail.iter()) {
            *dst = ch as u32;
        }
        self.scan_fuzzy_u32(head, &u32_tail[..tail.len()], max_edits, field, cb)
    }

    #[allow(clippy::too_many_arguments)]
    fn dfs_lev(
        &self,
        off: u64,
        acc: u64,
        prev_row: &[u8],
        qw: &[u32],
        k: u8,
        mb_packed: u32,
        mblen: usize,
        mbneed: usize,
        em: &mut FstEmit<'_>,
    ) {
        if em.stop {
            return;
        }
        let Some(st) = self.read_state(off) else {
            return;
        };
        if mblen == 0 && st.is_final && prev_row[qw.len()] <= k {
            em.emit(acc + st.final_out);
        }
        let mut p = st.arcs_off;
        for _ in 0..st.narcs {
            if em.stop {
                return;
            }
            let Some((lbl, tgt, out, next_p)) = self.next_arc(off, p) else {
                return;
            };
            p = next_p;
            let (next_mb, need) = if mblen == 0 {
                let nd = utf8_lead_len(lbl);
                let nm = u32::from(lbl);
                if nd > 1 {
                    self.dfs_lev(tgt, acc + out, prev_row, qw, k, nm, 1, nd, em);
                    continue;
                }
                (nm, nd)
            } else {
                let nm = mb_packed | (u32::from(lbl) << (mblen * 8));
                if mblen + 1 < mbneed {
                    self.dfs_lev(tgt, acc + out, prev_row, qw, k, nm, mblen + 1, mbneed, em);
                    continue;
                }
                (nm, mbneed)
            };
            let mb = next_mb.to_le_bytes();
            let ch = utf8_decode_u32(&mb[..need]);
            let big = k + 1;
            let mut row = [0u8; SIFT_MAX_TERM_BYTES + 2];
            row[0] = (prev_row[0] + 1).min(big);
            let mut best = row[0];
            for j in 1..=qw.len() {
                let cost = u8::from(ch != qw[j - 1]);
                let v = (prev_row[j - 1] + cost)
                    .min(prev_row[j] + 1)
                    .min(row[j - 1] + 1)
                    .min(big);
                row[j] = v;
                if v < best {
                    best = v;
                }
            }
            if best <= k {
                self.dfs_lev(tgt, acc + out, &row[..=qw.len()], qw, k, 0, 0, 0, em);
            }
        }
    }

    /// Visits distinct block IDs matching a wildcard pattern (`*`, `?`, `\c`).
    pub fn scan_wildcard(
        &self,
        pat: &[u8],
        field: Option<u8>,
        cb: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        let Some(nfa) = Nfa::compile_wildcard(pat) else {
            return false;
        };
        self.scan_nfa(&nfa, field, cb)
    }

    /// Visits distinct block IDs matching a regex pattern using the 256-state Thompson NFA.
    /// Returns `false` if the regex uses features outside the NFA subset so the caller
    /// can fall back to a dictionary scan.
    pub fn scan_regex(
        &self,
        pat: &[u8],
        field: Option<u8>,
        cb: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        let Some(nfa) = Nfa::compile_regex(pat) else {
            return false;
        };
        self.scan_nfa(&nfa, field, cb)
    }

    fn scan_nfa(&self, nfa: &Nfa, field: Option<u8>, cb: &mut dyn FnMut(u64) -> bool) -> bool {
        if self.root_off == u64::MAX {
            return true;
        }
        let mut off = self.root_off;
        let mut acc = 0u64;
        if let Some(fb) = field {
            let Some((no, na)) = self.follow_prefix(off, &[fb]) else {
                return true;
            };
            off = no;
            acc += na;
        }
        let mut init = NfaBits::default();
        init.set(nfa.start);
        nfa.eps_closure(&mut init);
        let mut em = FstEmit::new(cb);
        self.dfs_nfa(off, acc, nfa, &init, true, &mut em);
        true
    }

    fn dfs_nfa(
        &self,
        off: u64,
        acc: u64,
        nfa: &Nfa,
        cur: &NfaBits,
        skip_ctrl: bool,
        em: &mut FstEmit<'_>,
    ) {
        if em.stop || cur.is_empty() {
            return;
        }
        self.walk_arcs(
            off,
            skip_ctrl,
            em,
            |final_out, em| {
                if cur.has(nfa.accept) {
                    em.emit(acc + final_out);
                }
            },
            |lbl, tgt, out, em| {
                let next = nfa.step(cur, lbl);
                if !next.is_empty() {
                    self.dfs_nfa(tgt, acc + out, nfa, &next, false, em);
                }
            },
        );
    }
}

/// Read-only `FST1` automaton over an owned payload buffer (`SiftFst`).
#[derive(Clone, Debug)]
pub struct Fst {
    data: Vec<u8>,
    body_len: usize,
    root_off: u64,
}

impl Fst {
    /// Opens an FST from raw payload bytes (without the 16-byte `FstHeader`).
    pub fn open_mem(data: Vec<u8>) -> Result<Self, SiftError> {
        let view = FstView::open_slice(&data)?;
        let body_len = view.body_len();
        let root_off = view.root_off();
        Ok(Self {
            data,
            body_len,
            root_off,
        })
    }

    /// Opens an FST directly from a [`StreamReader`].
    pub fn open_stream<H: Host>(
        sr: &mut StreamReader<'_, H>,
        off: u64,
        len: usize,
    ) -> Result<Self, SiftError> {
        let buf = sr.read_vec(off, len)?;
        Self::open_mem(buf)
    }

    #[inline]
    pub fn as_view(&self) -> FstView<'_> {
        FstView::from_parts(&self.data[..self.body_len], self.root_off)
    }

    pub fn payload_len(&self) -> usize {
        self.data.len()
    }

    /// Exact term lookup (`sift_fst_lookup`).
    pub fn lookup(&self, term: &[u8]) -> Option<u64> {
        self.as_view().lookup(term)
    }

    /// Visits distinct block IDs in ascending order matching `prefix` (optional `field` byte).
    pub fn scan_prefix(&self, prefix: &[u8], field: Option<u8>, cb: &mut dyn FnMut(u64) -> bool) {
        self.as_view().scan_prefix(prefix, field, cb);
    }

    /// Visits distinct block IDs matching fuzzy `(head, tail_chars, max_edits)`.
    pub fn scan_fuzzy(
        &self,
        head: &[u8],
        tail: &[char],
        max_edits: u8,
        field: Option<u8>,
        cb: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        self.as_view().scan_fuzzy(head, tail, max_edits, field, cb)
    }

    /// Visits distinct block IDs matching a wildcard pattern (`*`, `?`, `\c`).
    pub fn scan_wildcard(
        &self,
        pat: &[u8],
        field: Option<u8>,
        cb: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        self.as_view().scan_wildcard(pat, field, cb)
    }

    /// Visits distinct block IDs matching a regex pattern using the 256-state Thompson NFA.
    pub fn scan_regex(
        &self,
        pat: &[u8],
        field: Option<u8>,
        cb: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        self.as_view().scan_regex(pat, field, cb)
    }
}

struct FstEmit<'a> {
    cb: &'a mut dyn FnMut(u64) -> bool,
    last_blk: u64,
    stop: bool,
}

impl<'a> FstEmit<'a> {
    fn new(cb: &'a mut dyn FnMut(u64) -> bool) -> Self {
        Self {
            cb,
            last_blk: u64::MAX,
            stop: false,
        }
    }

    fn emit(&mut self, blk: u64) {
        if self.stop || blk == self.last_blk {
            return;
        }
        self.last_blk = blk;
        if !(self.cb)(blk) {
            self.stop = true;
        }
    }
}

#[inline]
const fn utf8_lead_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if (b & 0xE0) == 0xC0 {
        2
    } else if (b & 0xF0) == 0xE0 {
        3
    } else if (b & 0xF8) == 0xF0 {
        4
    } else {
        1
    }
}

#[inline]
fn utf8_decode_u32(buf: &[u8]) -> u32 {
    match buf.len() {
        1 => u32::from(buf[0]),
        2 => (u32::from(buf[0] & 0x1F) << 6) | u32::from(buf[1] & 0x3F),
        3 => {
            (u32::from(buf[0] & 0x0F) << 12)
                | (u32::from(buf[1] & 0x3F) << 6)
                | u32::from(buf[2] & 0x3F)
        }
        4 => {
            (u32::from(buf[0] & 0x07) << 18)
                | (u32::from(buf[1] & 0x3F) << 12)
                | (u32::from(buf[2] & 0x3F) << 6)
                | u32::from(buf[3] & 0x3F)
        }
        _ => 0,
    }
}
