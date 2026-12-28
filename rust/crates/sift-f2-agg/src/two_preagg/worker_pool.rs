//! Safe Rust worker-local reduction hash table (`src/col/f2/agg/two_preagg_par.c`).
//!
//! Replaces `TwoParWorker`, `reduce_key_hash`, `reduce_key_eq`, `worker_reduce_gran`,
//! and `ensure_workers` with safe Rust `HashMap` + `Vec` storage, delegating accumulator merges
//! to the C `sift_agg_acc_combine` callback for exact floating-point/int128 parity.

use std::collections::HashMap;

use crate::key_buf::KeyBuf;

pub(crate) const TWO_PAR_REDUCE_MAX_GROUPS: usize = 512;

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
#[derive(Debug, Default)]
pub struct TwoParWorkerState {
    pub ngroups: usize,
    pub reduced_cells: u64,
    index: HashMap<Box<[u8]>, usize>,
    key: KeyBuf,
    pub valids: Vec<u32>,
    pub raw_keys: Vec<RawTwoKey>,
    pub raw_accs: Vec<RawAggAcc>,
}

impl TwoParWorkerState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.ngroups = 0;
        self.reduced_cells = 0;
        self.index.clear();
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
            if let Some(&g) = self.index.get(self.key.as_slice()) {
                let base = g * naggs;
                for (j, src_acc) in c.accs.iter().enumerate().take(naggs) {
                    combine_acc(j, &mut self.raw_accs[base + j], src_acc);
                }
            } else {
                self.index.insert(self.key.as_slice().into(), self.ngroups);
                self.ngroups += 1;
                self.valids.push(c.valid);
                self.raw_keys.extend_from_slice(&c.keys[..nkeys]);
                self.raw_accs.extend_from_slice(&c.accs[..naggs]);
            }
            self.reduced_cells += 1;
        }
        true
    }
}

#[derive(Debug)]
pub struct ComputeNativeKeysMaskArgs<'a0, 'a1, 'a2> {
    pub has_ext: bool,
    pub month_shifted: bool,
    pub month_iv_pay: i32,
    pub lookup_expand: u32,
    pub month_key_idx: i32,
    pub key_ecol: &'a0 [i32],
    pub ext_kinds: &'a1 [u8],
    pub ext_dims: &'a2 [i32],
}
/// Computes the `native_keys` bitmask (`two_preagg_par.c:native_keys`).
pub fn compute_native_keys_mask(
    ComputeNativeKeysMaskArgs {
        has_ext,
        month_shifted,
        month_iv_pay,
        lookup_expand,
        month_key_idx,
        key_ecol,
        ext_kinds,
        ext_dims,
    }: ComputeNativeKeysMaskArgs<'_, '_, '_>,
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
