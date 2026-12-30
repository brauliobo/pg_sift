//! Safe Rust worker-local reduction hash table (`src/col/f2/agg/two_preagg_par.c`).
//!
//! Uses an L1-resident open-addressed table backed by a contiguous byte arena so
//! repeated granule reductions and resets perform zero per-group heap allocations,
//! delegating accumulator merges to the C `sift_agg_acc_combine` callback for exact
//! floating-point/int128 parity.

use crate::key_buf::KeyBuf;
use crate::map_preagg::kmap::star_mix64;

pub const TWO_PAR_REDUCE_MAX_GROUPS: usize = 512;
const TWO_PAR_SLOTS: usize = 1024;
const TWO_PAR_SLOT_MASK: usize = TWO_PAR_SLOTS - 1;
const EMPTY_SLOT: u16 = u16::MAX;

#[inline]
fn hash_key_bytes64(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = (bytes.len() as u64).wrapping_mul(K);
    let chunks = bytes.chunks_exact(8);
    let rem = chunks.remainder();
    for chunk in chunks {
        let w = u64::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7]]);
        h = (h.rotate_left(5) ^ w).wrapping_mul(K);
    }
    if !rem.is_empty() {
        let mut tail = 0u64;
        for (i, &b) in rem.iter().enumerate() {
            tail |= u64::from(b) << (i * 8);
        }
        h = (h.rotate_left(5) ^ tail).wrapping_mul(K);
    }
    star_mix64(h)
}

/// Raw 16-byte `TwoKeyValue` bit copy.
pub type RawTwoKey = [u8; 16];
/// Raw 32-byte `AggAcc` bit copy.
pub type RawAggAcc = [u8; 32];

/// One selected cell of a granule: its valid-key mask and borrowed key and accumulator rows.
#[derive(Copy, Clone, Debug)]
pub struct ReducedCell<'a> {
    pub valid: u32,
    pub keys: &'a [RawTwoKey],
    pub accs: &'a [RawAggAcc],
}

/// Per-worker reduction state (`two_preagg_par.c:TwoParWorker`).
#[derive(Debug)]
pub struct TwoParWorkerState {
    pub ngroups: usize,
    pub reduced_cells: u64,
    slots: [u16; TWO_PAR_SLOTS],
    key_hashes: Vec<u64>,
    key_spans: Vec<(u32, u32)>,
    key_arena: Vec<u8>,
    key: KeyBuf,
    pub valids: Vec<u32>,
    pub raw_keys: Vec<RawTwoKey>,
    pub raw_accs: Vec<RawAggAcc>,
}

impl Default for TwoParWorkerState {
    fn default() -> Self {
        Self::new()
    }
}

