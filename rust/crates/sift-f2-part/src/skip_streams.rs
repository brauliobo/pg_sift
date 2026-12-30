//! Pure-Rust skip-index stream accumulators, saturation filtering, distinct
//! hash table helpers, and bitset/exact-set granule payload encoders
//! (`#![forbid(unsafe_code)]`).

use sift_granule::skip::{
    SKIP_DICT_MAX, SKIP_EXACT_MAX, SKIP_GRAN_NONE, SKIP_GRAN_PRESENT, SKIP_NKINDS,
    SKIP_SATURATED_PCT, SKIP_SPAN, SkipIntBitset64, SkipKind,
};

pub const SKIP_HASH_TAB_N: usize = 16384;
pub const SKIP_TRI_TAB_N: usize = 32768;
pub const SKIP_TRI_CANCEL_BYTES: usize = 65536;

#[derive(Clone, Debug)]
pub struct SkipStream {
    pub col: u16,
    pub kind: u8,
    pub is_explicit: bool,
    pub param: u16,
    pub data: Vec<u8>,
    pub plen: Vec<u32>,
    pub flags: Vec<u8>,
}

impl SkipStream {
    pub fn new(ng: usize, col: u16, kind: u8, param: u16) -> Self {
        Self {
            col,
            kind,
            is_explicit: false,
            param,
            data: Vec::new(),
            plen: vec![0u32; ng],
            flags: vec![SKIP_GRAN_NONE; ng],
        }
    }

    pub fn put(&mut self, g: usize, payload: &[u8]) {
        self.flags[g] = SKIP_GRAN_PRESENT;
        self.plen[g] = payload.len() as u32;
        self.data.extend_from_slice(payload);
    }

    pub fn put_unsaturated(&mut self, g: usize, blocks: &[u8]) {
        let mut set = 0u64;
        for chunk in blocks.chunks_exact(8) {
            let w = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            set += u64::from(w.count_ones());
        }
        if set * 100 < (blocks.len() as u64) * 8 * SKIP_SATURATED_PCT {
            self.put(g, blocks);
        }
    }
}

#[derive(Debug)]
pub struct SkipBuilderCore {
    pub ng: usize,
    pub streams: Vec<SkipStream>,
    pub bytes: u64,
    pub explicit_bytes: u64,
    pub tab: Vec<u64>,
    pub tris: Vec<u32>,
    pub tri_tab: Vec<u32>,
    pub sidx: Vec<i32>,
}

impl SkipBuilderCore {
    pub fn stream_of(&mut self, col: usize, kind: SkipKind, param: u16) -> usize {
        let slot = col * (SKIP_NKINDS + 1) + (kind as usize);
        if self.sidx[slot] < 0 {
            let idx = self.streams.len();
            self.streams
                .push(SkipStream::new(self.ng, col as u16, kind as u8, param));
            self.sidx[slot] = idx as i32;
        }
        self.sidx[slot] as usize
    }

    pub fn distinct_hashes_with(
        &mut self,
        n: usize,
        cap: usize,
        mut row_hash: impl FnMut(usize) -> Option<u64>,
    ) -> usize {
        self.tab.fill(0);
        let mut nd = 0usize;
        for r in 0..n {
            let Some(h) = row_hash(r) else {
                continue;
            };
            let mut at = ((h >> 40) as usize) & (SKIP_HASH_TAB_N - 1);
            while self.tab[at] != 0 && self.tab[at] != h {
                at = (at + 1) & (SKIP_HASH_TAB_N - 1);
            }
            if self.tab[at] == 0 {
                self.tab[at] = h;
                nd += 1;
                if nd > cap {
                    return nd;
                }
            }
        }
        nd
    }

    pub fn table_sorted(&self, out: &mut [u64]) -> usize {
        let mut m = 0usize;
        for &v in &self.tab {
            if v != 0 {
                out[m] = v;
                m += 1;
            }
        }
        out[..m].sort_unstable();
        m
    }
}

#[derive(Clone, Debug)]
pub struct SkipCandidate {
    pub col: usize,
    pub kind: SkipKind,
    pub want: Vec<bool>,
    pub weight: u32,
    pub is_explicit: bool,
}

#[derive(Debug)]
pub enum IntGranuleSkip {
    AllNull,
    Bitset64([u8; 16]),
    ExactSet(Vec<u8>),
    NeedsBloom,
}

pub fn build_int_granule_skip(
    n: usize,
    mut value_at: impl FnMut(usize) -> Option<i64>,
) -> IntGranuleSkip {
    let mut min = i64::MAX;
    let mut max = i64::MIN;
    let mut nn = 0usize;
    let mut vals = [0i64; SKIP_EXACT_MAX + 1];
    let mut nd = 0usize;
    let mut few = true;
    for r in 0..n {
        let Some(v) = value_at(r) else {
            continue;
        };
        min = min.min(v);
        max = max.max(v);
        nn += 1;
        if few && !vals[..nd].contains(&v) {
            few = nd < SKIP_EXACT_MAX;
            if few {
                vals[nd] = v;
                nd += 1;
            }
        }
    }
    if nn == 0 {
        return IntGranuleSkip::AllNull;
    }
    if (max as u64).wrapping_sub(min as u64) < SKIP_SPAN {
        let mut bs = SkipIntBitset64 { base: min, bits: 0 };
        for r in 0..n {
            if let Some(v) = value_at(r) {
                bs.bits |= 1u64 << ((v as u64).wrapping_sub(min as u64));
            }
        }
        let mut pay = [0u8; 16];
        pay[0..8].copy_from_slice(&bs.base.to_le_bytes());
        pay[8..16].copy_from_slice(&bs.bits.to_le_bytes());
        return IntGranuleSkip::Bitset64(pay);
    }
    if few {
        vals[..nd].sort_unstable();
        let mut pay = Vec::with_capacity(8 + nd * 8);
        pay.extend_from_slice(&(nd as u32).to_le_bytes());
        pay.extend_from_slice(&[0u8; 4]);
        for &v in &vals[..nd] {
            pay.extend_from_slice(&v.to_le_bytes());
        }
        return IntGranuleSkip::ExactSet(pay);
    }
    IntGranuleSkip::NeedsBloom
}

pub fn encode_dict_bitset_payload(
    dn: usize,
    n: usize,
    mut code_at: impl FnMut(usize) -> Option<usize>,
) -> (u16, Vec<u8>) {
    let nwords = dn.div_ceil(64);
    let mut bits = [0u64; SKIP_DICT_MAX / 64];
    for r in 0..n {
        if let Some(code) = code_at(r) {
            bits[code >> 6] |= 1u64 << (code & 63);
        }
    }
    let mut pay = Vec::with_capacity(nwords * 8);
    for &w in &bits[..nwords] {
        pay.extend_from_slice(&w.to_le_bytes());
    }
    (nwords as u16, pay)
}

pub fn encode_exact_hash_payload(sorted_hashes: &[u64]) -> Vec<u8> {
    let mut pay = Vec::with_capacity(8 + sorted_hashes.len() * 8);
    pay.extend_from_slice(&(sorted_hashes.len() as u32).to_le_bytes());
    pay.extend_from_slice(&[0u8; 4]);
    for &hv in sorted_hashes {
        pay.extend_from_slice(&hv.to_le_bytes());
    }
    pay
}
