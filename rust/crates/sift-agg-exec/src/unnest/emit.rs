//! Safe unnest pair-emission, stack-machine arithmetic, derive-slot dependency graph,
//! and cell-mask helpers (`#![forbid(unsafe_code)]`).
//!
//! Replaces stateful/algorithmic C logic in `src/agg/unnest/pairs_host.c`.

use sift_vec::VEC_WORDS;
use sift_vec::float_ord::{NanFoldTable, NanOp, f8_add};

/// Arithmetic bytecode tokens matching `agg/plan/ffi.h`.
pub const ARITH_COL: u8 = 0x10;
pub const ARITH_CONST: u8 = 0x20;
pub const ARITH_ADD: u8 = 0x30;
pub(crate) const ARITH_SUB: u8 = 0x31;
pub(crate) const ARITH_MAX_STACK: usize = 8;

/// Float8 arithmetic error kinds matching PostgreSQL `float8_pl`/`float8_mi`/`float8_mul`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArithErr {
    Overflow,
    Underflow,
}

#[derive(Debug)]
pub struct EvalArithPairsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9, 'a10, 'a11> {
    pub m: usize,
    pub obs_mask: &'a0 [u64],
    pub cval: &'a1 [i64],
    pub kconst: f64,
    pub in_f64: &'a2 [bool],
    pub in_all_valid: &'a3 [bool],
    pub in_valid: &'a4 [Option<&'a5 [u64]>],
    pub in_f64_data: &'a6 [Option<&'a7 [f64]>],
    pub in_i64_data: &'a8 [Option<&'a9 [i64]>],
    pub out_data: &'a10 mut [f64],
    pub out_valid: &'a11 mut [u64],
}
/// Evaluates `SVD_ARITH` stack-machine bytecode over `m` active rows of typed input columns.
pub fn eval_arith_pairs(
    EvalArithPairsArgs {
        m,
        obs_mask,
        cval,
        kconst,
        in_f64,
        in_all_valid,
        in_valid,
        in_f64_data,
        in_i64_data,
        out_data,
        out_valid,
    }: EvalArithPairsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), ArithErr> {
    out_valid.fill(0);
    let nin = in_f64.len();
    for r in 0..m {
        if ((obs_mask[r >> 6] >> (r & 63)) & 1) == 0 {
            continue;
        }
        let mut ok = true;
        for c in 0..nin {
            if !in_all_valid[c] {
                ok = in_valid[c].is_some_and(|v| ((v[r >> 6] >> (r & 63)) & 1) != 0);
                if !ok {
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let mut st = [0.0f64; ARITH_MAX_STACK];
        let mut sp = 0usize;
        for t in 0..32usize {
            let word = cval[t / 8] as u64;
            let tok = ((word >> (8 * (t % 8))) & 0xFF) as u8;
            if tok == 0 {
                break;
            }
            if (ARITH_COL..ARITH_CONST).contains(&tok) {
                let ci = usize::from(tok - ARITH_COL);
                st[sp] = if in_f64[ci] {
                    in_f64_data[ci].map_or(0.0, |d| d[r])
                } else {
                    in_i64_data[ci].map_or(0.0, |d| d[r] as f64)
                };
                sp += 1;
            } else if tok == ARITH_CONST {
                st[sp] = kconst;
                sp += 1;
            } else {
                sp -= 1;
                let b = st[sp];
                sp -= 1;
                let a = st[sp];
                let res = match tok {
                    ARITH_ADD => f8_add(NanOp::Pl8, NanFoldTable::default(), a, b)
                        .map_err(|_| ArithErr::Overflow)?,
                    ARITH_SUB => {
                        let v = a - b;
                        if v.is_infinite() && !a.is_infinite() && !b.is_infinite() {
                            return Err(ArithErr::Overflow);
                        }
                        v
                    }
                    _ => {
                        let v = a * b;
                        if v.is_infinite() && !a.is_infinite() && !b.is_infinite() {
                            return Err(ArithErr::Overflow);
                        }
                        if v == 0.0 && a != 0.0 && b != 0.0 {
                            return Err(ArithErr::Underflow);
                        }
                        v
                    }
                };
                st[sp] = res;
                sp += 1;
            }
        }
        out_data[r] = st[0];
        out_valid[r >> 6] |= 1u64 << (r & 63);
    }
    Ok(())
}

/// Recursively finds the first raising column read by `slot` through the derive dependency graph
/// (`slot_raising` in `src/agg/unnest/pairs_host.c`).
#[must_use]
pub fn unnest_slot_raising(
    ncols: usize,
    nel: usize,
    late_elem_mask: u64,
    has_late_elem: bool,
    derive_ins: &[&[i32]],
    read_has_err: &[bool],
    slot: i32,
) -> i32 {
    let k = slot - (ncols as i32) - (nel as i32);
    let el = slot - (ncols as i32);
    let is_elem = el >= 0
        && (el as usize) < nel
        && (!has_late_elem || ((late_elem_mask >> (el as u32)) & 1) != 0);
    let mut col = if slot >= 0 && (slot as usize) < ncols && read_has_err[slot as usize] {
        slot
    } else if is_elem && read_has_err.get(ncols).copied().unwrap_or(false) {
        ncols as i32
    } else {
        -1
    };
    if col < 0 && k >= 0 && (k as usize) < derive_ins.len() {
        for &inp in derive_ins[k as usize] {
            col = unnest_slot_raising(
                ncols,
                nel,
                late_elem_mask,
                has_late_elem,
                derive_ins,
                read_has_err,
                inp,
            );
            if col >= 0 {
                break;
            }
        }
    }
    col
}

/// Returns whether `slot` holds a non-late value below derive index `below` (`slot_holds`).
#[inline]
#[must_use]
pub fn unnest_slot_holds(
    ncols: usize,
    nel: usize,
    late_elem_mask: u64,
    on: &[bool],
    slot: i32,
    below: i32,
) -> bool {
    let el = slot - (ncols as i32);
    let j = el - (nel as i32);
    let is_late_el = el >= 0 && (el as usize) < nel && ((late_elem_mask >> (el as u32)) & 1) != 0;
    let is_off_derive = j >= 0 && j < below && !on[j as usize];
    !is_late_el && !is_off_derive
}

/// Clears `on[k]` for any derived column transitively reading a raising column (`sift_un_derive_clear`).
pub fn unnest_derive_clear(
    ncols: usize,
    nel: usize,
    late_elem_mask: u64,
    has_late_elem: bool,
    derive_ins: &[&[i32]],
    read_has_err: &[bool],
    on: &mut [bool],
) {
    for (k, flag) in on.iter_mut().enumerate().take(derive_ins.len()) {
        let slot = (ncols + nel + k) as i32;
        if unnest_slot_raising(
            ncols,
            nel,
            late_elem_mask,
            has_late_elem,
            derive_ins,
            read_has_err,
            slot,
        ) >= 0
        {
            *flag = false;
        }
    }
}

/// Propagates `on[k]` backwards through derive dependencies (`sift_un_late_row_gate`).
pub fn unnest_propagate_derive_on(
    ncols: usize,
    nel: usize,
    derive_ins: &[&[i32]],
    on: &mut [bool],
) {
    let base = (ncols + nel) as i32;
    let nd = derive_ins.len();
    for k in (0..nd).rev() {
        if !on[k] {
            continue;
        }
        for &slot in derive_ins[k] {
            let idx = slot - base;
            if idx >= 0 && (idx as usize) < nd {
                on[idx as usize] = true;
            }
        }
    }
}

/// Prepares identity `eidx[0..m]`, copies `keep[..words]` into `bs_mask`, and returns active count.
pub fn unnest_prep_cells_sel(m: usize, keep: &[u64], eidx: &mut [u32], bs_mask: &mut [u64]) -> u16 {
    for (i, dst) in eidx.iter_mut().enumerate().take(m) {
        *dst = i as u32;
    }
    bs_mask.fill(0);
    let words = m.div_ceil(64);
    let mut active = 0u32;
    for w in 0..words {
        bs_mask[w] = keep[w];
        active += keep[w].count_ones();
    }
    active as u16
}

/// Counts set bits in `keep` over `0..nel`, or returns `nel` when `keep` is `None`.
#[must_use]
pub fn unnest_count_keep_bits(keep: Option<&[u64]>, nel: usize) -> u32 {
    let Some(bits) = keep else {
        return nel as u32;
    };
    let full_words = nel / 64;
    let mut total = 0u32;
    for &w in bits.iter().take(full_words) {
        total += w.count_ones();
    }
    let rem = nel & 63;
    if rem != 0 {
        total += (bits[full_words] & ((1u64 << rem) - 1)).count_ones();
    }
    total
}

/// Action emitted while walking an element chunk of `nel` items.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChunkStep {
    /// Emit `m` buffered `(pidx, eidx)` pairs.
    FlushPairs(u32),
    /// Emit late-error pair at element index `k`.
    LatePair(u32),
}

/// Drives `sift_un_emit_chunk` over `0..nel` in safe Rust, filling `(pidx, eidx)` up to
/// `batch_cap` and invoking `on_step` for each flush or late-error element.
pub fn drive_unnest_chunk(
    nel: usize,
    row: u32,
    batch_cap: usize,
    keep: Option<&[u64]>,
    late_is_err: Option<&[bool]>,
    pidx: &mut [u32],
    eidx: &mut [u32],
    mut on_step: impl FnMut(ChunkStep),
) -> u32 {
    let mut m = 0usize;
    for k in 0..nel {
        if late_is_err.is_some_and(|l| l[k]) {
            if m > 0 {
                on_step(ChunkStep::FlushPairs(m as u32));
                m = 0;
            }
            on_step(ChunkStep::LatePair(k as u32));
        } else if keep.is_none_or(|bits| ((bits[k >> 6] >> (k & 63)) & 1) != 0) {
            pidx[m] = row;
            eidx[m] = k as u32;
            m += 1;
            if m == batch_cap {
                on_step(ChunkStep::FlushPairs(m as u32));
                m = 0;
            }
        }
    }
    if m > 0 {
        on_step(ChunkStep::FlushPairs(m as u32));
    }
    unnest_count_keep_bits(keep, nel)
}

/// Cross-row pair accumulator capacity matching `SIFT_UN_BATCH` (`agg/unnest/cells_two.h`).
pub(crate) const UNNEST_PAIR_BATCH: usize = 1024;
/// Sentinel element index matching `SIFT_GATHER_NONE`.
pub const UNNEST_GATHER_NONE: u32 = u32::MAX;
/// `SVEC_STRVIEW` discriminant matching `src/agg/vec.h`.
pub const UNNEST_VEC_STRVIEW: u32 = 7;
/// `SVEC_DATUM` discriminant matching `src/agg/vec.h`.
pub const UNNEST_VEC_DATUM: u32 = 10;

/// Safe Rust cross-row pair accumulator replacing `SiftUnPairBuf` (`src/agg/unnest/pairs_host.c`).
#[derive(Debug)]
pub struct UnnestPairBuf {
    pub nel: usize,
    pub n: usize,
    pub types: Vec<u32>,
    pub widths: Vec<usize>,
    pub typids: Vec<u32>,
    pub typlen: Vec<i16>,
    pub typbyval: Vec<bool>,
    pub pidx: [u32; UNNEST_PAIR_BATCH],
    pub eidx: [u32; UNNEST_PAIR_BATCH],
    pub data: Vec<Vec<u8>>,
    pub valid: Vec<[u64; VEC_WORDS]>,
    pub str_offs: Vec<Vec<(u64, u32)>>,
    pub str_arena: Vec<u8>,
}

impl UnnestPairBuf {
    /// Allocates columnar storage for `types.len()` element columns.
    pub fn new(
        types: &[u32],
        widths: &[usize],
        typids: &[u32],
        typlen: &[i16],
        typbyval: &[bool],
    ) -> Self {
        let nel = types.len();
        let mut data = Vec::with_capacity(nel);
        let mut str_offs = Vec::with_capacity(nel);
        for c in 0..nel {
            data.push(vec![0u8; UNNEST_PAIR_BATCH * widths[c] + 64]);
            str_offs.push(if types[c] == UNNEST_VEC_STRVIEW {
                vec![(0u64, 0u32); UNNEST_PAIR_BATCH]
            } else {
                Vec::new()
            });
        }
        Self {
            nel,
            n: 0,
            types: types.to_vec(),
            widths: widths.to_vec(),
            typids: typids.to_vec(),
            typlen: typlen.to_vec(),
            typbyval: typbyval.to_vec(),
            pidx: [0u32; UNNEST_PAIR_BATCH],
            eidx: [0u32; UNNEST_PAIR_BATCH],
            data,
            valid: vec![[0u64; VEC_WORDS]; nel],
            str_offs,
            str_arena: Vec::new(),
        }
    }

    #[inline]
    pub const fn is_full(&self) -> bool {
        self.n >= UNNEST_PAIR_BATCH
    }

    /// Resets buffered pair count, validity bitmaps, and string arena after flush.
    pub fn clear(&mut self) {
        self.n = 0;
        for v in &mut self.valid {
            *v = [0u64; VEC_WORDS];
        }
        self.str_arena.clear();
    }

    /// Appends a NULL-element pair (`k == UNNEST_GATHER_NONE`) for fact `row`.
    pub fn push_none(&mut self, row: u32) {
        let dst = self.n;
        self.n += 1;
        self.pidx[dst] = row;
        self.eidx[dst] = UNNEST_GATHER_NONE;
    }

    /// Appends one element pair (`row`, valid mask per col, raw cells / string bytes).
    pub fn push_row(
        &mut self,
        row: u32,
        col_valid: &[bool],
        raw_cells: &[&[u8]],
        str_slices: &[&[u8]],
    ) {
        let dst = self.n;
        self.n += 1;
        self.pidx[dst] = row;
        self.eidx[dst] = dst as u32;
        for c in 0..self.nel {
            if !col_valid[c] {
                continue;
            }
            self.valid[c][dst >> 6] |= 1u64 << (dst & 63);
            if self.types[c] == UNNEST_VEC_STRVIEW {
                let s = str_slices[c];
                let off = self.str_arena.len() as u64;
                self.str_arena.extend_from_slice(s);
                self.str_offs[c][dst] = (off, s.len() as u32);
            } else {
                let w = self.widths[c];
                self.data[c][dst * w..(dst + 1) * w].copy_from_slice(&raw_cells[c][..w]);
            }
        }
    }

    /// Returns string bytes for `(col, row)` stored in `str_arena`.
    #[inline]
    pub fn str_bytes(&self, col: usize, row: usize) -> &[u8] {
        let (off, len) = self.str_offs[col][row];
        let o = off as usize;
        &self.str_arena[o..o + (len as usize)]
    }
}
