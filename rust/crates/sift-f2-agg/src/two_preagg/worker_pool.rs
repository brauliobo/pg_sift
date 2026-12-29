//! Safe Rust worker-local reduction hash table (`src/col/f2/agg/two_preagg_par.c`).
//!
//! Uses an L1-resident open-addressed table backed by a contiguous byte arena so
//! repeated granule reductions and resets perform zero per-group heap allocations,
//! delegating accumulator merges to the C `sift_agg_acc_combine` callback for exact
//! floating-point/int128 parity.

use crate::key_buf::KeyBuf;
use crate::map_preagg::kmap::star_mix64;

pub(crate) const TWO_PAR_REDUCE_MAX_GROUPS: usize = 512;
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
        let w = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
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
    /// Returns `true` if the granule was fully reduced into this worker.
    pub fn reduce_gran<'a>(
        &mut self,
        nkeys: usize,
        naggs: usize,
        nsel: usize,
        all_ok: bool,
        mut cell: impl FnMut(usize, &mut KeyBuf) -> Option<ReducedCell<'a>>,
        mut combine_acc: impl FnMut(usize, &mut RawAggAcc, &RawAggAcc),
    ) -> bool {
        if nsel == 0 || !all_ok || self.ngroups + nsel > TWO_PAR_REDUCE_MAX_GROUPS {
            return false;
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
                            combine_acc(j, &mut self.raw_accs[base + j], src_acc);
                        }
                        break;
                    }
                }
                s = (s + 1) & TWO_PAR_SLOT_MASK;
            }
            self.reduced_cells += 1;
        }
        true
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
                || ((kind == K_MONTH || kind == K_SHIFTED_MONTH)
                    && (!month_shifted || month_iv_pay < 0))
                || (kind == K_DIM
                    && (0..32).contains(&dim)
                    && ((lookup_expand >> (dim as u32)) & 1) == 0)
        };
        if native {
            mask |= 1u32 << (i as u32);
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_buf::KeyPart;
    use std::collections::BTreeMap;
    use std::time::Instant;

    fn make_raw_key(v: i64) -> RawTwoKey {
        let mut r = [0u8; 16];
        r[..8].copy_from_slice(&v.to_le_bytes());
        r
    }

    fn make_raw_acc(sum: i64, cnt: i64) -> RawAggAcc {
        let mut r = [0u8; 32];
        r[..8].copy_from_slice(&sum.to_le_bytes());
        r[8..16].copy_from_slice(&cnt.to_le_bytes());
        r
    }

    fn combine_raw_acc(_idx: usize, dst: &mut RawAggAcc, src: &RawAggAcc) {
        let d0 = i64::from_le_bytes(dst[..8].try_into().unwrap());
        let d1 = i64::from_le_bytes(dst[8..16].try_into().unwrap());
        let s0 = i64::from_le_bytes(src[..8].try_into().unwrap());
        let s1 = i64::from_le_bytes(src[8..16].try_into().unwrap());
        dst[..8].copy_from_slice(&(d0 + s0).to_le_bytes());
        dst[8..16].copy_from_slice(&(d1 + s1).to_le_bytes());
    }

    #[test]
    fn two_par_worker_state_equivalence_and_bench() {
        const NGRANS: usize = 200;
        const CELLS_PER_GRAN: usize = 256;
        const NKEYS: usize = 3;
        const NAGGS: usize = 2;
        const RESET_EVERY: usize = 8;

        let str_pool: Vec<String> = (0..32).map(|i| format!("dim1_val_{i:02}")).collect();

        // Pre-build 200 granules x 256 cells with composite keys (i64, i64, string)
        // mapping into ~128 distinct groups per batch so merges happen heavily.
        struct CellData {
            k0: i64,
            k1: i64,
            s_idx: usize,
            valid: u32,
            keys: [RawTwoKey; NKEYS],
            accs: [RawAggAcc; NAGGS],
        }

        let mut grans: Vec<Vec<CellData>> = Vec::with_capacity(NGRANS);
        for g in 0..NGRANS {
            let mut cells = Vec::with_capacity(CELLS_PER_GRAN);
            for c in 0..CELLS_PER_GRAN {
                let gid = (g * 17 + c * 5) % 128;
                let k0 = (gid % 16) as i64;
                let k1 = (gid / 16) as i64;
                let s_idx = gid % str_pool.len();
                let valid = if gid % 11 == 0 { 0b101 } else { 0b111 };
                let keys = [
                    make_raw_key(k0),
                    make_raw_key(k1),
                    make_raw_key(s_idx as i64),
                ];
                let accs = [
                    make_raw_acc((c as i64) + 1, 1),
                    make_raw_acc(((g + c) as i64) * 3, 2),
                ];
                cells.push(CellData {
                    k0,
                    k1,
                    s_idx,
                    valid,
                    keys,
                    accs,
                });
            }
            grans.push(cells);
        }

        let mut worker = TwoParWorkerState::new();
        let mut ref_map: BTreeMap<Vec<u8>, (u32, [RawTwoKey; NKEYS], [RawAggAcc; NAGGS])> =
            BTreeMap::new();
        let mut ref_kb = KeyBuf::default();
        let mut total_cells = 0u64;

        // 1. Equivalence verification pass against BTreeMap reference across repeated resets.
        for (gi, cells) in grans.iter().enumerate() {
            if gi % RESET_EVERY == 0 {
                if gi > 0 {
                    assert_eq!(worker.ngroups, ref_map.len());
                    let mut got_map: BTreeMap<
                        Vec<u8>,
                        (u32, [RawTwoKey; NKEYS], [RawAggAcc; NAGGS]),
                    > = BTreeMap::new();
                    for g in 0..worker.ngroups {
                        let v = worker.valids[g];
                        let ks: [RawTwoKey; NKEYS] =
                            worker.raw_keys[g * NKEYS..(g + 1) * NKEYS]
                                .try_into()
                                .unwrap();
                        let acs: [RawAggAcc; NAGGS] =
                            worker.raw_accs[g * NAGGS..(g + 1) * NAGGS]
                                .try_into()
                                .unwrap();
                        ref_kb.clear();
                        ref_kb.push(KeyPart::Word(u64::from_le_bytes(
                            ks[0][..8].try_into().unwrap(),
                        )));
                        if (v & 0b010) != 0 {
                            ref_kb.push(KeyPart::Word(u64::from_le_bytes(
                                ks[1][..8].try_into().unwrap(),
                            )));
                        } else {
                            ref_kb.push(KeyPart::Null);
                        }
                        let s_idx = i64::from_le_bytes(ks[2][..8].try_into().unwrap()) as usize;
                        ref_kb.push(KeyPart::Bytes(str_pool[s_idx].as_bytes()));
                        got_map.insert(ref_kb.as_slice().to_vec(), (v, ks, acs));
                    }
                    assert_eq!(got_map, ref_map);
                }
                worker.reset();
                ref_map.clear();
            }

            let ok = worker.reduce_gran(
                NKEYS,
                NAGGS,
                cells.len(),
                true,
                |si, kb| {
                    let cd = &cells[si];
                    kb.push(KeyPart::Word(cd.k0 as u64));
                    if (cd.valid & 0b010) != 0 {
                        kb.push(KeyPart::Word(cd.k1 as u64));
                    } else {
                        kb.push(KeyPart::Null);
                    }
                    kb.push(KeyPart::Bytes(str_pool[cd.s_idx].as_bytes()));
                    Some(ReducedCell {
                        valid: cd.valid,
                        keys: &cd.keys,
                        accs: &cd.accs,
                    })
                },
                combine_raw_acc,
            );
            assert!(ok);

            for cd in cells {
                ref_kb.clear();
                ref_kb.push(KeyPart::Word(cd.k0 as u64));
                if (cd.valid & 0b010) != 0 {
                    ref_kb.push(KeyPart::Word(cd.k1 as u64));
                } else {
                    ref_kb.push(KeyPart::Null);
                }
                ref_kb.push(KeyPart::Bytes(str_pool[cd.s_idx].as_bytes()));
                let key_vec = ref_kb.as_slice().to_vec();
                ref_map
                    .entry(key_vec)
                    .and_modify(|(_, _, accs)| {
                        for j in 0..NAGGS {
                            combine_raw_acc(j, &mut accs[j], &cd.accs[j]);
                        }
                    })
                    .or_insert((cd.valid, cd.keys, cd.accs));
            }
        }
        assert_eq!(worker.ngroups, ref_map.len());

        // 2. Pure benchmark pass for TwoParWorkerState::reduce_gran.
        worker.reset();
        let t0 = Instant::now();
        for (gi, cells) in grans.iter().enumerate() {
            if gi % RESET_EVERY == 0 {
                worker.reset();
            }
            let ok = worker.reduce_gran(
                NKEYS,
                NAGGS,
                cells.len(),
                true,
                |si, kb| {
                    let cd = &cells[si];
                    kb.push(KeyPart::Word(cd.k0 as u64));
                    if (cd.valid & 0b010) != 0 {
                        kb.push(KeyPart::Word(cd.k1 as u64));
                    } else {
                        kb.push(KeyPart::Null);
                    }
                    kb.push(KeyPart::Bytes(str_pool[cd.s_idx].as_bytes()));
                    Some(ReducedCell {
                        valid: cd.valid,
                        keys: &cd.keys,
                        accs: &cd.accs,
                    })
                },
                combine_raw_acc,
            );
            assert!(ok);
            total_cells += cells.len() as u64;
        }
        let elapsed = t0.elapsed();
        let ns_per_cell = elapsed.as_nanos() as f64 / total_cells as f64;
        eprintln!(
            "[bench] TwoParWorkerState::reduce_gran ({NGRANS} grans x {CELLS_PER_GRAN} cells = {total_cells} cells): {:.2} ms ({ns_per_cell:.1} ns/cell)",
            elapsed.as_secs_f64() * 1000.0
        );

        // Overflow check: ngroups + nsel > TWO_PAR_REDUCE_MAX_GROUPS returns false cleanly.
        worker.reset();
        let big_nsel = TWO_PAR_REDUCE_MAX_GROUPS + 1;
        let overflow_ok = worker.reduce_gran(
            1,
            1,
            big_nsel,
            true,
            |_, _| unreachable!("should reject before iterating"),
            combine_raw_acc,
        );
        assert!(!overflow_ok);
        assert_eq!(worker.ngroups, 0);

        // Fill up to TWO_PAR_REDUCE_MAX_GROUPS exactly, then reject 1 more.
        let ks = [make_raw_key(0)];
        let acs = [make_raw_acc(1, 1)];
        let exact_ok = worker.reduce_gran(
            1,
            1,
            TWO_PAR_REDUCE_MAX_GROUPS,
            true,
            |si, kb| {
                kb.push(KeyPart::Word(si as u64));
                Some(ReducedCell {
                    valid: 1,
                    keys: &ks,
                    accs: &acs,
                })
            },
            combine_raw_acc,
        );
        assert!(exact_ok);
        assert_eq!(worker.ngroups, TWO_PAR_REDUCE_MAX_GROUPS);
        let one_more_ok = worker.reduce_gran(
            1,
            1,
            1,
            true,
            |_, _| unreachable!(),
            combine_raw_acc,
        );
        assert!(!one_more_ok);
        assert_eq!(worker.ngroups, TWO_PAR_REDUCE_MAX_GROUPS);
    }
}
