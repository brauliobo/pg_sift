//! Safe Rust column-fold orchestration for the following operations.
//! column deduplication/gating table, raise-priority scanning, batch fold pipeline,
//! and granule delta accounting.

use sift_host::SiftError;

pub const VEC_WORDS: usize = 32;
pub(crate) const MAX_COLS: usize = 256;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FoldRaiseKind {
    Where = 0,
    Read = 1,
    Gated = 2,
}

#[derive(Copy, Clone, Debug)]
pub struct FoldColEntry {
    pub attno: i32,
    pub jmember: i32,
    pub cls: i32,
    pub nan_ok: bool,
    pub slot: i32,
    pub vatt: i32,
    pub gates: u64,
    pub ungated: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub vatt_raises: bool,
    pub reads_vqual: bool,
}

impl FoldColEntry {
    #[inline]
    pub(crate) fn only_gated(&self) -> bool {
        self.gates != 0 && !self.ungated && self.vatt_raises
    }

    #[inline]
    pub(crate) fn add_gate(&mut self, gate: i32) {
        if gate > 0 {
            self.gates |= 1u64 << (gate - 1);
        } else {
            self.ungated = true;
        }
    }
}

/// Safe Rust state for `SiftSrcFold`.
#[derive(Debug)]
pub struct SrcFoldState {
    pub cols: Vec<FoldColEntry>,
    pub seen: [u64; 10],
    pub raising: bool,
    pub raise_tag: u64,
    pub raise_col: i32,
    pub raise_where: bool,
    pub count_only: bool,
    pub has_bq: bool,
}

#[derive(Copy, Clone, Debug)]
pub struct SrcFoldColSpec {
    pub attno: i32,
    pub jmember: i32,
    pub cls: i32,
    pub takes_nan: bool,
    pub gate: i32,
    pub vatt: i32,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub vatt_raises: bool,
    pub reads_vqual: bool,
}
impl SrcFoldState {
    pub fn new() -> Self {
        Self {
            cols: Vec::new(),
            seen: [0; 10],
            raising: false,
            raise_tag: 0,
            raise_col: 0,
            raise_where: false,
            count_only: false,
            has_bq: false,
        }
    }

    /// Finds an existing matching column or inserts a new one at `next_slot`.
    /// Returns `Ok((slot, is_new))` or `Err` if `MAX_COLS` exceeded.
    pub fn add_or_find_col(
        &mut self,
        spec: SrcFoldColSpec,
        next_slot: i32,
    ) -> Result<(i32, bool), SiftError> {
        let SrcFoldColSpec {
            attno,
            jmember,
            cls,
            takes_nan,
            gate,
            vatt,
            jsonb_cast,
            jint,
            vatt_raises,
            reads_vqual,
        } = spec;
        for c in &mut self.cols {
            if c.attno == attno
                && c.jmember == jmember
                && c.cls == cls
                && c.jsonb_cast == jsonb_cast
                && c.jint == jint
            {
                c.nan_ok &= takes_nan;
                c.add_gate(gate);
                return Ok((c.slot, false));
            }
        }
        if self.cols.len() >= MAX_COLS {
            return Err(SiftError::invariant(
                "the aggregate scan reads more columns than a batch holds",
            ));
        }
        let mut entry = FoldColEntry {
            attno,
            jmember,
            cls,
            nan_ok: takes_nan,
            slot: next_slot,
            vatt,
            gates: 0,
            ungated: false,
            jsonb_cast,
            jint,
            vatt_raises,
            reads_vqual,
        };
        entry.add_gate(gate);
        self.cols.push(entry);
        Ok((next_slot, true))
    }

    #[inline]
    pub fn any_gated(&self) -> bool {
        self.cols.iter().any(FoldColEntry::only_gated)
    }

    #[inline]
    pub fn col_by_slot(&self, slot: i32) -> Option<&FoldColEntry> {
        self.cols.iter().find(|c| c.slot == slot)
    }

    #[inline]
    pub fn raise_kind(&self, slot: i32) -> FoldRaiseKind {
        let Some(c) = self.col_by_slot(slot) else {
            return FoldRaiseKind::Read;
        };
        if self.has_bq && (c.jmember > 0 || !c.jsonb_cast) && c.reads_vqual {
            return FoldRaiseKind::Where;
        }
        if c.only_gated() {
            FoldRaiseKind::Gated
        } else {
            FoldRaiseKind::Read
        }
    }

    /// Scans `col_raises[..words]` under `cast_mask[..words]`, updating `hit_mask` and the
    /// earliest-by-tag raise record `(raising, raise_tag, raise_col, raise_where)`.
    pub fn scan_raises_col(
        &mut self,
        cast_mask: &[u64],
        col_raises: &[u64],
        hit_mask: &mut [u64],
        tags: &[u64],
        words: usize,
        slot: i32,
        is_where: bool,
    ) {
        let wlen = words
            .min(cast_mask.len())
            .min(col_raises.len())
            .min(hit_mask.len());
        for w in 0..wlen {
            let mut m = cast_mask[w] & col_raises[w];
            hit_mask[w] |= m;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let r = (w << 6) | bit;
                let tag = tags.get(r).copied().unwrap_or(0);
                let takes = !self.raising
                    || tag < self.raise_tag
                    || (tag == self.raise_tag && is_where && !self.raise_where);
                if takes {
                    self.raising = true;
                    self.raise_tag = tag;
                    self.raise_col = slot;
                    self.raise_where = is_where;
                }
            }
        }
    }

    /// Clears `hit_mask` bits from `mask` and returns remaining active row count.
    #[inline]
    pub fn clear_hits(mask: &mut [u64], hit_mask: &[u64], words: usize) -> u16 {
        let mut left = 0u16;
        let wlen = words.min(mask.len()).min(hit_mask.len());
        for w in 0..wlen {
            mask[w] &= !hit_mask[w];
            left += mask[w].count_ones() as u16;
        }
        left
    }

    /// Computes initial batch active mask and active count.
    #[inline]
    pub fn init_batch_mask(mask: &mut [u64], src_mask: Option<&[u64]>, n_raw: u16) -> u16 {
        let words = usize::from(n_raw).div_ceil(64).min(mask.len());
        let mut active = 0u16;
        for (w, dst) in mask.iter_mut().enumerate().take(words) {
            let full = if (w + 1) * 64 <= usize::from(n_raw) {
                u64::MAX
            } else {
                let rem = usize::from(n_raw) - w * 64;
                if rem == 0 { 0 } else { (1u64 << rem) - 1 }
            };
            let bits = match src_mask {
                Some(sm) if w < sm.len() => sm[w] & full,
                _ => full,
            };
            *dst = bits;
            active += bits.count_ones() as u16;
        }
        for dst in mask.iter_mut().skip(words) {
            *dst = 0;
        }
        active
    }

    /// Adds positive deltas `cur[i] - self.seen[i]` to `stats[i]` and updates `self.seen[i]`.
    pub fn add_gran_deltas(&mut self, stats: &mut [u64; 10], cur: &[u64; 10]) {
        for i in 0..10 {
            let delta = cur[i].saturating_sub(self.seen[i]);
            stats[i] = stats[i].wrapping_add(delta);
            self.seen[i] = cur[i];
        }
    }

    #[inline]
    pub fn reset_seen(&mut self) {
        self.seen = [0; 10];
    }
}

impl Default for SrcFoldState {
    fn default() -> Self {
        Self::new()
    }
}