impl TwoParWorkerState {
    pub fn new() -> Self {
        Self {
            ngroups: 0,
            reduced_cells: 0,
            slots: [EMPTY_SLOT; TWO_PAR_SLOTS],
            key_hashes: Vec::new(),
            key_spans: Vec::new(),
            key_arena: Vec::new(),
            key: KeyBuf::default(),
            valids: Vec::new(),
            raw_keys: Vec::new(),
            raw_accs: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        if self.ngroups > 0 {
            self.slots.fill(EMPTY_SLOT);
        }
        self.ngroups = 0;
        self.reduced_cells = 0;
        self.key_hashes.clear();
        self.key_spans.clear();
        self.key_arena.clear();
        self.valids.clear();
        self.raw_keys.clear();
        self.raw_accs.clear();
    }

    /// Reduces one granule's selected cells into this worker's table.
    /// `cell(si, key)` writes the group key of the `si`-th selected cell into the empty `key` and returns its rows;
    /// `combine_acc(agg_idx, dst_acc, src_acc)` merges one accumulator in-place.
    /// Returns `true` if the granule was fully reduced into this worker. After an error this worker's groups
    /// hold part of the granule and must not be used.
    pub fn reduce_gran<'a, E>(
        &mut self,
        nkeys: usize,
        naggs: usize,
        nsel: usize,
        all_ok: bool,
        mut cell: impl FnMut(usize, &mut KeyBuf) -> Option<ReducedCell<'a>>,
        mut combine_acc: impl FnMut(usize, &mut RawAggAcc, &RawAggAcc) -> Result<(), E>,
    ) -> Result<bool, E> {
        if nsel == 0 || !all_ok || self.ngroups + nsel > TWO_PAR_REDUCE_MAX_GROUPS {
            return Ok(false);
        }
        for si in 0..nsel {
            self.key.clear();
            let Some(c) = cell(si, &mut self.key) else {
                continue;
            };
            let kb = self.key.as_slice();
            let h = hash_key_bytes64(kb);
            let mut s = (h as usize) & TWO_PAR_SLOT_MASK;
            loop {
                let slot = self.slots[s];
                if slot == EMPTY_SLOT {
                    let g = self.ngroups;
                    self.slots[s] = g as u16;
                    let off = self.key_arena.len() as u32;
                    let len = kb.len() as u32;
                    self.key_arena.extend_from_slice(kb);
                    self.key_hashes.push(h);
                    self.key_spans.push((off, len));
                    self.ngroups = g + 1;
                    self.valids.push(c.valid);
                    self.raw_keys.extend_from_slice(&c.keys[..nkeys]);
                    self.raw_accs.extend_from_slice(&c.accs[..naggs]);
                    break;
                }
                let g = usize::from(slot);
                if self.key_hashes[g] == h {
                    let (off, len) = self.key_spans[g];
                    let start = off as usize;
                    if &self.key_arena[start..start + len as usize] == kb {
                        let base = g * naggs;
                        for (j, src_acc) in c.accs.iter().enumerate().take(naggs) {
                            combine_acc(j, &mut self.raw_accs[base + j], src_acc)?;
                        }
                        break;
                    }
                }
                s = (s + 1) & TWO_PAR_SLOT_MASK;
            }
            self.reduced_cells += 1;
        }
        Ok(true)
    }
}

/// Computes the `native_keys` bitmask (`two_preagg_par.c:native_keys`).
pub fn compute_native_keys_mask(
    has_ext: bool,
    month_shifted: bool,
    month_iv_pay: i32,
    lookup_expand: u32,
    month_key_idx: i32,
    key_ecol: &[i32],
    ext_kinds: &[u8],
    ext_dims: &[i32],
) -> u32 {
    // Must match `SiftTwoKeyKind` in `src/agg/two/ffi.h`:
    // STWO_KEY_NONE=0, STWO_KEY_ELEM=1, STWO_KEY_RDIM_PAY=2, STWO_KEY_MONTH=3,
    // STWO_KEY_SHIFTED_MONTH=4, STWO_KEY_ATTR=5, STWO_KEY_DIM=6, STWO_KEY_JEXPR=7,
    // STWO_KEY_DERIVE=8, STWO_KEY_CONST=9, STWO_KEY_SPINE=10.
    const K_ELEM: u8 = 1;
    const K_MONTH: u8 = 3;
    const K_SHIFTED_MONTH: u8 = 4;
    const K_ATTR: u8 = 5;
    const K_DIM: u8 = 6;
    const K_CONST: u8 = 9;

    let n = key_ecol.len().min(32);
    let mut mask = 0u32;
    for (i, &ecol) in key_ecol.iter().enumerate().take(n) {
        let native = if !has_ext {
            ecol >= 0 || (i as i32) == month_key_idx
        } else {
            let kind = ext_kinds.get(i).copied().unwrap_or(255);
            let dim = ext_dims.get(i).copied().unwrap_or(-1);
            kind == K_ELEM
                || kind == K_ATTR
                || kind == K_CONST
                || ((kind == K_MONTH || kind == K_SHIFTED_MONTH) && (!month_shifted || month_iv_pay < 0))
                || (kind == K_DIM && (0..32).contains(&dim) && ((lookup_expand >> (dim as u32)) & 1) == 0)
        };
        if native {
            mask |= 1u32 << (i as u32);
        }
    }
    mask
}
